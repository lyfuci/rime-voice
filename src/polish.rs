use crate::config::{resolve_secret, Language, PolishConfig, PolishProvider};
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

#[derive(Deserialize)]
struct OpenAiChatResp {
    choices: Vec<OpenAiChoice>,
}

#[derive(Deserialize)]
struct OpenAiChoice {
    message: OpenAiMessage,
}

#[derive(Deserialize)]
struct OpenAiMessage {
    content: Option<String>,
}

#[derive(Deserialize)]
struct GeminiResp {
    candidates: Option<Vec<GeminiCand>>,
}

#[derive(Deserialize)]
struct GeminiCand {
    content: Option<GeminiContent>,
}

#[derive(Deserialize)]
struct GeminiContent {
    parts: Option<Vec<GeminiPart>>,
}

#[derive(Deserialize)]
struct GeminiPart {
    text: Option<String>,
}

pub fn polish_text(
    cfg: &PolishConfig,
    raw_text: &str,
    language: Language,
    hotwords: &[String],
) -> Result<String, String> {
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }

    let mut sys_prompt = cfg.system_prompt.trim().to_string();
    if sys_prompt.is_empty() {
        sys_prompt = crate::config::default_polish_prompt().to_string();
    }
    if !hotwords.is_empty() {
        sys_prompt.push_str("\n专有名词参考（优先保持这些准确拼写）：");
        sys_prompt.push_str(&hotwords.join(", "));
    }
    match language {
        Language::Zh => sys_prompt.push_str("\n当前优先语言：中文。"),
        Language::En => sys_prompt.push_str("\nPreferred language: English."),
        Language::Ja => sys_prompt.push_str("\n優先言語：日本語。"),
        Language::Auto => {}
    }

    let timeout = Duration::from_secs(cfg.timeout_sec.clamp(2, 60));
    let client = Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| format!("创建润色 HTTP 客户端失败: {e}"))?;

    match cfg.provider {
        PolishProvider::OpenaiCompatible => polish_openai(&client, cfg, &sys_prompt, trimmed),
        PolishProvider::Gemini => polish_gemini(&client, cfg, &sys_prompt, trimmed),
    }
}

fn build_openai_chat_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1") || trimmed.ends_with("/v1-openai") {
        format!("{trimmed}/chat/completions")
    } else {
        format!("{trimmed}/v1/chat/completions")
    }
}

fn polish_openai(
    client: &Client,
    cfg: &PolishConfig,
    sys_prompt: &str,
    text: &str,
) -> Result<String, String> {
    let url = build_openai_chat_url(&cfg.base_url);
    let payload = json!({
        "model": cfg.model.trim(),
        "temperature": 0.1,
        "messages": [
            { "role": "system", "content": sys_prompt },
            { "role": "user", "content": text }
        ]
    });

    let mut req = client.post(&url).json(&payload);
    if let Some(secret) = resolve_secret(&cfg.api_key, &cfg.api_key_env) {
        req = req.bearer_auth(secret);
    }

    let resp = req
        .send()
        .map_err(|e| format!("调用润色接口失败 ({url}): {e}"))?;
    let status = resp.status();
    let body = resp.text().map_err(|e| format!("读取润色响应失败: {e}"))?;
    if !status.is_success() {
        let snippet: String = body.chars().take(200).collect();
        return Err(format!("润色接口返回 HTTP {status}: {snippet}"));
    }
    let parsed: OpenAiChatResp =
        serde_json::from_str(&body).map_err(|e| format!("解析润色 JSON 失败: {e}"))?;
    let out = parsed
        .choices
        .into_iter()
        .next()
        .and_then(|c| c.message.content)
        .unwrap_or_default();
    Ok(out.trim().to_string())
}

fn polish_gemini(
    client: &Client,
    cfg: &PolishConfig,
    sys_prompt: &str,
    text: &str,
) -> Result<String, String> {
    let api_key = resolve_secret(&cfg.api_key, &cfg.api_key_env)
        .ok_or_else(|| format!("Gemini 润色未配置 API Key（{}）", cfg.api_key_env))?;
    let url = crate::asr::gemini::GeminiAsr::build_endpoint_url(&cfg.base_url, &cfg.model);
    let payload = json!({
        "system_instruction": {
            "parts": [{ "text": sys_prompt }]
        },
        "contents": [{
            "role": "user",
            "parts": [{ "text": text }]
        }],
        "generationConfig": {
            "temperature": 0.1
        }
    });

    let resp = client
        .post(&url)
        .header("x-goog-api-key", api_key)
        .json(&payload)
        .send()
        .map_err(|e| format!("调用 Gemini 润色失败: {e}"))?;
    let status = resp.status();
    let body = resp
        .text()
        .map_err(|e| format!("读取 Gemini 润色响应失败: {e}"))?;
    if !status.is_success() {
        let snippet: String = body.chars().take(200).collect();
        return Err(format!("Gemini 润色返回 HTTP {status}: {snippet}"));
    }
    let parsed: GeminiResp =
        serde_json::from_str(&body).map_err(|e| format!("解析 Gemini 润色 JSON 失败: {e}"))?;
    let out = parsed
        .candidates
        .unwrap_or_default()
        .into_iter()
        .next()
        .and_then(|c| c.content)
        .and_then(|c| c.parts)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| p.text)
        .collect::<Vec<_>>()
        .join("");
    Ok(out.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn openai_polish_round_trip() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let headers = String::from_utf8_lossy(&raw[..pos]);
                            let cl: usize = headers
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse().ok())
                                        .flatten()
                                })
                                .unwrap_or(0);
                            if raw.len() >= pos + 4 + cl {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let body = r#"{"choices":[{"message":{"content":"帮我打开 Claude Code。"}}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
            String::from_utf8_lossy(&raw).into_owned()
        });

        let cfg = PolishConfig {
            enabled: true,
            provider: PolishProvider::OpenaiCompatible,
            base_url: format!("http://{addr}/v1"),
            model: "qwen3".into(),
            api_key: "test-key".into(),
            api_key_env: String::new(),
            timeout_sec: 10,
            system_prompt: String::new(),
        };
        let out = polish_text(
            &cfg,
            "嗯那个帮我打开 cloud code",
            Language::Zh,
            &["Claude Code".into()],
        )
        .unwrap();
        let captured = server.join().unwrap();

        assert_eq!(out, "帮我打开 Claude Code。");
        assert!(captured.starts_with("POST /v1/chat/completions HTTP/1.1"));
        assert!(captured.contains("Claude Code"));
    }
}
