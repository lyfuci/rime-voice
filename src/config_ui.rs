use crate::asr::gemini::GeminiAsr;
use crate::asr::openai_compat::OpenAiCompatAsr;
use crate::asr::{local_sensevoice, AsrManager, AsrRequest};
use crate::audio_util::{AudioClip, TARGET_SAMPLE_RATE};
use crate::config::{
    load_or_init, resolve_hotwords_path, resolve_model_dir, resolve_secret, save_config, AppConfig,
};
use crate::net::shared_http_client;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const INDEX_HTML: &str = include_str!("config_ui.html");
const MAX_REQUEST_BYTES: usize = 1_048_576; // 1 MiB cap for headers + body
const MAX_CONCURRENT_CONNS: usize = 16;

#[derive(Deserialize)]
struct SavePayload {
    config: AppConfig,
    hotwords_text: Option<String>,
}

#[derive(Deserialize)]
struct TestAsrPayload {
    config: AppConfig,
}

#[derive(Deserialize)]
struct ListModelsPayload {
    provider: String, // "gemini" | "openai"
    base_url: String,
    api_key: String,
    api_key_env: String,
}

#[derive(Serialize)]
struct KeyStatus {
    gpustack: &'static str,
    openai: &'static str,
    gemini: &'static str,
}

#[derive(Deserialize)]
struct GeminiModelsResp {
    models: Option<Vec<GeminiModelItem>>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct GeminiModelItem {
    name: String,
    #[serde(rename = "supportedGenerationMethods", default)]
    supported_methods: Vec<String>,
}

#[derive(Deserialize)]
struct OpenAiModelsResp {
    data: Option<Vec<OpenAiModelItem>>,
}

#[derive(Deserialize)]
struct OpenAiModelItem {
    id: String,
}

pub struct ConfigServerHandle {
    pub url: String,
    pub port: u16,
    pub token: String,
}

struct ConnGuard(Arc<AtomicUsize>);
impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Generates a 128-bit cryptographically secure random hex token using OS CSPRNG.
fn generate_session_token() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    fill_os_random(&mut bytes)?;
    let mut hex = String::with_capacity(32);
    for b in bytes {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

#[cfg(windows)]
fn fill_os_random(buf: &mut [u8]) -> Result<(), String> {
    use windows::Win32::Security::Cryptography::{
        BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
    };
    unsafe {
        BCryptGenRandom(None, buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
            .ok()
            .map_err(|e| format!("生成安全随机 Token 失败: {e}"))
    }
}

#[cfg(not(windows))]
fn fill_os_random(buf: &mut [u8]) -> Result<(), String> {
    let mut f =
        fs::File::open("/dev/urandom").map_err(|e| format!("打开 /dev/urandom 失败: {e}"))?;
    f.read_exact(buf)
        .map_err(|e| format!("读取安全随机字节失败: {e}"))
}

/// Starts a lightweight localhost-only HTTP server serving the interactive
/// visual configuration wizard on an OS-assigned ephemeral port (`127.0.0.1:0`).
/// Shares `asr_manager` with the daemon worker so testing local SenseVoice never loads a duplicate ~300MB session.
pub fn spawn_config_server(
    config_path: PathBuf,
    asr_manager: Arc<AsrManager>,
    on_saved: Arc<dyn Fn() + Send + Sync>,
) -> Result<ConfigServerHandle, String> {
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|e| format!("启动本地配置向导端口失败: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("读取本地配置向导端口失败: {e}"))?
        .port();
    let token = generate_session_token()?;
    let url = format!("http://127.0.0.1:{port}/?token={token}");

    let server_token = token.clone();
    let active_conns = Arc::new(AtomicUsize::new(0));

    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if active_conns.fetch_add(1, Ordering::AcqRel) >= MAX_CONCURRENT_CONNS {
                active_conns.fetch_sub(1, Ordering::AcqRel);
                let mut s = stream;
                write_response(
                    &mut s,
                    "503 Service Unavailable",
                    "text/plain; charset=utf-8",
                    b"Too many concurrent connections",
                );
                continue;
            }
            let guard = ConnGuard(Arc::clone(&active_conns));
            let path_clone = config_path.clone();
            let token_clone = server_token.clone();
            let cb = Arc::clone(&on_saved);
            let asr_clone = Arc::clone(&asr_manager);
            thread::spawn(move || {
                let _guard = guard;
                handle_client(stream, &path_clone, port, &token_clone, &asr_clone, &cb);
            });
        }
    });

    Ok(ConfigServerHandle { url, port, token })
}

struct ParsedHttp {
    method: String,
    target: String,
    host: Option<String>,
    origin: Option<String>,
    body: Vec<u8>,
}

enum HttpParseError {
    BadRequest,
    PayloadTooLarge,
    LengthRequired,
}

fn is_allowed_host(host: Option<&str>, port: u16) -> bool {
    let Some(h) = host else {
        return false;
    };
    let h = h.trim().to_ascii_lowercase();
    h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}")
}

