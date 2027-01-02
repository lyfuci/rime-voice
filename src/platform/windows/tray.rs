use crate::config::{AppConfig, BackendKind, Language};
use std::cell::Cell;
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{copy_nonoverlapping, null_mut};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    PostMessageW, SetForegroundWindow, TrackPopupMenu, HICON, HMENU, ICONINFO, MF_CHECKED,
    MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_NONOTIFY, TPM_RETURNCMD, WM_APP, WM_NULL,
};

pub const WM_TRAY_CALLBACK: u32 = WM_APP + 20;

const CMD_BACKEND_BASE: u32 = 100;
const CMD_LANG_BASE: u32 = 200;
const CMD_TOGGLE_POLISH: u32 = 301;
const CMD_TOGGLE_HUD: u32 = 302;
const CMD_TOGGLE_FLOATING_BALL: u32 = 306;
const CMD_TOGGLE_SOUND: u32 = 303;
const CMD_TOGGLE_AUTOSTART: u32 = 304;
const CMD_TOGGLE_PAUSE: u32 = 305;
const CMD_OPEN_WIZARD: u32 = 400;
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
    ToggleFloatingBall,
    ToggleSound,
    ToggleAutostart,
    TogglePause,
    OpenWizard,
    OpenConfig,
    OpenHotwords,
    ReloadConfig,
    Exit,
}

struct MenuGuard(HMENU);
impl Drop for MenuGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.0);
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn copy_wide_into(dst: &mut [u16], text: &str) {
    dst.fill(0);
    let wide: Vec<u16> = OsStr::new(text).encode_wide().collect();
    let max_len = dst.len().saturating_sub(1);
    let copy_len = wide.len().min(max_len);
    dst[..copy_len].copy_from_slice(&wide[..copy_len]);
}

pub struct TrayController {
    hwnd: HWND,
    icon_idle: HICON,
    icon_recording: HICON,
    icon_busy: HICON,
    installed: Cell<bool>,
}

impl TrayController {
    pub fn install(hwnd: HWND, hotkey_label: &str) -> Result<Self, String> {
        let icon_idle = create_circle_icon(56, 189, 248)?; // Sky blue
        let icon_recording = match create_circle_icon(239, 68, 68) {
            Ok(ic) => ic,
            Err(e) => {
                unsafe {
                    let _ = DestroyIcon(icon_idle);
                }
                return Err(e);
            }
        };
        let icon_busy = match create_circle_icon(245, 158, 11) {
            Ok(ic) => ic,
            Err(e) => {
                unsafe {
                    let _ = DestroyIcon(icon_idle);
                    let _ = DestroyIcon(icon_recording);
                }
                return Err(e);
            }
        };

        let nid = make_nid(
            hwnd,
            icon_idle,
            &format!("rime-voice（{hotkey_label} 开关语音输入）"),
        );
        // Never block the UI thread sleeping here (which could stall startup or a keyboard hook).
        // If Explorer's taskbar is not ready yet on Windows autostart, succeed with `installed = false`
        // and let `WM_TASKBARCREATED` + the async retry timer install the icon non-blockingly.
        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();

        Ok(Self {
            hwnd,
            icon_idle,
            icon_recording,
            icon_busy,
            installed: Cell::new(added),
        })
    }

    pub fn is_installed(&self) -> bool {
        self.installed.get()
    }

    pub fn reinstall(&self, state: TrayIconState, tip: &str) -> bool {
        let icon = self.icon_for(state);
        let nid = make_nid(self.hwnd, icon, tip);
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
        if ok {
            self.installed.set(true);
        }
        ok
    }

