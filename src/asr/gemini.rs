use crate::asr::{AsrBackend, AsrRequest, AsrResult};
use crate::config::{resolve_secret, GeminiConfig, Language};
use crate::net::build_http_client;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub struct GeminiAsr {
    cfg: GeminiConfig,
}

#[derive(Deserialize)]
pub(crate) struct GeminiResponse {
    pub candidates: Option<Vec<GeminiCandidate>>,
}

#[derive(Deserialize)]
pub(crate) struct GeminiCandidate {
    pub content: Option<GeminiContent>,
}

#[derive(Deserialize)]
pub(crate) struct GeminiContent {
    pub parts: Option<Vec<GeminiPart>>,
}

#[derive(Deserialize)]
pub(crate) struct GeminiPart {
    pub text: Option<String>,
    #[serde(default)]
    pub thought: Option<bool>,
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

    pub fn build_models_url(base_url: &str, page_token: Option<&str>) -> String {
        let base = base_url.trim().trim_end_matches('/');
        let root = if base.ends_with("/v1beta") || base.ends_with("/v1") {
            format!("{base}/models")
        } else {
            format!("{base}/v1beta/models")
        };
        if let Ok(mut url) = reqwest::Url::parse(&root) {
            {
                let mut pairs = url.query_pairs_mut();
                pairs.append_pair("pageSize", "1000");
                if let Some(tok) = page_token.map(str::trim).filter(|t| !t.is_empty()) {
                    pairs.append_pair("pageToken", tok);
                }
            }
            url.to_string()
        } else {
            format!("{root}?pageSize=1000")
        }
    }

    pub(crate) fn generation_config_for(model: &str, temperature: f64) -> Value {
        let normalized = model
            .trim()
            .trim_start_matches("models/")
            .to_ascii_lowercase();
        // Only Gemini 2.5 Flash supports `thinkingBudget: 0` (2.5 Pro rejects budget 0 with HTTP 400,
        // and Gemini 3.x+ switched to `thinkingLevel`).
        if normalized.starts_with("gemini-2.5-flash") {
            json!({
                "temperature": temperature,
                "thinkingConfig": {
                    "thinkingBudget": 0
                }
            })
        } else {
            json!({
                "temperature": temperature
            })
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
                    "Gemini 后端未配置 API Key（可在配置向导填写 api_key 或设置环境变量 {}）",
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
            "generationConfig": Self::generation_config_for(model, 0.0)
        });

        let timeout = Duration::from_secs(self.cfg.timeout_sec.clamp(5, 180));
        let client = build_http_client(&endpoint, Some(timeout), Some(Duration::from_secs(10)))?;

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

pub(crate) fn extract_candidate_text(resp: GeminiResponse) -> String {
    let joined = resp
        .candidates
        .unwrap_or_default()
        .into_iter()
        .next()
        .and_then(|c| c.content)
        .and_then(|c| c.parts)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.thought != Some(true))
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
    fn filters_gemini_thought_parts_from_output() {
        let raw = r#"{
            "candidates": [{
                "content": {
                    "parts": [
                        {"text": "Let me listen carefully to this Japanese audio...", "thought": true},
                        {"text": "こんにちは Gemini"}
                    ]
                }
            }]
        }"#;
        let parsed: GeminiResponse = serde_json::from_str(raw).unwrap();
        assert_eq!(extract_candidate_text(parsed), "こんにちは Gemini");
    }

    #[test]
    fn thinking_budget_set_only_for_gemini_2_5_flash() {
        let g25f = GeminiAsr::generation_config_for("gemini-2.5-flash", 0.0);
        assert_eq!(g25f["thinkingConfig"]["thinkingBudget"], 0);
        let g25f_prefixed = GeminiAsr::generation_config_for("models/gemini-2.5-flash-lite", 0.0);
        assert_eq!(g25f_prefixed["thinkingConfig"]["thinkingBudget"], 0);
        // Gemini 2.5 Pro rejects thinkingBudget: 0 with HTTP 400.
        let g25p = GeminiAsr::generation_config_for("gemini-2.5-pro", 0.0);
        assert!(g25p.get("thinkingConfig").is_none());
        let latest = GeminiAsr::generation_config_for("gemini-flash-latest", 0.0);
        assert!(latest.get("thinkingConfig").is_none());
    }

    #[test]
    fn models_url_encodes_page_token() {
        let url = GeminiAsr::build_models_url(
            "https://generativelanguage.googleapis.com",
            Some("abc+def/ghi=jkl&x=1"),
        );
        assert_eq!(
            url,
            "https://generativelanguage.googleapis.com/v1beta/models?pageSize=1000&pageToken=abc%2Bdef%2Fghi%3Djkl%26x%3D1"
        );
    }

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
            let body = r#"{"candidates":[{"content":{"parts":[{"text":"思考中","thought":true},{"text":"こんにちは Gemini"}]}}]}"#;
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
            model: "gemini-flash-latest".into(),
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
        assert!(captured
            .starts_with("POST /v1beta/models/gemini-flash-latest:generateContent HTTP/1.1"));
        assert!(captured
            .to_ascii_lowercase()
            .contains("x-goog-api-key: gem-test-key"));
        assert!(captured.contains("\"audio/wav\""));
    }
}
