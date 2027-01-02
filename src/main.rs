#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use clap::{Parser, Subcommand};
use rime_voice::asr::{local_sensevoice, AsrManager, AsrRequest};
use rime_voice::audio_util::decode_wav_file;
use rime_voice::config::{
    default_config_path, init_files, load_or_init, resolve_hotwords_path, resolve_model_dir,
    resolve_secret, BackendKind, Language,
};
use rime_voice::config_ui;
use rime_voice::model_download::download_sensevoice_model;
use rime_voice::platform;
use rime_voice::polish::polish_text;
use rime_voice::postprocess::HotwordReplacer;
use rime_voice::remote::KeyboardDeviceKind;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "rime-voice",
    version,
    about = "轻量级全局语音输入伴侣（默认右 Alt 开始/停止，与 Rime/小狼毫 及任意 Windows 应用协同）"
)]
struct Cli {
    /// 指定配置文件路径（默认 %APPDATA%/rime-voice/config.toml）
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// 启动托盘常驻语音输入（无参数时的默认行为）
    Run,
    /// 打开本地图形配置向导网页（含 Google AI Studio / GPUStack / OpenAI / Groq / 硅基流动 一键预设）
    Config,
    /// 自检配置、热词表、模型文件与麦克风设备
    Doctor,
    /// 初始化默认 config.toml 与 hotwords.tsv
    InitConfig {
        /// 覆盖已存在的配置文件
        #[arg(long)]
        force: bool,
    },
    /// 下载本地离线 SenseVoice-Small INT8 模型（约 230MB，支持中/英/日）
    DownloadModel {
        /// 自定义 HuggingFace 镜像地址（默认读取 HF_ENDPOINT 或 https://hf-mirror.com）
        #[arg(long)]
        endpoint: Option<String>,
        /// 强制重新下载
        #[arg(long)]
        force: bool,
    },
    /// 列出系统可用的麦克风输入设备
    ListMics,
    /// 端到端测试：对本地 WAV 音频执行识别、热词替换与可选润色
    Transcribe {
        /// WAV 音频路径（支持 16-bit PCM / 32-bit float，任意采样率）
        wav: PathBuf,
        /// 覆盖识别后端（local_sensevoice / gpustack / openai / gemini）
        #[arg(long)]
        backend: Option<String>,
        /// 覆盖识别语言（auto / zh / en / ja）
        #[arg(long)]
        lang: Option<String>,
        /// 强制开启 LLM 润色
        #[arg(long)]
        polish: bool,
    },
}

fn should_attach_console(args: &[String]) -> bool {
    let mut i = 1usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--config" {
            i += 2;
            continue;
        }
        if a.starts_with("--config=") {
            i += 1;
            continue;
        }
        if a == "run" {
            return false;
        }
        // Any other subcommand or flag (--help / -h / --version / doctor / download-model / ...)
        return true;
    }
    false
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if should_attach_console(&args) {
        platform::attach_parent_console_if_needed();
    }

    let cli = Cli::parse();
    let config_path = cli.config.unwrap_or_else(default_config_path);

    let is_daemon = matches!(cli.command, None | Some(Command::Run));
    let res = match cli.command.unwrap_or(Command::Run) {
        Command::Run => platform::run_daemon(config_path),
        Command::Config => run_config_wizard(&config_path),
        Command::InitConfig { force } => init_files(&config_path, force).map(|_| {
            println!("已生成配置：{}", config_path.display());
        }),
        Command::DownloadModel { endpoint, force } => {
            let cfg = load_or_init(&config_path).unwrap_or_default();
            let model_dir = resolve_model_dir(&cfg, &config_path);
            download_sensevoice_model(&model_dir, endpoint.as_deref(), force)
        }
        Command::ListMics => {
            let default_mic = platform::default_input_device_name();
            let mics = platform::list_input_devices();
            println!(
                "默认麦克风：{}",
                default_mic.as_deref().unwrap_or("<未检测到>")
            );
            println!("可用输入设备（{} 个）：", mics.len());
            for (idx, name) in mics.iter().enumerate() {
                println!("  {}. {}", idx + 1, name);
            }
            Ok(())
        }
        Command::Doctor => run_doctor(&config_path),
        Command::Transcribe {
            wav,
            backend,
            lang,
            polish,
        } => run_transcribe(
            &config_path,
            &wav,
            backend.as_deref(),
            lang.as_deref(),
            polish,
        ),
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            if is_daemon {
                platform::show_startup_error(&err);
            }
            eprintln!("错误：{err}");
            ExitCode::FAILURE
        }
    }
}

fn run_config_wizard(config_path: &Path) -> Result<(), String> {
    let _ = load_or_init(config_path)?;
    let handle = config_ui::spawn_config_server(
        config_path.to_path_buf(),
        std::sync::Arc::new(AsrManager::new()),
        std::sync::Arc::new(|| {
            platform::notify_running_daemon_reload();
        }),
    )?;
    println!("图形配置向导已启动：{}", handle.url);
    println!("浏览器中点击「保存并立即生效」会自动写入配置并通知托盘程序热重载；按 Ctrl+C 退出。");
    platform::open_url(&handle.url);
    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}