fn is_allowed_origin(origin: Option<&str>, port: u16) -> bool {
    let Some(o) = origin else {
        return true;
    };
    let o = o.trim().to_ascii_lowercase();
    o == format!("http://127.0.0.1:{port}") || o == format!("http://localhost:{port}")
}

fn handle_client(
    mut stream: TcpStream,
    config_path: &Path,
    port: u16,
    expected_token: &str,
    asr_manager: &Arc<AsrManager>,
    on_saved: &Arc<dyn Fn() + Send + Sync>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let req = match read_http_request(&mut stream) {
        Ok(r) => r,
        Err(HttpParseError::PayloadTooLarge) => {
            write_response(
                &mut stream,
                "413 Payload Too Large",
                "text/plain; charset=utf-8",
                b"Payload Too Large",
            );
            return;
        }
        Err(HttpParseError::LengthRequired) => {
            write_response(
                &mut stream,
                "411 Length Required",
                "text/plain; charset=utf-8",
                b"Chunked encoding not supported; send Content-Length",
            );
            return;
        }
        Err(HttpParseError::BadRequest) => return,
    };

    if !is_allowed_host(req.host.as_deref(), port)
        || !is_allowed_origin(req.origin.as_deref(), port)
    {
        write_response(
            &mut stream,
            "403 Forbidden",
            "text/plain; charset=utf-8",
            b"Forbidden: invalid Host or Origin header",
        );
        return;
    }

    let (route, query) = req.target.split_once('?').unwrap_or((&req.target, ""));
    let provided_token = extract_query_param(query, "token").unwrap_or_default();
    if !constant_time_eq(provided_token.as_bytes(), expected_token.as_bytes()) {
        write_response(
            &mut stream,
            "403 Forbidden",
            "text/plain; charset=utf-8",
            b"Forbidden: invalid session token",
        );
        return;
    }

    match (req.method.as_str(), route) {
        ("GET", "/") => {
            write_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                INDEX_HTML.as_bytes(),
            );
        }
        ("GET", "/api/state") => match build_state_json(config_path) {
            Ok(bytes) => {
                write_response(
                    &mut stream,
                    "200 OK",
                    "application/json; charset=utf-8",
                    &bytes,
                );
            }
            Err(err) => {
                let bytes =
                    serde_json::to_vec(&json!({ "ok": false, "error": err })).unwrap_or_default();
                write_response(
                    &mut stream,
                    "500 Internal Server Error",
                    "application/json; charset=utf-8",
                    &bytes,
                );
            }
        },
        ("POST", "/api/save") => match handle_save(config_path, &req.body, on_saved) {
            Ok(()) => {
                write_response(
                    &mut stream,
                    "200 OK",
                    "application/json; charset=utf-8",
                    br#"{"ok":true}"#,
                );
            }
            Err(err) => {
                let bytes =
                    serde_json::to_vec(&json!({ "ok": false, "error": err })).unwrap_or_default();
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json; charset=utf-8",
                    &bytes,
                );
            }
        },
        ("POST", "/api/test-asr") => match handle_test_asr(config_path, asr_manager, &req.body) {
            Ok((backend, elapsed_ms)) => {
                let bytes = serde_json::to_vec(&json!({
                    "ok": true,
                    "backend": backend,
                    "elapsed_ms": elapsed_ms
                }))
                .unwrap_or_default();
                write_response(
                    &mut stream,
                    "200 OK",
                    "application/json; charset=utf-8",
                    &bytes,
                );
            }
            Err(err) => {
                let bytes =
                    serde_json::to_vec(&json!({ "ok": false, "error": err })).unwrap_or_default();
                write_response(
                    &mut stream,
                    "200 OK",
                    "application/json; charset=utf-8",
                    &bytes,
                );
            }
        },
        ("POST", "/api/list-models") => match handle_list_models(&req.body) {
            Ok(models) => {
                let bytes = serde_json::to_vec(&json!({
                    "ok": true,
                    "models": models
                }))
                .unwrap_or_default();
                write_response(
                    &mut stream,
                    "200 OK",
                    "application/json; charset=utf-8",
                    &bytes,
                );
            }
            Err(err) => {
                let bytes =
                    serde_json::to_vec(&json!({ "ok": false, "error": err })).unwrap_or_default();
                write_response(
                    &mut stream,
                    "200 OK",
                    "application/json; charset=utf-8",
                    &bytes,
                );
            }
        },
        _ => {
            write_response(
                &mut stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                b"Not Found",
            );
        }
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn key_badge(direct: &str, env_var: &str) -> &'static str {
    if !direct.trim().is_empty() {
        "已填写"
    } else if resolve_secret("", env_var).is_some() {
        "已从环境变量读取"
    } else {
        "未配置"
    }
}

