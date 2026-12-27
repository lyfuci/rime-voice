#[cfg(windows)]
pub mod windows;

use crate::remote::KeyboardDeviceKind;
use std::path::PathBuf;

pub fn keyboard_diagnostics() -> Option<(bool, Vec<(String, KeyboardDeviceKind)>)> {
    #[cfg(windows)]
    {
        Some(windows::hotkey_win::keyboard_diagnostics())
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn list_input_devices() -> Vec<String> {
    #[cfg(windows)]
    {
        windows::audio::list_input_devices()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

pub fn default_input_device_name() -> Option<String> {
    #[cfg(windows)]
    {
        use cpal::traits::{DeviceTrait, HostTrait};
        cpal::default_host()
            .default_input_device()
            .and_then(|d| d.name().ok())
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn run_daemon(config_path: PathBuf) -> Result<(), String> {
    #[cfg(windows)]
    {
        windows::run_daemon(config_path)
    }
    #[cfg(not(windows))]
    {
        let _ = config_path;
        Err("全局热键托盘守护模式当前仅支持 Windows；在 Linux/WSL 下可使用 `doctor` / `transcribe` / `download-model` 子命令。".to_string())
    }
}

pub fn open_url(url: &str) {
    #[cfg(windows)]
    {
        windows::tray::open_url_in_browser(url);
    }
    #[cfg(not(windows))]
    {
        let _ = url;
    }
}

pub fn notify_running_daemon_reload() {
    #[cfg(windows)]
    {
        windows::notify_running_daemon_reload();
    }
}

pub fn show_startup_error(msg: &str) {
    #[cfg(windows)]
    {
        windows::show_error_dialog("rime-voice 启动失败", msg);
    }
    #[cfg(not(windows))]
    {
        eprintln!("错误：{msg}");
    }
}

#[cfg(windows)]
pub fn attach_parent_console_if_needed() {
    windows::attach_parent_console_if_needed();
}

#[cfg(not(windows))]
pub fn attach_parent_console_if_needed() {}
