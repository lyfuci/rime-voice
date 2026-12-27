use crate::asr::{AsrRequest, AsrResult};
use crate::config::{Language, LocalSenseVoiceConfig};
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineSenseVoiceModelConfig};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheKey {
    model_path: PathBuf,
    tokens_path: PathBuf,
    language: Language,
    num_threads: i32,
    use_itn: bool,
}

#[derive(Default)]
pub struct CachedLocalSenseVoice {
    key: Option<CacheKey>,
    recognizer: Option<OfflineRecognizer>,
}

pub fn locate_model_files(model_dir: &Path) -> Result<(PathBuf, PathBuf), String> {
    let int8 = model_dir.join("model.int8.onnx");
    let fp32 = model_dir.join("model.onnx");
    let model_path = if int8.is_file() {
        int8
    } else if fp32.is_file() {
        fp32
    } else {
        return Err(format!(
            "未找到本地 SenseVoice 模型文件（期望 {}/model.int8.onnx）。请运行 `rime-voice download-model` 下载，或在托盘切换到 GPUStack/OpenAI/Gemini 后端。",
            model_dir.display()
        ));
    };

    let tokens_path = model_dir.join("tokens.txt");
    if !tokens_path.is_file() {
        return Err(format!(
            "缺少词表文件 {}，请运行 `rime-voice download-model` 重新下载。",
            tokens_path.display()
        ));
    }

    Ok((model_path, tokens_path))
}

impl CachedLocalSenseVoice {
    pub fn transcribe(
        &mut self,
        model_dir: &Path,
        cfg: &LocalSenseVoiceConfig,
        req: &AsrRequest,
    ) -> Result<AsrResult, String> {
        let (model_path, tokens_path) = locate_model_files(model_dir)?;
        let threads = cfg.num_threads.clamp(1, 16);
        let desired = CacheKey {
            model_path: model_path.clone(),
            tokens_path: tokens_path.clone(),
            language: req.language,
            num_threads: threads,
            use_itn: cfg.use_itn,
        };

        if self.key.as_ref() != Some(&desired) || self.recognizer.is_none() {
            let mut rcfg = OfflineRecognizerConfig::default();
            rcfg.model_config.sense_voice = OfflineSenseVoiceModelConfig {
                model: Some(model_path.to_string_lossy().into_owned()),
                language: Some(req.language.sensevoice_code().to_string()),
                use_itn: cfg.use_itn,
            };
            rcfg.model_config.tokens = Some(tokens_path.to_string_lossy().into_owned());
            rcfg.model_config.provider = Some("cpu".to_string());
            rcfg.model_config.num_threads = threads;

            let rec = OfflineRecognizer::create(&rcfg).ok_or_else(|| {
                format!(
                    "初始化本地 SenseVoice 引擎失败（模型路径：{}）",
                    model_path.display()
                )
            })?;
            self.recognizer = Some(rec);
            self.key = Some(desired);
        }

        let started = Instant::now();
        let recognizer = self.recognizer.as_ref().expect("recognizer initialized");
        let stream = recognizer.create_stream();
        stream.accept_waveform(req.audio.sample_rate as i32, &req.audio.samples);
        recognizer.decode(&stream);

        let text = stream
            .get_result()
            .map(|r| r.text.trim().to_string())
            .unwrap_or_default();

        Ok(AsrResult {
            text,
            backend: "local_sensevoice",
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }
}