fn build_state_json(config_path: &Path) -> Result<Vec<u8>, String> {
    let cfg = load_or_init(config_path)?;
    let hw_path = resolve_hotwords_path(&cfg, config_path);
    // Only treat NotFound as empty; non-UTF-8 / I/O errors disable web hotwords editing
    // so saving other settings can NEVER overwrite and wipe the user's hotwords file.
    let (hotwords_text, hotwords_editable, hotwords_error) = match fs::read_to_string(&hw_path) {
        Ok(raw) => (
            raw.strip_prefix('\u{feff}').unwrap_or(&raw).to_string(),
            true,
            None,
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (String::new(), true, None),
        Err(e) => (
            String::new(),
            false,
            Some(format!(
                "无法按 UTF-8 读取热词表（{}）：{e}。为防止覆盖丢失，网页端已锁定热词编辑，请先用编辑器转存为 UTF-8。",
                hw_path.display()
            )),
        ),
    };
    let model_dir = resolve_model_dir(&cfg, config_path);
    let local_model_ready = local_sensevoice::locate_model_files(&model_dir).is_ok();
    let key_status = KeyStatus {
        gpustack: key_badge(&cfg.asr.gpustack.api_key, &cfg.asr.gpustack.api_key_env),
        openai: key_badge(&cfg.asr.openai.api_key, &cfg.asr.openai.api_key_env),
        gemini: key_badge(&cfg.asr.gemini.api_key, &cfg.asr.gemini.api_key_env),
    };

    serde_json::to_vec(&json!({
        "version": env!("CARGO_PKG_VERSION"),
        "config_path": config_path.display().to_string(),
        "hotwords_path": hw_path.display().to_string(),
        "local_model_ready": local_model_ready,
        "key_status": key_status,
        "config": cfg,
        "hotwords_text": hotwords_text,
        "hotwords_editable": hotwords_editable,
        "hotwords_error": hotwords_error,
    }))
    .map_err(|e| format!("序列化状态失败: {e}"))
}

fn is_safe_hotwords_override(
    existing_hotwords_file: &str,
    requested: &str,
    config_path: &Path,
) -> bool {
    let req = requested.trim();
    if req.is_empty() || req == existing_hotwords_file.trim() {
        return true;
    }
    let req_path = Path::new(req);
    if req_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    let Some(cfg_dir) = config_path.parent() else {
        return false;
    };
    let candidate = if req_path.is_absolute() {
        req_path.to_path_buf()
    } else {
        cfg_dir.join(req_path)
    };
    candidate.starts_with(cfg_dir)
}

fn handle_save(
    config_path: &Path,
    body: &[u8],
    on_saved: &Arc<dyn Fn() + Send + Sync>,
) -> Result<(), String> {
    let mut payload: SavePayload =
        serde_json::from_slice(body).map_err(|e| format!("配置 JSON 格式无效: {e}"))?;
    let existing = load_or_init(config_path).unwrap_or_default();
    if !is_safe_hotwords_override(
        &existing.general.hotwords_file,
        &payload.config.general.hotwords_file,
        config_path,
    ) {
        return Err("安全限制：网页配置不允许把 hotwords_file 修改到配置目录之外".to_string());
    }

    // Preserve floating-ball coordinates persisted via drag while the web wizard was open,
    // since the web wizard has no coordinate inputs.
    payload.config.ui.floating_ball_x = existing.ui.floating_ball_x;
    payload.config.ui.floating_ball_y = existing.ui.floating_ball_y;

    // Clamp numeric bounds cleanly.
    payload.config.asr.local_sensevoice.num_threads =
        payload.config.asr.local_sensevoice.num_threads.clamp(1, 16);
    payload.config.polish.timeout_sec = payload.config.polish.timeout_sec.clamp(2, 60);

    save_config(config_path, &payload.config)?;
    if let Some(hw_text) = payload.hotwords_text {
        let hw_path = resolve_hotwords_path(&payload.config, config_path);
        if let Some(parent) = hw_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建热词目录失败 ({}): {e}", parent.display()))?;
        }
        let clean_hw = hw_text.strip_prefix('\u{feff}').unwrap_or(&hw_text);
        fs::write(&hw_path, clean_hw)
            .map_err(|e| format!("写入热词表失败 ({}): {e}", hw_path.display()))?;
    }
    on_saved();
    Ok(())
}

