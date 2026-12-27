use crate::config::{AppConfig, BackendKind, Language};
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, HGDIOBJ};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    SetForegroundWindow, TrackPopupMenu, HICON, ICONINFO, MF_CHECKED, MF_GRAYED, MF_POPUP,
    MF_SEPARATOR, MF_STRING, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY,
    TPM_RETURNCMD, WM_APP,
};

pub const WM_TRAY_CALLBACK: u32 = WM_APP + 20;

const CMD_BACKEND_BASE: u32 = 100;
const CMD_LANG_BASE: u32 = 200;
const CMD_TOGGLE_POLISH: u32 = 301;
const CMD_TOGGLE_HUD: u32 = 302;
const CMD_TOGGLE_SOUND: u32 = 303;
const CMD_TOGGLE_AUTOSTART: u32 = 304;
const CMD_OPEN_CONFIG: u32 = 401;
const CMD_OPEN_HOTWORDS: u32 = 402;
const CMD_RELOAD: u32 = 403;
const CMD_EXIT: u32 = 499;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayIconState {
    Idle,
    Recording,
    Busy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    SelectBackend(BackendKind),
    SelectLanguage(Language),
    TogglePolish,
    ToggleHud,
    ToggleSound,
    ToggleAutostart,
    OpenConfig,
    OpenHotwords,
    ReloadConfig,
    Exit,
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

pub struct TrayController {
    hwnd: HWND,
    icon_idle: HICON,
    icon_recording: HICON,
    icon_busy: HICON,
}

impl TrayController {
    pub fn install(hwnd: HWND, hotkey_label: &str) -> Result<Self, String> {
        let icon_idle = create_circle_icon(56, 189, 248)?; // Sky blue
        let icon_recording = create_circle_icon(239, 68, 68)?; // Red
        let icon_busy = create_circle_icon(245, 158, 11)?; // Amber

        let nid = make_nid(
            hwnd,
            icon_idle,
            &format!("rime-voice（{hotkey_label} 开关语音输入）"),
        );
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
        if !ok.as_bool() {
            unsafe {
                let _ = DestroyIcon(icon_idle);
                let _ = DestroyIcon(icon_recording);
                let _ = DestroyIcon(icon_busy);
            }
            return Err("添加 Windows 系统托盘图标失败".to_string());
        }

        Ok(Self {
            hwnd,
            icon_idle,
            icon_recording,
            icon_busy,
        })
    }

    pub fn set_state(&self, state: TrayIconState, tip: &str) {
        let icon = match state {
            TrayIconState::Idle => self.icon_idle,
            TrayIconState::Recording => self.icon_recording,
            TrayIconState::Busy => self.icon_busy,
        };
        let nid = make_nid(self.hwnd, icon, tip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn show_context_menu(
        &self,
        cfg: &AppConfig,
        autostart_on: bool,
        phase_label: &str,
    ) -> Option<TrayCommand> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            let backend_menu = CreatePopupMenu().ok()?;
            let lang_menu = CreatePopupMenu().ok()?;

            let header = to_wide(&format!(
                "rime-voice · {}（{} 开关）",
                phase_label,
                cfg.hotkey.trigger.display_zh()
            ));
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(header.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            // Backend submenu
            for (idx, kind) in BackendKind::ALL.iter().enumerate() {
                let label = to_wide(kind.display_zh());
                let flags = if cfg.asr.active_backend == *kind {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(
                    backend_menu,
                    flags,
                    (CMD_BACKEND_BASE + idx as u32) as usize,
                    PCWSTR(label.as_ptr()),
                );
            }
            let backend_title = to_wide(&format!(
                "识别后端 [{}]",
                cfg.asr.active_backend.short_label()
            ));
            let _ = AppendMenuW(
                menu,
                MF_POPUP,
                backend_menu.0 as usize,
                PCWSTR(backend_title.as_ptr()),
            );

            // Language submenu
            for (idx, lang) in Language::ALL.iter().enumerate() {
                let label = to_wide(lang.display_zh());
                let flags = if cfg.general.language == *lang {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(
                    lang_menu,
                    flags,
                    (CMD_LANG_BASE + idx as u32) as usize,
                    PCWSTR(label.as_ptr()),
                );
            }
            let lang_title = to_wide(&format!(
                "识别语言 [{}]",
                cfg.general.language.short_label()
            ));
            let _ = AppendMenuW(
                menu,
                MF_POPUP,
                lang_menu.0 as usize,
                PCWSTR(lang_title.as_ptr()),
            );

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            let add_toggle = |id: u32, text: &str, checked: bool| {
                let w = to_wide(text);
                let flags = if checked {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(menu, flags, id as usize, PCWSTR(w.as_ptr()));
            };
            add_toggle(
                CMD_TOGGLE_POLISH,
                "LLM 润色（去口语/补标点）",
                cfg.polish.enabled,
            );
            add_toggle(CMD_TOGGLE_HUD, "显示浮动状态条", cfg.ui.show_hud);
            add_toggle(CMD_TOGGLE_SOUND, "提示音", cfg.ui.play_sound);
            add_toggle(CMD_TOGGLE_AUTOSTART, "开机自动启动", autostart_on);

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let open_cfg = to_wide("打开配置文件 (config.toml)");
            let open_hw = to_wide("打开热词纠错表 (hotwords.tsv)");
            let reload = to_wide("重新加载配置与热词");
            let exit = to_wide("退出 rime-voice");
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_OPEN_CONFIG as usize,
                PCWSTR(open_cfg.as_ptr()),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_OPEN_HOTWORDS as usize,
                PCWSTR(open_hw.as_ptr()),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_RELOAD as usize,
                PCWSTR(reload.as_ptr()),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT as usize, PCWSTR(exit.as_ptr()));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
                pt.x,
                pt.y,
                Some(0),
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);

            let id = cmd.0 as u32;
            match id {
                0 => None,
                x if (CMD_BACKEND_BASE..CMD_BACKEND_BASE + BackendKind::ALL.len() as u32)
                    .contains(&x) =>
                {
                    Some(TrayCommand::SelectBackend(
                        BackendKind::ALL[(x - CMD_BACKEND_BASE) as usize],
                    ))
                }
                x if (CMD_LANG_BASE..CMD_LANG_BASE + Language::ALL.len() as u32).contains(&x) => {
                    Some(TrayCommand::SelectLanguage(
                        Language::ALL[(x - CMD_LANG_BASE) as usize],
                    ))
                }
                CMD_TOGGLE_POLISH => Some(TrayCommand::TogglePolish),
                CMD_TOGGLE_HUD => Some(TrayCommand::ToggleHud),
                CMD_TOGGLE_SOUND => Some(TrayCommand::ToggleSound),
                CMD_TOGGLE_AUTOSTART => Some(TrayCommand::ToggleAutostart),
                CMD_OPEN_CONFIG => Some(TrayCommand::OpenConfig),
                CMD_OPEN_HOTWORDS => Some(TrayCommand::OpenHotwords),
                CMD_RELOAD => Some(TrayCommand::ReloadConfig),
                CMD_EXIT => Some(TrayCommand::Exit),
                _ => None,
            }
        }
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            let _ = DestroyIcon(self.icon_idle);
            let _ = DestroyIcon(self.icon_recording);
            let _ = DestroyIcon(self.icon_busy);
        }
    }
}

pub fn open_path_in_shell(path: &Path) {
    let verb = to_wide("open");
    let target = to_wide(&path.to_string_lossy());
    unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn make_nid(hwnd: HWND, icon: HICON, tip: &str) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY_CALLBACK,
        hIcon: icon,
        ..Default::default()
    };
    let wide: Vec<u16> = OsStr::new(tip).encode_wide().collect();
    let max_len = nid.szTip.len().saturating_sub(1);
    let copy_len = wide.len().min(max_len);
    nid.szTip[..copy_len].copy_from_slice(&wide[..copy_len]);
    nid
}

/// Procedurally builds a crisp 16x16 BGRA microphone icon with zero external asset files.
fn create_circle_icon(r: u8, g: u8, b: u8) -> Result<HICON, String> {
    const SIZE: i32 = 16;
    let mut bgra = vec![0u8; (SIZE * SIZE * 4) as usize];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - 7.5;
            let dy = y as f32 - 7.5;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = ((y * SIZE + x) * 4) as usize;
            if dist <= 7.2 {
                // Draw a clean white microphone capsule glyph in the center.
                let is_capsule = (6..=9).contains(&x) && (3..=8).contains(&y);
                let is_arc = (y == 9 && (5..=10).contains(&x))
                    || (y == 8 && (x == 5 || x == 10))
                    || (y == 10 && (6..=9).contains(&x));
                let is_stem = (x == 7 || x == 8) && (10..=12).contains(&y);
                let is_base = y == 12 && (5..=10).contains(&x);

                if is_capsule || is_arc || is_stem || is_base {
                    bgra[idx] = 255;
                    bgra[idx + 1] = 255;
                    bgra[idx + 2] = 255;
                    bgra[idx + 3] = 255;
                } else {
                    bgra[idx] = b;
                    bgra[idx + 1] = g;
                    bgra[idx + 2] = r;
                    bgra[idx + 3] = 255;
                }
            }
        }
    }

    let mask_bytes = vec![0u8; ((SIZE * SIZE) / 8) as usize];
    unsafe {
        let color_bmp = CreateBitmap(SIZE, SIZE, 1, 32, Some(bgra.as_ptr().cast()));
        let mask_bmp = CreateBitmap(SIZE, SIZE, 1, 1, Some(mask_bytes.as_ptr().cast()));
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&info).map_err(|e| format!("创建托盘图标失败: {e}"));
        let _ = DeleteObject(HGDIOBJ(color_bmp.0));
        let _ = DeleteObject(HGDIOBJ(mask_bmp.0));
        icon
    }
}
