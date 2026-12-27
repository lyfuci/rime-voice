use crate::asr::{local_sensevoice, AsrManager, AsrRequest};
use crate::audio_util::{AudioClip, TARGET_SAMPLE_RATE};
use crate::config::{
    load_or_init, resolve_hotwords_path, resolve_model_dir, resolve_secret, save_config, AppConfig,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const INDEX_HTML: &str = include_str!("config_ui.html");

#[derive(Deserialize)]
struct SavePayload {
    config: AppConfig,
    hotwords_text: String,
}

#[derive(Deserialize)]
struct TestAsrPayload {
    config: AppConfig,
}

#[derive(Serialize)]
struct KeyStatus {
    gpustack: &'static str,
    openai: &'static str,
    gemini: &'static str,
}

pub struct ConfigServerHandle {
    pub url: String,
    pub port: u16,
    pub token: String,
}

fn generate_session_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u128;
    let mixed = nanos ^ (pid << 48) ^ 0x517cc1b727220a95u128;
    format!("{mixed:032x}")
}

/// Starts a lightweight localhost-only HTTP server serving the interactive
/// visual configuration wizard on an OS-assigned ephemeral port (`127.0.0.1:0`).
pub fn spawn_config_server(
    config_path: PathBuf,
    on_saved: Arc<dyn Fn() + Send + Sync>,
) -> Result<ConfigServerHandle, String> {
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|e| format!("启动本地配置向导端口失败: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("读取本地配置向导端口失败: {e}"))?
        .port();
    let token = generate_session_token();
    let url = format!("http://127.0.0.1:{port}/?token={token}");

    let server_token = token.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let path_clone = config_path.clone();
            let token_clone = server_token.clone();
            let cb = Arc::clone(&on_saved);
            thread::spawn(move || {
                handle_client(stream, &path_clone, &token_clone, &cb);
            });
        }
    });

    Ok(ConfigServerHandle { url, port, token })
}

fn handle_client(
    mut stream: TcpStream,
    config_path: &Path,
    expected_token: &str,
    on_saved: &Arc<dyn Fn() + Send + Sync>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let Some((method, target, body)) = read_http_request(&mut stream) else {
        return;
    };

    let (route, query) = target.split_once('?').unwrap_or((&target, ""));
    let provided_token = extract_query_param(query, "token").unwrap_or_default();

    if provided_token != expected_token {
        write_response(
            &mut stream,
            "403 Forbidden",
            "text/plain; charset=utf-8",
            b"Forbidden: invalid session token",
        );
        return;
    }

    match (method.as_str(), route) {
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
        ("POST", "/api/save") => match handle_save(config_path, &body, on_saved) {
            Ok(()) => {
                let bytes = br#"{"ok":true}"#;
                write_response(
                    &mut stream,
                    "200 OK",
                    "application/json; charset=utf-8",
                    bytes,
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
        ("POST", "/api/test-asr") => match handle_test_asr(config_path, &body) {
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
    let hotwords_text = fs::read_to_string(&hw_path).unwrap_or_default();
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
    }))
    .map_err(|e| format!("序列化状态失败: {e}"))
}

fn handle_save(
    config_path: &Path,
    body: &[u8],
    on_saved: &Arc<dyn Fn() + Send + Sync>,
) -> Result<(), String> {
    let payload: SavePayload =
        serde_json::from_slice(body).map_err(|e| format!("配置 JSON 格式无效: {e}"))?;
    save_config(config_path, &payload.config)?;
    let hw_path = resolve_hotwords_path(&payload.config, config_path);
    if let Some(parent) = hw_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建热词目录失败 ({}): {e}", parent.display()))?;
    }
    fs::write(&hw_path, &payload.hotwords_text)
        .map_err(|e| format!("写入热词表失败 ({}): {e}", hw_path.display()))?;
    on_saved();
    Ok(())
}

fn handle_test_asr(config_path: &Path, body: &[u8]) -> Result<(&'static str, u64), String> {
    let payload: TestAsrPayload =
        serde_json::from_slice(body).map_err(|e| format!("测试请求格式无效: {e}"))?;
    let manager = AsrManager::new();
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
    let res = manager.transcribe(&payload.config, config_path, None, &req)?;
    Ok((res.backend, res.elapsed_ms))
}

fn read_http_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let mut header_end: Option<usize> = None;
    let mut content_length: usize = 0;

    loop {
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if raw.len() > 2 * 1024 * 1024 {
            return None;
        }
        if header_end.is_none() {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos);
                let header_str = String::from_utf8_lossy(&raw[..pos]);
                content_length = header_str
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
            }
        }
        if let Some(pos) = header_end {
            if raw.len() >= pos + 4 + content_length {
                break;
            }
        }
    }

    let pos = header_end?;
    let header_str = String::from_utf8_lossy(&raw[..pos]);
    let first_line = header_str.lines().next()?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let body_start = pos + 4;
    let body_end = (body_start + content_length).min(raw.len());
    Some((method, target, raw[body_start..body_end].to_vec()))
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
    fn config_server_enforces_token_and_saves_updates() {
        let tmp_dir =
            std::env::temp_dir().join(format!("rime_voice_cfg_ui_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_dir);
        let cfg_path = tmp_dir.join("config.toml");

        let saved_flag = Arc::new(AtomicBool::new(false));
        let cb_flag = Arc::clone(&saved_flag);
        let handle = spawn_config_server(
            cfg_path.clone(),
            Arc::new(move || {
                cb_flag.store(true, Ordering::SeqCst);
            }),
        )
        .unwrap();

        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        // Missing token -> 403
        let bad = client
            .get(format!("http://127.0.0.1:{}/api/state", handle.port))
            .send()
            .unwrap();
        assert_eq!(bad.status(), reqwest::StatusCode::FORBIDDEN);

        // Valid token -> loads state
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

        // Save Gemini config + hotwords -> persists and invokes hot-reload callback
        let mut updated: AppConfig = serde_json::from_value(state_resp["config"].clone()).unwrap();
        updated.asr.active_backend = BackendKind::Gemini;
        updated.asr.gemini.api_key = "AIza-test-only".into();

        let save_resp: serde_json::Value = client
            .post(format!(
                "http://127.0.0.1:{}/api/save?token={}",
                handle.port, handle.token
            ))
            .json(&json!({
                "config": updated,
                "hotwords_text": "Cloud Code\tClaude Code\n"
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

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