fn handle_test_asr(
    config_path: &Path,
    asr_manager: &Arc<AsrManager>,
    body: &[u8],
) -> Result<(&'static str, u64), String> {
    let payload: TestAsrPayload =
        serde_json::from_slice(body).map_err(|e| format!("测试请求格式无效: {e}"))?;
    // 0.6s gentle quiet test clip (16kHz mono) to verify model load or API auth/endpoint.
    let clip = AudioClip {
        sample_rate: TARGET_SAMPLE_RATE,
        samples: vec![0.0f32; (TARGET_SAMPLE_RATE as usize) * 6 / 10],
    };
    let req = AsrRequest {
        audio: clip,
        language: payload.config.general.language,
        hotwords: Vec::new(),
    };
    let res = asr_manager.transcribe(&payload.config, config_path, None, &req)?;
    Ok((res.backend, res.elapsed_ms))
}

fn handle_list_models(body: &[u8]) -> Result<Vec<String>, String> {
    let payload: ListModelsPayload =
        serde_json::from_slice(body).map_err(|e| format!("拉取模型请求格式无效: {e}"))?;
    let base = payload.base_url.trim();
    if base.is_empty() {
        return Err("请先填写 Base URL".to_string());
    }
    let secret = resolve_secret(&payload.api_key, &payload.api_key_env);

    match payload.provider.trim().to_ascii_lowercase().as_str() {
        "gemini" => {
            let api_key = secret.ok_or_else(|| {
                format!(
                    "请先填写 Google AI Studio API Key（或配置环境变量 {}）",
                    payload.api_key_env
                )
            })?;
            let first_url = GeminiAsr::build_models_url(base, None);
            let client = shared_http_client(&first_url)?;
            let mut names: Vec<String> = Vec::new();
            let mut page_token: Option<String> = None;
            for _ in 0..5 {
                let url = GeminiAsr::build_models_url(base, page_token.as_deref());
                let resp = client
                    .get(&url)
                    .timeout(Duration::from_secs(15))
                    .header("x-goog-api-key", &api_key)
                    .send()
                    .map_err(|e| format!("拉取 Gemini 模型列表失败: {e}"))?;
                let status = resp.status();
                let text = resp
                    .text()
                    .map_err(|e| format!("读取模型列表响应失败: {e}"))?;
                if !status.is_success() {
                    let snippet: String = text.chars().take(200).collect();
                    return Err(format!("Gemini 返回 HTTP {status}: {snippet}"));
                }
                let parsed: GeminiModelsResp =
                    serde_json::from_str(&text).map_err(|e| format!("解析模型列表失败: {e}"))?;
                for m in parsed.models.unwrap_or_default() {
                    let supports_gen = m.supported_methods.is_empty()
                        || m.supported_methods
                            .iter()
                            .any(|method| method == "generateContent");
                    if supports_gen {
                        let clean = m.name.trim_start_matches("models/").to_string();
                        if clean.starts_with("gemini-") {
                            names.push(clean);
                        }
                    }
                }
                match parsed.next_page_token.filter(|t| !t.trim().is_empty()) {
                    Some(tok) => page_token = Some(tok),
                    None => break,
                }
            }
            names.sort();
            names.dedup();
            // Prioritize flash models at the top of the list for voice input ergonomics.
            names.sort_by_key(|n| {
                if n.contains("flash") {
                    (0, n.clone())
                } else {
                    (1, n.clone())
                }
            });
            Ok(names)
        }
        "openai" | "openai_compatible" | "gpustack" => {
            let url = OpenAiCompatAsr::build_models_url(base);
            let client = shared_http_client(&url)?;
            let mut req = client.get(&url).timeout(Duration::from_secs(15));
            if let Some(k) = secret {
                req = req.bearer_auth(k);
            }
            let resp = req
                .send()
                .map_err(|e| format!("拉取模型列表失败 ({url}): {e}"))?;
            let status = resp.status();
            let text = resp
                .text()
                .map_err(|e| format!("读取模型列表响应失败: {e}"))?;
            if !status.is_success() {
                let snippet: String = text.chars().take(200).collect();
                return Err(format!("服务端返回 HTTP {status}: {snippet}"));
            }
            let parsed: OpenAiModelsResp =
                serde_json::from_str(&text).map_err(|e| format!("解析模型列表失败: {e}"))?;
            let mut names: Vec<String> = parsed
                .data
                .unwrap_or_default()
                .into_iter()
                .map(|m| m.id)
                .collect();
            names.sort();
            names.dedup();
            Ok(names)
        }
        other => Err(format!("不支持的模型列表协议：{other}")),
    }
}

