pub mod gemini;
pub mod local_sensevoice;
pub mod openai_compat;

use crate::audio_util::AudioClip;
use crate::config::{resolve_model_dir, AppConfig, BackendKind, Language};
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Clone)]
pub struct AsrRequest {
    pub audio: AudioClip,
    pub language: Language,
    pub hotwords: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AsrResult {
    pub text: String,
    pub backend: &'static str,
    pub elapsed_ms: u64,
}

pub trait AsrBackend: Send + Sync {
    fn name(&self) -> &'static str;
    fn transcribe(&self, req: &AsrRequest) -> Result<AsrResult, String>;
}

/// Manages ASR dispatch across all configured backends while caching the heavy
/// local SenseVoice ONNX session across consecutive dictations.
pub struct AsrManager {
    local_cache: Mutex<local_sensevoice::CachedLocalSenseVoice>,
}

impl Default for AsrManager {
    fn default() -> Self {
        Self::new()
    }
}

impl AsrManager {
    pub fn new() -> Self {
        Self {
            local_cache: Mutex::new(local_sensevoice::CachedLocalSenseVoice::default()),
        }
    }

    pub fn transcribe(
        &self,
        cfg: &AppConfig,
        config_path: &Path,
        backend_override: Option<BackendKind>,
        req: &AsrRequest,
    ) -> Result<AsrResult, String> {
        let backend = backend_override.unwrap_or(cfg.asr.active_backend);
        match backend {
            BackendKind::LocalSensevoice => {
                let model_dir = resolve_model_dir(cfg, config_path);
                let mut cache = self
                    .local_cache
                    .lock()
                    .map_err(|_| "本地识别器锁异常".to_string())?;
                cache.transcribe(&model_dir, &cfg.asr.local_sensevoice, req)
            }
            BackendKind::Gpustack => {
                let client = openai_compat::OpenAiCompatAsr::new(
                    "gpustack",
                    cfg.asr.gpustack.as_openai_compat(),
                );
                client.transcribe(req)
            }
            BackendKind::Openai => {
                let client = openai_compat::OpenAiCompatAsr::new("openai", cfg.asr.openai.clone());
                client.transcribe(req)
            }
            BackendKind::Gemini => {
                let client = gemini::GeminiAsr::new(cfg.asr.gemini.clone());
                client.transcribe(req)
            }
        }
    }
}
