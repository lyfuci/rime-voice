use crate::asr::{AsrBackend, AsrRequest, AsrResult};
use crate::config::{resolve_secret, GeminiConfig, Language};
use base64::Engine;
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::json;
use std::time::{Duration, Instant};

pub struct GeminiAsr {
    cfg: GeminiConfig,
}

#[derive(Deserialize)]
struct GeminiResponse {
    candidates: Option<Vec<GeminiCandidate>>,
}

#[derive(Deserialize)]
struct GeminiCandidate {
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

impl GeminiAsr {
    pub fn new(cfg: GeminiConfig) -> Self {
        Self { cfg }
    }

    pub fn build_endpoint_url(base_url: &str, model: &str) -> String {
        let base = base_url.trim().trim_end_matches('/');
        let model = model.trim().trim_start_matches("models/");
        if base.ends_with("/v1beta") || base.ends_with("/v1") {
            format!("{base}/models/{model}:generateContent")
        } else {
            format!("{base}/v1beta/models/{model}:generateContent")
        }
    }

    fn build_instruction(language: Language, hotwords: &[String]) -> String {
        let lang_hint = match language {
            Language::Auto => "音频可能包含中文、英文或日语（或混说），请按原语言忠实转写。",
            Language::Zh => "音频为中文（可能夹杂英文术语），请以简体中文为主忠实转写。",
            Language::En => "The audio is in English. Transcribe verbatim in English.",
            Language::Ja => "音声は日本語です。そのまま日本語で正確に文字起こししてください。",
        };
        let mut prompt = format!(
            "请将这段语音精确转写为文本并加上自然标点。{lang_hint} 只输出转写文本本身，不要添加任何解释、前缀、引号或 Markdown。如果音频里没有清晰人声，请输出空字符串。"
        );
        if !hotwords.is_empty() {
            prompt.push_str("\n参考专有名词拼写：");
            prompt.push_str(&hotwords.join(", "));
        }
        prompt
    }
}

impl AsrBackend for GeminiAsr {
    fn name(&self) -> &'static str {
        "gemini"
    }

    fn transcribe(&self, req: &AsrRequest) -> Result<AsrResult, String> {
        let api_key =
            resolve_secret(&self.cfg.api_key, &self.cfg.api_key_env).ok_or_else(|| {
                format!(
                    "Gemini 后端未配置 API Key（可在 config.toml 填写 api_key 或设置环境变量 {}）",
                    self.cfg.api_key_env
                )
            })?;
        let model = self.cfg.model.trim();
        if model.is_empty() {
            return Err("Gemini 后端未配置 model 名称".to_string());
        }

        let endpoint = Self::build_endpoint_url(&self.cfg.base_url, model);
        let wav_b64 = base64::engine::general_purpose::STANDARD.encode(req.audio.to_wav_pcm16());
        let instruction = Self::build_instruction(req.language, &req.hotwords);

        let payload = json!({
            "contents": [{
                "role": "user",
                "parts": [
                    { "text": instruction },
                    {
                        "inline_data": {
                            "mime_type": "audio/wav",
                            "data": wav_b64
                        }
                    }
                ]
            }],
            "generationConfig": {
                "temperature": 0.0
            }
        });

        let timeout = Duration::from_secs(self.cfg.timeout_sec.clamp(5, 180));
        let client = Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|e| format!("创建 HTTP 客户端失败: {e}"))?;

        let started = Instant::now();
        let resp = client
            .post(&endpoint)
            .header("x-goog-api-key", api_key)
            .json(&payload)
            .send()
            .map_err(|e| format!("调用 Gemini 失败: {e}"))?;

        let status = resp.status();
        let body = resp
            .text()
            .map_err(|e| format!("读取 Gemini 响应体失败: {e}"))?;
        if !status.is_success() {
            let snippet: String = body.chars().take(240).collect();
            return Err(format!("Gemini 返回 HTTP {status}: {snippet}"));
        }

        let parsed: GeminiResponse =
            serde_json::from_str(&body).map_err(|e| format!("解析 Gemini 响应失败: {e}"))?;
        let text = extract_candidate_text(parsed);

        Ok(AsrResult {
            text,
            backend: "gemini",
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }
}

fn extract_candidate_text(resp: GeminiResponse) -> String {
    let joined = resp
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
    joined.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_util::AudioClip;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn gemini_inline_wav_request_and_response() {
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
            let body = r#"{"candidates":[{"content":{"parts":[{"text":"こんにちは Gemini"}]}}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
            String::from_utf8_lossy(&raw).into_owned()
        });

        let cfg = GeminiConfig {
            base_url: format!("http://{addr}"),
            model: "gemini-2.5-flash".into(),
            api_key: "gem-test-key".into(),
            api_key_env: String::new(),
            timeout_sec: 10,
        };
        let asr = GeminiAsr::new(cfg);
        let req = AsrRequest {
            audio: AudioClip {
                sample_rate: 16_000,
                samples: vec![0.0; 800],
            },
            language: Language::Ja,
            hotwords: vec!["Rime".into()],
        };
        let res = asr.transcribe(&req).unwrap();
        let captured = server.join().unwrap();

        assert_eq!(res.text, "こんにちは Gemini");
        assert!(
            captured.starts_with("POST /v1beta/models/gemini-2.5-flash:generateContent HTTP/1.1")
        );
        assert!(captured
            .to_ascii_lowercase()
            .contains("x-goog-api-key: gem-test-key"));
        assert!(captured.contains("\"audio/wav\""));
    }
}