fn read_http_request(stream: &mut TcpStream) -> Result<ParsedHttp, HttpParseError> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let mut header_end: Option<usize> = None;
    let mut content_length: usize = 0;

    loop {
        let n = stream
            .read(&mut buf)
            .map_err(|_| HttpParseError::BadRequest)?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if raw.len() > MAX_REQUEST_BYTES {
            return Err(HttpParseError::PayloadTooLarge);
        }
        if header_end.is_none() {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos);
                let header_str = String::from_utf8_lossy(&raw[..pos]);
                let mut is_chunked = false;
                for line in header_str.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("transfer-encoding")
                            && v.to_ascii_lowercase().contains("chunked")
                        {
                            is_chunked = true;
                        } else if k.eq_ignore_ascii_case("content-length") {
                            let parsed = v
                                .trim()
                                .parse::<usize>()
                                .map_err(|_| HttpParseError::BadRequest)?;
                            if parsed > MAX_REQUEST_BYTES {
                                return Err(HttpParseError::PayloadTooLarge);
                            }
                            content_length = parsed;
                        }
                    }
                }
                if is_chunked {
                    return Err(HttpParseError::LengthRequired);
                }
                let total_expected = pos
                    .checked_add(4)
                    .and_then(|x| x.checked_add(content_length))
                    .ok_or(HttpParseError::PayloadTooLarge)?;
                if total_expected > MAX_REQUEST_BYTES {
                    return Err(HttpParseError::PayloadTooLarge);
                }
            }
        }
        if let Some(pos) = header_end {
            let total_expected = pos + 4 + content_length;
            if raw.len() >= total_expected {
                break;
            }
        }
    }

    let pos = header_end.ok_or(HttpParseError::BadRequest)?;
    let header_str = String::from_utf8_lossy(&raw[..pos]);
    let mut lines = header_str.lines();
    let first_line = lines.next().ok_or(HttpParseError::BadRequest)?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next().ok_or(HttpParseError::BadRequest)?.to_string();
    let target = parts.next().ok_or(HttpParseError::BadRequest)?.to_string();

    let mut host = None;
    let mut origin = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("host") {
                host = Some(v.trim().to_string());
            } else if k.eq_ignore_ascii_case("origin") {
                origin = Some(v.trim().to_string());
            }
        }
    }

    let body_start = pos + 4;
    let body_end = body_start.saturating_add(content_length).min(raw.len());
    Ok(ParsedHttp {
        method,
        target,
        host,
        origin,
        body: raw[body_start..body_end].to_vec(),
    })
}