    pub fn set_state(&self, state: TrayIconState, tip: &str) {
        let icon = self.icon_for(state);
        let nid = make_nid(self.hwnd, icon, tip);
        if !self.installed.get() {
            if unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool() {
                self.installed.set(true);
            }
            return;
        }
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn show_startup_balloon(&self, title: &str, body: &str) {
        if !self.installed.get() {
            return;
        }
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_INFO,
            dwInfoFlags: NIIF_INFO,
            ..Default::default()
        };
        copy_wide_into(&mut nid.szInfoTitle, title);
        copy_wide_into(&mut nid.szInfo, body);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    fn icon_for(&self, state: TrayIconState) -> HICON {
        match state {
            TrayIconState::Idle => self.icon_idle,
            TrayIconState::Recording => self.icon_recording,
            TrayIconState::Busy => self.icon_busy,
        }
    }
}

/// Displays the tray context menu WITHOUT borrowing `DAEMON` so Win32's modal
/// `TrackPopupMenu` message loop can safely re-enter `daemon_wnd_proc`.
pub fn show_context_menu_detached(
    hwnd: HWND,
    cfg: &AppConfig,
    autostart_on: bool,
    paused: bool,
    phase_label: &str,
) -> Option<TrayCommand> {
    unsafe {
        let menu = MenuGuard(CreatePopupMenu().ok()?);
        let backend_menu = CreatePopupMenu().ok()?;
        let lang_menu = match CreatePopupMenu() {
            Ok(m) => m,
            Err(_) => {
                let _ = DestroyMenu(backend_menu);
                return None;
            }
        };

        let header = to_wide(&format!(
            "rime-voice · {}（{} 开关）",
            phase_label,
            cfg.hotkey.trigger.display_zh()
        ));
        let _ = AppendMenuW(menu.0, MF_STRING | MF_GRAYED, 0, PCWSTR(header.as_ptr()));
        let _ = AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null());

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
        // Once attached via MF_POPUP, `menu` owns `backend_menu` and destroys it automatically.
        let _ = AppendMenuW(
            menu.0,
            MF_POPUP,
            backend_menu.0 as usize,
            PCWSTR(backend_title.as_ptr()),
        );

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
            menu.0,
            MF_POPUP,
            lang_menu.0 as usize,
            PCWSTR(lang_title.as_ptr()),
        );