fn run_doctor(config_path: &Path) -> Result<(), String> {
    let cfg = load_or_init(config_path)?;
    let hw_path = resolve_hotwords_path(&cfg, config_path);
    let replacer = HotwordReplacer::load_file(&hw_path)?;
    let model_dir = resolve_model_dir(&cfg, config_path);
    let local_model_ok = local_sensevoice::locate_model_files(&model_dir).is_ok();
    let default_mic = platform::default_input_device_name();
    let mics = platform::list_input_devices();

    println!("=== rime-voice doctor ===");
    println!("配置文件     : {}", config_path.display());
    println!(
        "热词表       : {}（{} 条纠错规则 / {} 个提示词）",
        hw_path.display(),
        replacer.rule_count(),
        replacer.hint_count()
    );
    println!(
        "触发热键     : {}（Esc 取消：{}，防抖 {}ms，远程隔离：{}）",
        cfg.hotkey.trigger.display_zh(),
        cfg.hotkey.cancel_with_escape,
        cfg.hotkey.debounce_ms,
        if cfg.hotkey.ignore_remote_input {
            "开"
        } else {
            "关"
        }
    );
    if let Some((is_rdp, keyboards)) = platform::keyboard_diagnostics() {
        let phys = keyboards
            .iter()
            .filter(|(_, k)| *k == KeyboardDeviceKind::Physical)
            .count();
        let virt = keyboards.len().saturating_sub(phys);
        println!(
            "会话与键盘   : {}（物理键盘 {} 个 / 虚拟或远程键盘 {} 个）",
            if is_rdp {
                "远程桌面会话 (RDP)"
            } else {
                "本机控制台会话"
            },
            phys,
            virt
        );
        for (name, kind) in &keyboards {
            let tag = match kind {
                KeyboardDeviceKind::Physical => "物理",
                KeyboardDeviceKind::VirtualOrRemote => "虚拟/远程",
            };
            println!("  - [{tag}] {name}");
        }
    }
    println!(
        "当前后端     : {} ({})",
        cfg.asr.active_backend.display_zh(),
        cfg.asr.active_backend.id()
    );
    println!("当前语言     : {}", cfg.general.language.display_zh());
    println!(
        "LLM 润色     : {}（{:?} | {} | model={}）",
        if cfg.polish.enabled { "开" } else { "关" },
        cfg.polish.provider,
        cfg.polish.base_url,
        cfg.polish.model
    );
    println!(
        "本地模型     : {}（目录：{}）",
        if local_model_ok {
            "已就绪"
        } else {
            "未下载（运行 `rime-voice download-model` 获取）"
        },
        model_dir.display()
    );
    println!(
        "GPUStack配置 : {} | model={} | key={}",
        cfg.asr.gpustack.base_url,
        cfg.asr.gpustack.model,
        if resolve_secret(&cfg.asr.gpustack.api_key, &cfg.asr.gpustack.api_key_env).is_some() {
            "已配置"
        } else {
            "未配置（若服务端未鉴权可留空）"
        }
    );
    println!(
        "OpenAI配置   : {} | model={} | key={}",
        cfg.asr.openai.base_url,
        cfg.asr.openai.model,
        if resolve_secret(&cfg.asr.openai.api_key, &cfg.asr.openai.api_key_env).is_some() {
            "已配置"
        } else {
            "未配置"
        }
    );
    println!(
        "Gemini配置   : {} | model={} | key={}",
        cfg.asr.gemini.base_url,
        cfg.asr.gemini.model,
        if resolve_secret(&cfg.asr.gemini.api_key, &cfg.asr.gemini.api_key_env).is_some() {
            "已配置"
        } else {
            "未配置"
        }
    );
    println!(
        "桌面悬浮球   : {}（可在设置向导或托盘菜单开启）",
        if cfg.ui.show_floating_ball {
            "开"
        } else {
            "关"
        }
    );
    println!(
        "默认麦克风   : {}（共 {} 个输入设备）",
        default_mic.as_deref().unwrap_or("<未检测到>"),
        mics.len()
    );
    Ok(())
}

fn run_transcribe(
    config_path: &Path,
    wav: &Path,
    backend: Option<&str>,
    lang: Option<&str>,
    force_polish: bool,
) -> Result<(), String> {
    let mut cfg = load_or_init(config_path)?;
    let backend_override = backend.map(BackendKind::parse_cli).transpose()?;
    if let Some(l) = lang {
        cfg.general.language = Language::parse_cli(l)?;
    }
    let hw_path = resolve_hotwords_path(&cfg, config_path);
    let replacer = HotwordReplacer::load_file(&hw_path)?;
    let clip = decode_wav_file(wav)?;

    let manager = AsrManager::new();
    let req = AsrRequest {
        audio: clip,
        language: cfg.general.language,
        hotwords: replacer.prompt_hints(40),
    };
    let res = manager.transcribe(&cfg, config_path, backend_override, &req)?;
    let cleaned = replacer.apply(&res.text);

    let use_polish = force_polish || cfg.polish.enabled;
    let final_text = if use_polish && !cleaned.is_empty() {
        match polish_text(
            &cfg.polish,
            &cleaned,
            cfg.general.language,
            &replacer.prompt_hints(40),
        ) {
            Ok(p) if !p.is_empty() => p,
            Ok(_) => cleaned.clone(),
            Err(e) => {
                eprintln!("[警告] LLM 润色失败，回退到原始识别结果：{e}");
                cleaned.clone()
            }
        }
    } else {
        cleaned.clone()
    };

    println!("[backend={} | {}ms]", res.backend, res.elapsed_ms);
    if cleaned != res.text.trim() {
        println!("raw    : {}", res.text.trim());
        println!("cleaned: {cleaned}");
    }
    if final_text != cleaned {
        println!("polish : {final_text}");
    } else {
        println!("{final_text}");
    }
    Ok(())
}
