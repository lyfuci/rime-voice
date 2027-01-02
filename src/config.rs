use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static SAVE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyKind {
    #[default]
    RightAlt,
    LeftAlt,
    RightCtrl,
    CapsLock,
    F8,
    F9,
}

impl HotkeyKind {
    pub fn display_zh(self) -> &'static str {
        match self {
            Self::RightAlt => "右 Alt",
            Self::LeftAlt => "左 Alt",
            Self::RightCtrl => "右 Ctrl",
            Self::CapsLock => "CapsLock",
            Self::F8 => "F8",
            Self::F9 => "F9",
        }
    }

    pub fn is_modifier(self) -> bool {
        matches!(self, Self::RightAlt | Self::LeftAlt | Self::RightCtrl)
    }

    pub fn is_alt(self) -> bool {
        matches!(self, Self::RightAlt | Self::LeftAlt)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Auto,
    Zh,
    En,
    Ja,
}

impl Language {
    pub const ALL: [Language; 4] = [Language::Auto, Language::Zh, Language::En, Language::Ja];

    pub fn display_zh(self) -> &'static str {
        match self {
            Self::Auto => "自动（中/英/日）",
            Self::Zh => "中文",
            Self::En => "English",
            Self::Ja => "日本語",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::Zh => "中",
            Self::En => "EN",
            Self::Ja => "日",
        }
    }

    /// Value passed to `OfflineSenseVoiceModelConfig.language`.
    pub fn sensevoice_code(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Zh => "zh",
            Self::En => "en",
            Self::Ja => "ja",
        }
    }

    /// ISO-639-1 code passed to OpenAI-compatible `/v1/audio/transcriptions` (`None` lets model auto-detect).
    pub fn iso_code(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Zh => Some("zh"),
            Self::En => Some("en"),
            Self::Ja => Some("ja"),
        }
    }

    pub fn parse_cli(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Ok(Self::Auto),
            "zh" | "cn" | "chinese" => Ok(Self::Zh),
            "en" | "english" => Ok(Self::En),
            "ja" | "jp" | "japanese" => Ok(Self::Ja),
            other => Err(format!("不支持的语言 '{other}'，可选：auto / zh / en / ja")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    #[default]
    LocalSensevoice,
    Gpustack,
    Openai,
    Gemini,
}

impl BackendKind {
    pub const ALL: [BackendKind; 4] = [
        BackendKind::LocalSensevoice,
        BackendKind::Gpustack,
        BackendKind::Openai,
        BackendKind::Gemini,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::LocalSensevoice => "local_sensevoice",
            Self::Gpustack => "gpustack",
            Self::Openai => "openai",
            Self::Gemini => "gemini",
        }
    }

    pub fn display_zh(self) -> &'static str {
        match self {
            Self::LocalSensevoice => "本地 SenseVoice (CPU 离线)",
            Self::Gpustack => "GPUStack (qwen3-asr)",
            Self::Openai => "OpenAI 兼容 API",
            Self::Gemini => "Google Gemini",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::LocalSensevoice => "SenseVoice",
            Self::Gpustack => "GPUStack",
            Self::Openai => "OpenAI",
            Self::Gemini => "Gemini",
        }
    }

    pub fn parse_cli(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "local" | "local_sensevoice" | "sensevoice" => Ok(Self::LocalSensevoice),
            "gpustack" | "qwen3-asr" | "qwen3_asr" => Ok(Self::Gpustack),
            "openai" | "openai_compat" => Ok(Self::Openai),
            "gemini" => Ok(Self::Gemini),
            other => Err(format!(
                "不支持的后端 '{other}'，可选：local_sensevoice / gpustack / openai / gemini"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum InjectMode {
    #[default]
    Auto,
    Clipboard,
    SendInput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PolishProvider {
    #[default]
    OpenaiCompatible,
    Gemini,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub general: GeneralConfig,
    pub hotkey: HotkeyConfig,
    pub audio: AudioConfig,
    pub asr: AsrConfig,
    pub polish: PolishConfig,
    pub ui: UiConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub language: Language,
    pub inject_mode: InjectMode,
    /// Optional path to hotwords TSV file; empty uses `<config_dir>/hotwords.tsv`.
    pub hotwords_file: String,
    /// Restore original clipboard text after paste in clipboard/auto mode.
    pub restore_clipboard: bool,
    /// In `auto` mode for local (non-remote) apps, single-line text up to this many UTF-16
    /// code units is typed directly via Unicode `SendInput` without touching the clipboard.
    pub send_input_max_chars: usize,
    /// Delay (ms) between writing clipboard and sending `Ctrl+V` for local apps.
    pub clipboard_pre_paste_delay_ms: u64,
    /// Maximum wait (ms) after `Ctrl+V` before silently restoring local clipboard when
    /// delayed-render consumption is not observed.
    pub clipboard_restore_delay_ms: u64,
    /// Delay (ms) between writing clipboard and sending `Ctrl+V` when targeting a remote
    /// desktop client window, allowing remote clipboard sync to propagate first.
    pub remote_pre_paste_delay_ms: u64,
    /// Wait (ms) after `Ctrl+V` before silently restoring clipboard when targeting a remote
    /// desktop client window.
    pub remote_restore_delay_ms: u64,
    /// Additional executable names (e.g. `"myrdp.exe"` or `"novnc"`) treated as remote-desktop
    /// / clipboard-bridge clients alongside the built-in list.
    pub extra_remote_clients: Vec<String>,
    /// Attach `ExcludeClipboardContentFromMonitorProcessing` when pasting into local apps.
    /// Set `false` if a local/WSLg clipboard bridge needs to observe local pastes.
    pub exclude_clipboard_monitors: bool,
    /// Abort injection instead of typing/pasting into a different application if foreground
    /// focus switched to another process after recording stopped.
    pub abort_on_focus_change: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            language: Language::Auto,
            inject_mode: InjectMode::Auto,
            hotwords_file: String::new(),
            restore_clipboard: true,
            send_input_max_chars: 160,
            clipboard_pre_paste_delay_ms: 20,
            clipboard_restore_delay_ms: 500,
            remote_pre_paste_delay_ms: 180,
            remote_restore_delay_ms: 1200,
            extra_remote_clients: Vec::new(),
            exclude_clipboard_monitors: true,
            abort_on_focus_change: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    pub trigger: HotkeyKind,
    pub cancel_with_escape: bool,
    pub debounce_ms: u64,
    /// Ignore keystrokes originating from remote desktop sessions (RDP) or virtual HID
    /// keyboard drivers (e.g. NetEase UU Remote / GameViewer VHF, Parsec, ViGEm) so a
    /// controlled PC never triggers simultaneously with the local controller PC.
    pub ignore_remote_input: bool,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            trigger: HotkeyKind::RightAlt,
            cancel_with_escape: true,
            debounce_ms: 150,
            ignore_remote_input: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// Optional substring matching preferred microphone name; empty = system default device.
    pub input_device: String,
    pub min_duration_ms: u64,
    pub max_duration_sec: u64,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            input_device: String::new(),
            min_duration_ms: 250,
            max_duration_sec: 90,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AsrConfig {
    pub active_backend: BackendKind,
    pub local_sensevoice: LocalSenseVoiceConfig,
    pub gpustack: GpuStackConfig,
    pub openai: OpenAiCompatConfig,
    pub gemini: GeminiConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuStackConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub api_key_env: String,
    pub timeout_sec: u64,
    pub send_hotwords_prompt: bool,
}

impl Default for GpuStackConfig {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1/v1".to_string(),
            model: "qwen3-asr".to_string(),
            api_key: String::new(),
            api_key_env: "GPUSTACK_API_KEY".to_string(),
            timeout_sec: 30,
            send_hotwords_prompt: true,
        }
    }
}

impl GpuStackConfig {
    pub fn as_openai_compat(&self) -> OpenAiCompatConfig {
        OpenAiCompatConfig {
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            api_key: self.api_key.clone(),
            api_key_env: self.api_key_env.clone(),
            timeout_sec: self.timeout_sec,
            send_hotwords_prompt: self.send_hotwords_prompt,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalSenseVoiceConfig {
    /// Directory containing `model.int8.onnx` (or `model.onnx`) and `tokens.txt`.
    /// Empty uses `<config_dir>/models/sense-voice-small`.
    pub model_dir: String,
    pub num_threads: i32,
    pub use_itn: bool,
}

impl Default for LocalSenseVoiceConfig {
    fn default() -> Self {
        Self {
            model_dir: String::new(),
            num_threads: 4,
            use_itn: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenAiCompatConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub api_key_env: String,
    pub timeout_sec: u64,
    pub send_hotwords_prompt: bool,
}

impl Default for OpenAiCompatConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.openai.com/v1".to_string(),
            model: "gpt-4o-mini-transcribe".to_string(),
            api_key: String::new(),
            api_key_env: "OPENAI_API_KEY".to_string(),
            timeout_sec: 30,
            send_hotwords_prompt: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeminiConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub api_key_env: String,
    pub timeout_sec: u64,
}

impl Default for GeminiConfig {
    fn default() -> Self {
        Self {
            base_url: "https://generativelanguage.googleapis.com".to_string(),
            model: "gemini-flash-latest".to_string(),
            api_key: String::new(),
            api_key_env: "GEMINI_API_KEY".to_string(),
            timeout_sec: 30,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PolishConfig {
    pub enabled: bool,
    pub provider: PolishProvider,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub api_key_env: String,
    pub timeout_sec: u64,
    pub system_prompt: String,
}

impl Default for PolishConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: PolishProvider::OpenaiCompatible,
            base_url: "http://127.0.0.1/v1".to_string(),
            model: "qwen3".to_string(),
            api_key: String::new(),
            api_key_env: "GPUSTACK_API_KEY".to_string(),
            timeout_sec: 12,
            system_prompt: default_polish_prompt().to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub show_hud: bool,
    pub play_sound: bool,
    /// Show an always-on-top, non-focus-stealing clickable desktop floating ball (opt-in).
    pub show_floating_ball: bool,
    /// Saved screen coordinates of the floating ball (`None` = bottom-right of primary work area).
    pub floating_ball_x: Option<i32>,
    pub floating_ball_y: Option<i32>,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            show_hud: true,
            play_sound: true,
            show_floating_ball: false,
            floating_ball_x: None,
            floating_ball_y: None,
        }
    }
}

pub fn default_polish_prompt() -> &'static str {
    "你是语音输入文本润色助手。只修正语音转文字产生的同音错字、口语冗余词（如嗯、呃、那个、就是说）和标点符号，保持原意、人称与原始语言（中/英/日），绝不回答用户的问题、不添加任何解释或前缀。只输出整理后的最终文本。"
}

pub fn config_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("RIME_VOICE_CONFIG_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rime-voice")
}

pub fn default_config_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn resolve_hotwords_path(cfg: &AppConfig, config_file: &Path) -> PathBuf {
    let base_dir = config_file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(config_dir);
    let trimmed = cfg.general.hotwords_file.trim();
    if !trimmed.is_empty() {
        let p = Path::new(trimmed);
        return if p.is_absolute() {
            p.to_path_buf()
        } else {
            base_dir.join(p)
        };
    }
    base_dir.join("hotwords.tsv")
}

pub fn resolve_model_dir(cfg: &AppConfig, config_file: &Path) -> PathBuf {
    let base_dir = config_file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(config_dir);
    let trimmed = cfg.asr.local_sensevoice.model_dir.trim();
    if !trimmed.is_empty() {
        let p = Path::new(trimmed);
        return if p.is_absolute() {
            p.to_path_buf()
        } else {
            base_dir.join(p)
        };
    }
    base_dir.join("models").join("sense-voice-small")
}

pub fn resolve_secret(direct: &str, env_var: &str) -> Option<String> {
    let direct_trimmed = direct.trim();
    if !direct_trimmed.is_empty() {
        return Some(direct_trimmed.to_string());
    }
    let env_name = env_var.trim();
    if env_name.is_empty() {
        return None;
    }
    std::env::var(env_name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub fn default_hotwords_tsv() -> &'static str {
    "# rime-voice 自定义热词与同音纠错表（UTF-8，Tab 分隔）\n\
# 格式 1（替换纠错）：错词<TAB>正确词\n\
# 格式 2（仅热词提示）：正确词（无 Tab，传给 GPUStack / OpenAI / Gemini 作上下文提示）\n\
# 修改保存后，可在托盘右键点击「重新加载配置」立即生效。\n\
\n\
Cloud Code\tClaude Code\n\
克劳德\tClaude\n\
小狼毫\t小狼毫\n\
Rime\n\
WSL\n\
GitHub\n\
GPUStack\n\
Qwen3-ASR\n"
}

pub fn load_or_init(config_path: &Path) -> Result<AppConfig, String> {
    if !config_path.exists() {
        init_files(config_path, false)?;
    }
    let raw = fs::read_to_string(config_path)
        .map_err(|e| format!("读取配置失败 ({}): {e}", config_path.display()))?;
    toml::from_str::<AppConfig>(&raw)
        .map_err(|e| format!("解析配置失败 ({}): {e}", config_path.display()))
}

pub fn init_files(config_path: &Path, overwrite: bool) -> Result<(), String> {
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建配置目录失败 ({}): {e}", parent.display()))?;
    }
    if overwrite || !config_path.exists() {
        let cfg = AppConfig::default();
        save_config(config_path, &cfg)?;
    }
    let hotwords_path = config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join("hotwords.tsv"))
        .unwrap_or_else(|| PathBuf::from("hotwords.tsv"));
    // Never clobber an existing user hotwords.tsv even on `init-config --force`.
    if !hotwords_path.exists() {
        fs::write(&hotwords_path, default_hotwords_tsv())
            .map_err(|e| format!("写入默认热词表失败 ({}): {e}", hotwords_path.display()))?;
    }
    Ok(())
}

pub fn save_config(config_path: &Path, cfg: &AppConfig) -> Result<(), String> {
    if let Some(parent) = config_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建配置目录失败 ({}): {e}", parent.display()))?;
    }
    let body = toml::to_string_pretty(cfg).map_err(|e| format!("序列化配置失败: {e}"))?;
    let header = "# rime-voice 配置文件\n\
# 热键默认 right_alt（可选：right_alt / left_alt / right_ctrl / caps_lock / f8 / f9）\n\
# 后端可选：local_sensevoice（默认本地CPU离线）/ gpustack（本地 qwen3-asr）/ openai / gemini\n\
# 语言可选：auto / zh / en / ja\n\n";
    let seq = SAVE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base_name = config_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("config.toml");
    let tmp = config_path.with_file_name(format!("{base_name}.tmp.{}.{seq}", std::process::id()));
    fs::write(&tmp, format!("{header}{body}"))
        .map_err(|e| format!("写入临时配置失败 ({}): {e}", tmp.display()))?;
    // `std::fs::rename` replaces an existing destination atomically on both Unix (`rename(2)`)
    // and Windows (`MoveFileExW` with `MOVEFILE_REPLACE_EXISTING`). Never delete `config_path`
    // first — retry briefly instead in case another thread or antivirus momentarily holds a handle.
    let mut last_err = None;
    for attempt in 0..4 {
        match fs::rename(&tmp, config_path) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                if attempt < 3 {
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(format!(
        "写入配置失败 ({}): {}",
        config_path.display(),
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_round_trips_toml() {
        let cfg = AppConfig::default();
        let text = toml::to_string_pretty(&cfg).unwrap();
        let parsed: AppConfig = toml::from_str(&text).unwrap();
        assert_eq!(parsed.hotkey.trigger, HotkeyKind::RightAlt);
        assert_eq!(parsed.general.language, Language::Auto);
        assert_eq!(parsed.asr.active_backend, BackendKind::LocalSensevoice);
        assert_eq!(parsed.asr.gpustack.model, "qwen3-asr");
        assert_eq!(parsed.asr.gpustack.base_url, "http://127.0.0.1/v1");
        assert!(!parsed.polish.enabled);
        assert!(!parsed.ui.show_floating_ball);
        assert_eq!(parsed.ui.floating_ball_x, None);
        assert_eq!(parsed.ui.floating_ball_y, None);
    }

    #[test]
    fn floating_ball_config_round_trips_toml() {
        let mut cfg = AppConfig::default();
        cfg.ui.show_floating_ball = true;
        cfg.ui.floating_ball_x = Some(1420);
        cfg.ui.floating_ball_y = Some(860);
        let text = toml::to_string_pretty(&cfg).unwrap();
        let parsed: AppConfig = toml::from_str(&text).unwrap();
        assert!(parsed.ui.show_floating_ball);
        assert_eq!(parsed.ui.floating_ball_x, Some(1420));
        assert_eq!(parsed.ui.floating_ball_y, Some(860));
    }

    #[test]
    fn partial_toml_fills_defaults() {
        let parsed: AppConfig = toml::from_str(
            r#"
[asr]
active_backend = "gpustack"
[asr.gpustack]
model = "Qwen/Qwen3-ASR-1.7B"
"#,
        )
        .unwrap();
        assert_eq!(parsed.asr.active_backend, BackendKind::Gpustack);
        assert_eq!(parsed.asr.gpustack.model, "Qwen/Qwen3-ASR-1.7B");
        assert_eq!(parsed.asr.gpustack.base_url, "http://127.0.0.1/v1");
        assert_eq!(parsed.hotkey.trigger, HotkeyKind::RightAlt);
        assert!(parsed.hotkey.ignore_remote_input);
        assert_eq!(parsed.general.send_input_max_chars, 160);
        assert_eq!(parsed.general.clipboard_restore_delay_ms, 500);
        assert_eq!(parsed.general.remote_pre_paste_delay_ms, 180);
        assert_eq!(parsed.general.remote_restore_delay_ms, 1200);
        assert!(parsed.general.exclude_clipboard_monitors);
        assert!(!parsed.general.abort_on_focus_change);
    }

    #[test]
    fn resolve_secret_prefers_direct_value() {
        assert_eq!(
            resolve_secret("sk-direct", "NON_EXISTENT_ENV_XYZ").as_deref(),
            Some("sk-direct")
        );
        assert_eq!(resolve_secret("  ", "NON_EXISTENT_ENV_XYZ"), None);
    }

    #[test]
    fn concurrent_save_config_preserves_valid_file() {
        let dir = std::env::temp_dir().join(format!("rime_voice_save_race_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cfg_path = dir.join("config.toml");
        save_config(&cfg_path, &AppConfig::default()).unwrap();

        let handles: Vec<_> = (0..6)
            .map(|i| {
                let p = cfg_path.clone();
                std::thread::spawn(move || {
                    for j in 0..8 {
                        let mut cfg = AppConfig::default();
                        cfg.audio.min_duration_ms = 200 + (i * 10 + j) as u64;
                        save_config(&p, &cfg).unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let final_cfg = load_or_init(&cfg_path).unwrap();
        assert!(final_cfg.audio.min_duration_ms >= 200);
        let _ = fs::remove_dir_all(&dir);
    }
}