        let _ = AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null());

        let add_toggle = |id: u32, text: &str, checked: bool| {
            let w = to_wide(text);
            let flags = if checked {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(menu.0, flags, id as usize, PCWSTR(w.as_ptr()));
        };
        add_toggle(CMD_TOGGLE_PAUSE, "暂停热键监听", paused);
        add_toggle(
            CMD_TOGGLE_POLISH,
            "LLM 润色（去口语/补标点）",
            cfg.polish.enabled,
        );
        add_toggle(CMD_TOGGLE_HUD, "显示浮动状态条", cfg.ui.show_hud);
        add_toggle(
            CMD_TOGGLE_FLOATING_BALL,
            "显示桌面悬浮球（点击录音）",
            cfg.ui.show_floating_ball,
        );
        add_toggle(CMD_TOGGLE_SOUND, "提示音", cfg.ui.play_sound);
        add_toggle(CMD_TOGGLE_AUTOSTART, "开机自动启动", autostart_on);

        let _ = AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null());
        let open_wizard = to_wide("图形配置向导（浏览器打开）...");
        let open_cfg = to_wide("打开原始配置 (config.toml)");
        let open_hw = to_wide("打开热词纠错表 (hotwords.tsv)");
        let reload = to_wide("重新加载配置与热词");
        let exit = to_wide("退出 rime-voice");
        let _ = AppendMenuW(
            menu.0,
            MF_STRING,
            CMD_OPEN_WIZARD as usize,
            PCWSTR(open_wizard.as_ptr()),
        );
        let _ = AppendMenuW(
            menu.0,
            MF_STRING,
            CMD_OPEN_CONFIG as usize,
            PCWSTR(open_cfg.as_ptr()),
        );
        let _ = AppendMenuW(
            menu.0,
            MF_STRING,
            CMD_OPEN_HOTWORDS as usize,
            PCWSTR(open_hw.as_ptr()),
        );
        let _ = AppendMenuW(
            menu.0,
            MF_STRING,
            CMD_RELOAD as usize,
            PCWSTR(reload.as_ptr()),
        );
        let _ = AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu.0, MF_STRING, CMD_EXIT as usize, PCWSTR(exit.as_ptr()));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu.0,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        // MSDN KB Q135788: post WM_NULL after TrackPopupMenu so menu dismissal behaves reliably.
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));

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
            x if (CMD_LANG_BASE..CMD_LANG_BASE + Language::ALL.len() as u32).contains(&x) => Some(
                TrayCommand::SelectLanguage(Language::ALL[(x - CMD_LANG_BASE) as usize]),
            ),
            CMD_TOGGLE_POLISH => Some(TrayCommand::TogglePolish),
            CMD_TOGGLE_HUD => Some(TrayCommand::ToggleHud),
            CMD_TOGGLE_FLOATING_BALL => Some(TrayCommand::ToggleFloatingBall),
            CMD_TOGGLE_SOUND => Some(TrayCommand::ToggleSound),
            CMD_TOGGLE_AUTOSTART => Some(TrayCommand::ToggleAutostart),
            CMD_TOGGLE_PAUSE => Some(TrayCommand::TogglePause),
            CMD_OPEN_WIZARD => Some(TrayCommand::OpenWizard),
            CMD_OPEN_CONFIG => Some(TrayCommand::OpenConfig),
            CMD_OPEN_HOTWORDS => Some(TrayCommand::OpenHotwords),
            CMD_RELOAD => Some(TrayCommand::ReloadConfig),
            CMD_EXIT => Some(TrayCommand::Exit),
            _ => None,
        }
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        if self.installed.get() {
            let nid = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: 1,
                ..Default::default()
            };
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
        }
        unsafe {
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

pub fn open_url_in_browser(url: &str) {
    let verb = to_wide("open");
    let target = to_wide(url);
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
    copy_wide_into(&mut nid.szTip, tip);
    nid
}

/// Procedurally builds a crisp HiDPI 32x32 32-bit ARGB DIB microphone icon with proper mask.
fn create_circle_icon(r: u8, g: u8, b: u8) -> Result<HICON, String> {
    const SIZE: i32 = 32;
    let mut bgra = vec![0u8; (SIZE * SIZE * 4) as usize];
    let row_mask_bytes = (SIZE / 8) as usize;
    let mut mask_bytes = vec![0u8; (SIZE as usize) * row_mask_bytes];

    for y in 0..SIZE {
        for x in 0..SIZE {
            let fx = x as f32 - 15.5;
            let fy = y as f32 - 15.5;
            let dist = (fx * fx + fy * fy).sqrt();
            let idx = ((y * SIZE + x) * 4) as usize;

            if dist <= 14.8 {
                let alpha = if dist > 13.8 {
                    ((14.8 - dist) * 255.0).clamp(0.0, 255.0) as u8
                } else {
                    255
                };
                let dx = fx.abs();
                let in_capsule = dx <= 3.6
                    && (-9.5..=1.5).contains(&fy)
                    && (fy >= -6.5 || (dx * dx + (fy + 6.5) * (fy + 6.5)).sqrt() <= 3.6)
                    && (fy <= -1.5 || (dx * dx + (fy + 1.5) * (fy + 1.5)).sqrt() <= 3.6);
                let arc_r = (dx * dx + (fy + 0.5) * (fy + 0.5)).sqrt();
                let in_arc = fy >= -1.0 && (5.2..=7.2).contains(&arc_r);
                let in_stem = dx <= 1.2 && (6.5..=10.2).contains(&fy);
                let in_base = dx <= 4.6 && (9.5..=11.4).contains(&fy);

                if in_capsule || in_arc || in_stem || in_base {
                    bgra[idx] = 255;
                    bgra[idx + 1] = 255;
                    bgra[idx + 2] = 255;
                    bgra[idx + 3] = alpha;
                } else {
                    let a_f = alpha as f32 / 255.0;
                    bgra[idx] = (b as f32 * a_f).round() as u8;
                    bgra[idx + 1] = (g as f32 * a_f).round() as u8;
                    bgra[idx + 2] = (r as f32 * a_f).round() as u8;
                    bgra[idx + 3] = alpha;
                }
            } else {
                let byte_idx = (y as usize) * row_mask_bytes + (x as usize) / 8;
                mask_bytes[byte_idx] |= 0x80 >> (x % 8);
            }
        }
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE,
            biHeight: -SIZE,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    unsafe {
        let hdc = CreateCompatibleDC(None);
        let mut bits_ptr: *mut core::ffi::c_void = null_mut();
        let color_bmp =
            match CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) {
                Ok(bmp) => bmp,
                Err(e) => {
                    let _ = DeleteDC(hdc);
                    return Err(format!("创建 32-bit DIB 托盘位图失败: {e}"));
                }
            };
        if !bits_ptr.is_null() {
            copy_nonoverlapping(bgra.as_ptr(), bits_ptr as *mut u8, bgra.len());
        }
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
        let _ = DeleteDC(hdc);
        icon
    }
}
