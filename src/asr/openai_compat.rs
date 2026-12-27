use crate::asr::{AsrBackend, AsrRequest, AsrResult};
use crate::config::{resolve_secret, OpenAiCompatConfig};
use crate::net::build_http_client;
use reqwest::blocking::multipart;
use serde::Deserialize;
use std::time::{Duration, Instant};

pub struct OpenAiCompatAsr {
    label: &'static str,
    cfg: OpenAiCompatConfig,
}

#[derive(Deserialize)]
struct TranscriptionResponse {
    text: String,
}

impl OpenAiCompatAsr {
    pub fn new(label: &'static str, cfg: OpenAiCompatConfig) -> Self {
        Self { label, cfg }
    }

    pub fn build_endpoint_url(base_url: &str) -> String {
        let trimmed = base_url.trim().trim_end_matches('/');
        if trimmed.ends_with("/audio/transcriptions") {
            trimmed.to_string()
        } else if trimmed.ends_with("/v1") || trimmed.ends_with("/v1-openai") {
            format!("{trimmed}/audio/transcriptions")
        } else {
            format!("{trimmed}/v1/audio/transcriptions")
        }
    }

    pub fn build_models_url(base_url: &str) -> String {
        let trimmed = base_url.trim().trim_end_matches('/');
        if let Some(prefix) = trimmed.strip_suffix("/audio/transcriptions") {
            format!("{prefix}/models")
        } else if let Some(prefix) = trimmed.strip_suffix("/chat/completions") {
            format!("{prefix}/models")
        } else if trimmed.ends_with("/v1") || trimmed.ends_with("/v1-openai") {
            format!("{trimmed}/models")
        } else {
            format!("{trimmed}/v1/models")
        }
    }
}

impl AsrBackend for OpenAiCompatAsr {
    fn name(&self) -> &'static str {
        self.label
    }

    fn transcribe(&self, req: &AsrRequest) -> Result<AsrResult, String> {
        let base = self.cfg.base_url.trim();
        if base.is_empty() {
            return Err(format!("{} 未配置 base_url", self.label));
        }
        let model = self.cfg.model.trim();
        if model.is_empty() {
            return Err(format!("{} 未配置 model 名称", self.label));
        }

        let endpoint = Self::build_endpoint_url(base);
        let wav_bytes = req.audio.to_wav_pcm16();
        let file_part = multipart::Part::bytes(wav_bytes)
            .file_name("audio.wav")
            .mime_str("audio/wav")
            .map_err(|e| format!("构造音频 multipart 失败: {e}"))?;

        let mut form = multipart::Form::new()
            .text("model", model.to_string())
            .part("file", file_part);

        if let Some(iso) = req.language.iso_code() {
            form = form.text("language", iso.to_string());
        }
        if self.cfg.send_hotwords_prompt && !req.hotwords.is_empty() {
            let hint = format!("常用专有名词：{}", req.hotwords.join(", "));
            form = form.text("prompt", hint);
        }

        let timeout = Duration::from_secs(self.cfg.timeout_sec.clamp(5, 180));
        let client = build_http_client(&endpoint, Some(timeout), Some(Duration::from_secs(10)))?;

        let mut builder = client.post(&endpoint).multipart(form);
        if let Some(secret) = resolve_secret(&self.cfg.api_key, &self.cfg.api_key_env) {
            builder = builder.bearer_auth(secret);
        }

        let started = Instant::now();
        let resp = builder.send().map_err(|e| {
            if e.is_connect() {
                format!(
                    "连接 {} 失败（{endpoint}）：请确认服务已启动 ({e})",
                    self.label
                )
            } else if e.is_timeout() {
                format!("{} 识别超时（>{}s）", self.label, timeout.as_secs())
            } else {
                format!("调用 {} 失败: {e}", self.label)
            }
        })?;

        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let body = resp
            .text()
            .map_err(|e| format!("读取 {} 响应体失败: {e}", self.label))?;
        if !status.is_success() {
            let snippet: String = body.chars().take(240).collect();
            return Err(format!("{} 返回 HTTP {}: {}", self.label, status, snippet));
        }

        let text = parse_transcription_body(self.label, &content_type, &body)?;

        Ok(AsrResult {
            text,
            backend: self.label,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }
}

fn parse_transcription_body(label: &str, content_type: &str, body: &str) -> Result<String, String> {
    if let Ok(parsed) = serde_json::from_str::<TranscriptionResponse>(body) {
        return Ok(parsed.text.trim().to_string());
    }
    let trimmed = body.trim();
    if content_type.starts_with("text/plain") {
        return Ok(trimmed.to_string());
    }
    let snippet: String = trimmed.chars().take(180).collect();
    Err(format!(
        "{label} 返回了非预期响应（期望 JSON `{{\"text\": ...}}`，实际 Content-Type={content_type}）：{snippet}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_util::AudioClip;
    use crate::config::Language;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn endpoint_url_normalization() {
        assert_eq!(
            OpenAiCompatAsr::build_endpoint_url("http://127.0.0.1"),
            "http://127.0.0.1/v1/audio/transcriptions"
        );
        assert_eq!(
            OpenAiCompatAsr::build_endpoint_url("http://127.0.0.1/v1/"),
            "http://127.0.0.1/v1/audio/transcriptions"
        );
        assert_eq!(
            OpenAiCompatAsr::build_endpoint_url("http://127.0.0.1/v1-openai"),
            "http://127.0.0.1/v1-openai/audio/transcriptions"
        );
        assert_eq!(
            OpenAiCompatAsr::build_endpoint_url("http://127.0.0.1/v1/audio/transcriptions"),
            "http://127.0.0.1/v1/audio/transcriptions"
        );
    }

    #[test]
    fn rejects_http_200_html_and_error_json() {
        assert!(parse_transcription_body("gpustack", "text/html", "<html>502</html>").is_err());
        assert!(parse_transcription_body(
            "gpustack",
            "application/json",
            r#"{"error":{"message":"invalid key"}}"#
        )
        .is_err());
        assert_eq!(
            parse_transcription_body("gpustack", "text/plain; charset=utf-8", "  纯文本  ")
                .unwrap(),
            "纯文本"
        );
    }

    #[test]
    fn gpustack_multipart_request_and_json_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        raw.extend_from_slice(&chunk[..n]);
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
            let body = r#"{"text":"你好 GPUStack Qwen3-ASR"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
            String::from_utf8_lossy(&raw).into_owned()
        });

        let cfg = OpenAiCompatConfig {
            base_url: format!("http://{addr}/v1"),
            model: "qwen3-asr".into(),
            api_key: "gpustack-test-key".into(),
            api_key_env: String::new(),
            timeout_sec: 10,
            send_hotwords_prompt: true,
        };
        let asr = OpenAiCompatAsr::new("gpustack", cfg);
        let req = AsrRequest {
            audio: AudioClip {
                sample_rate: 16_000,
                samples: vec![0.0; 1600],
            },
            language: Language::Zh,
            hotwords: vec!["Claude Code".into(), "GPUStack".into()],
        };
        let res = asr.transcribe(&req).unwrap();
        let captured = server.join().unwrap();

        assert_eq!(res.text, "你好 GPUStack Qwen3-ASR");
        assert_eq!(res.backend, "gpustack");
        assert!(captured.starts_with("POST /v1/audio/transcriptions HTTP/1.1"));
        assert!(captured
            .to_ascii_lowercase()
            .contains("authorization: bearer gpustack-test-key"));
        assert!(captured.contains("qwen3-asr"));
        assert!(captured.contains("RIFF"));
        assert!(captured.contains("Claude Code"));
    }
}