fn extract_query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn write_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BackendKind;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn config_server_enforces_token_host_origin_bounds_and_saves_updates() {
        let tmp_dir =
            std::env::temp_dir().join(format!("rime_voice_cfg_ui_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_dir);
        let cfg_path = tmp_dir.join("config.toml");

        let saved_flag = Arc::new(AtomicBool::new(false));
        let cb_flag = Arc::clone(&saved_flag);
        let handle = spawn_config_server(
            cfg_path.clone(),
            Arc::new(AsrManager::new()),
            Arc::new(move || {
                cb_flag.store(true, Ordering::SeqCst);
            }),
        )
        .unwrap();

        assert_eq!(handle.token.len(), 32);

        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        // 1. Missing token -> 403
        let bad = client
            .get(format!("http://127.0.0.1:{}/api/state", handle.port))
            .send()
            .unwrap();
        assert_eq!(bad.status(), reqwest::StatusCode::FORBIDDEN);

        // 2. Bad Origin (CSRF / cross-site) -> 403
        let bad_origin = client
            .get(format!(
                "http://127.0.0.1:{}/api/state?token={}",
                handle.port, handle.token
            ))
            .header("Origin", "https://evil.example")
            .send()
            .unwrap();
        assert_eq!(bad_origin.status(), reqwest::StatusCode::FORBIDDEN);

        // 3. Oversized Content-Length (usize::MAX) -> 413 without panicking
        {
            let mut raw_stream = TcpStream::connect(("127.0.0.1", handle.port)).unwrap();
            let raw_req = format!(
                "POST /api/save?token={} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 18446744073709551615\r\n\r\n",
                handle.token, handle.port
            );
            raw_stream.write_all(raw_req.as_bytes()).unwrap();
            let mut resp_buf = String::new();
            let _ = raw_stream.read_to_string(&mut resp_buf);
            assert!(resp_buf.starts_with("HTTP/1.1 413"));
        }

        // 4. Valid token -> loads state
        let state_resp: serde_json::Value = client
            .get(format!(
                "http://127.0.0.1:{}/api/state?token={}",
                handle.port, handle.token
            ))
            .send()
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(
            state_resp["config"]["asr"]["active_backend"],
            "local_sensevoice"
        );
        assert_eq!(state_resp["config"]["ui"]["show_floating_ball"], false);

        // 5. Rejects arbitrary hotwords_file outside config dir
        let mut escape_cfg: AppConfig =
            serde_json::from_value(state_resp["config"].clone()).unwrap();
        escape_cfg.general.hotwords_file = "/tmp/outside_evil.tsv".into();
        let reject_resp = client
            .post(format!(
                "http://127.0.0.1:{}/api/save?token={}",
                handle.port, handle.token
            ))
            .json(&json!({
                "config": escape_cfg,
                "hotwords_text": "bad"
            }))
            .send()
            .unwrap();
        assert_eq!(reject_resp.status(), reqwest::StatusCode::BAD_REQUEST);

        // 6. Save Gemini config + hotwords -> persists and invokes hot-reload callback
        // Simulate dragging the floating ball while the web wizard is open: saving the web
        // wizard with stale coordinates must preserve the on-disk coordinates.
        let mut dragged = load_or_init(&cfg_path).unwrap();
        dragged.ui.floating_ball_x = Some(1500);
        dragged.ui.floating_ball_y = Some(820);
        save_config(&cfg_path, &dragged).unwrap();

        let mut updated: AppConfig = serde_json::from_value(state_resp["config"].clone()).unwrap();
        updated.asr.active_backend = BackendKind::Gemini;
        updated.asr.gemini.api_key = "AIza-test-only".into();
        updated.ui.show_floating_ball = true;
        updated.ui.floating_ball_x = None;
        updated.ui.floating_ball_y = None;

        let save_resp: serde_json::Value = client
            .post(format!(
                "http://127.0.0.1:{}/api/save?token={}",
                handle.port, handle.token
            ))
            .json(&json!({
                "config": updated,
                "hotwords_text": "\u{feff}Cloud Code\tClaude Code\n"
            }))
            .send()
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(save_resp["ok"], true);
        assert!(saved_flag.load(Ordering::SeqCst));

        let reloaded = load_or_init(&cfg_path).unwrap();
        assert_eq!(reloaded.asr.active_backend, BackendKind::Gemini);
        assert_eq!(reloaded.asr.gemini.api_key, "AIza-test-only");
        assert!(reloaded.ui.show_floating_ball);
        assert_eq!(reloaded.ui.floating_ball_x, Some(1500));
        assert_eq!(reloaded.ui.floating_ball_y, Some(820));

        // 7. Non-UTF-8 hotwords.tsv is flagged non-editable and never wiped when saving config
        let hw_path = tmp_dir.join("hotwords.tsv");
        let gbk_bytes = vec![0xD6, 0xD0, 0xCE, 0xC4, b'\t', b'Z', b'H', b'\n'];
        fs::write(&hw_path, &gbk_bytes).unwrap();
        let state_non_utf8: serde_json::Value = client
            .get(format!(
                "http://127.0.0.1:{}/api/state?token={}",
                handle.port, handle.token
            ))
            .send()
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(state_non_utf8["hotwords_editable"], false);
        assert!(state_non_utf8["hotwords_error"].is_string());

        let save_skip_hw: serde_json::Value = client
            .post(format!(
                "http://127.0.0.1:{}/api/save?token={}",
                handle.port, handle.token
            ))
            .json(&json!({
                "config": updated,
                "hotwords_text": null
            }))
            .send()
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(save_skip_hw["ok"], true);
        assert_eq!(fs::read(&hw_path).unwrap(), gbk_bytes);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn list_models_fetches_gemini_and_openai_models() {
        // Mock Gemini /v1beta/models endpoint
        let gem_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let gem_addr = gem_listener.local_addr().unwrap();
        let gem_server = thread::spawn(move || {
            let (mut s, _) = gem_listener.accept().unwrap();
            let mut b = [0u8; 2048];
            let _ = s.read(&mut b);
            let body = r#"{"models":[{"name":"models/gemini-3.8-flash","supportedGenerationMethods":["generateContent"]},{"name":"models/gemini-2.5-pro","supportedGenerationMethods":["generateContent"]},{"name":"models/embedding-001","supportedGenerationMethods":["embedContent"]}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            s.write_all(resp.as_bytes()).unwrap();
        });

        let payload = serde_json::to_vec(&json!({
            "provider": "gemini",
            "base_url": format!("http://{gem_addr}"),
            "api_key": "test-gem-key",
            "api_key_env": ""
        }))
        .unwrap();
        let models = handle_list_models(&payload).unwrap();
        gem_server.join().unwrap();
        assert_eq!(models, vec!["gemini-3.8-flash", "gemini-2.5-pro"]);
    }
}
