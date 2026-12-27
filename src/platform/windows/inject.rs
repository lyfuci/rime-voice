use crate::config::InjectMode;
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::ptr::copy_nonoverlapping;
use std::thread;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, CountClipboardFormats, EmptyClipboard, GetClipboardData,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
};

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

struct TempOwnerWindow(HWND);

impl TempOwnerWindow {
    fn create() -> Result<Self, String> {
        let class: Vec<u16> = OsStr::new("STATIC").encode_wide().chain(Some(0)).collect();
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
            .map_err(|e| format!("创建剪贴板属主窗口失败: {e}"))?
        };
        Ok(Self(hwnd))
    }
}

impl Drop for TempOwnerWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

enum ClipboardSnapshot {
    Empty,
    Text(String),
    NonText,
}

pub fn inject_text(text: &str, mode: InjectMode, restore_clipboard: bool) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    wait_for_modifiers_released(Duration::from_millis(350));

    let utf16: Vec<u16> = text.encode_utf16().collect();
    match mode {
        InjectMode::SendInput => inject_via_send_input(&utf16),
        InjectMode::Clipboard => inject_via_clipboard(text, restore_clipboard),
        InjectMode::Auto => {
            let prefer_direct = utf16.len() <= 12 && !text.contains('\n') && !text.contains('\r');
            if prefer_direct {
                return inject_via_send_input(&utf16);
            }
            // If user currently holds an image/screenshot/file in clipboard and wants clipboard preserved,
            // inject via Unicode SendInput instead of wiping non-text clipboard contents.
            if restore_clipboard && has_non_text_clipboard_data() && !text.contains('\n') {
                return inject_via_send_input(&utf16);
            }
            if inject_via_clipboard(text, restore_clipboard).is_ok() {
                Ok(())
            } else {
                inject_via_send_input(&utf16)
            }
        }
    }
}

/// Waits briefly if the user is physically holding Shift/Ctrl/Alt/Win so injected
/// Ctrl+V or Unicode keystrokes do not collide into Ctrl+Shift+V / Ctrl+Alt+V.
fn wait_for_modifiers_released(max_wait: Duration) {
    let modifiers = [
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
    ];
    let deadline = Instant::now() + max_wait;
    loop {
        let any_down = modifiers
            .iter()
            .any(|vk| unsafe { GetAsyncKeyState(vk.0 as i32) } < 0);
        if !any_down || Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    thread::sleep(Duration::from_millis(20));
}

fn inject_via_send_input(utf16: &[u16]) -> Result<(), String> {
    // Send in bounded chunks so long strings never choke target message queues.
    for chunk in utf16.chunks(64) {
        let mut inputs = Vec::with_capacity(chunk.len() * 2);
        for &unit in chunk {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: unit,
                        dwFlags: KEYEVENTF_UNICODE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: unit,
                        dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }

        let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
        if sent == 0 {
            return Err("SendInput 注入文字失败（目标窗口可能处于管理员权限）".to_string());
        }
        if utf16.len() > 64 {
            thread::sleep(Duration::from_millis(8));
        }
    }
    Ok(())
}

fn has_non_text_clipboard_data() -> bool {
    unsafe {
        let formats = CountClipboardFormats();
        formats > 0 && IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err()
    }
}

fn inject_via_clipboard(text: &str, restore_clipboard: bool) -> Result<(), String> {
    let owner = TempOwnerWindow::create()?;
    let previous = if restore_clipboard {
        snapshot_clipboard_text(owner.0)
    } else {
        ClipboardSnapshot::Empty
    };

    write_clipboard_text(owner.0, text, true)?;
    thread::sleep(Duration::from_millis(20));
    let paste_res = send_ctrl_v();

    if let ClipboardSnapshot::Text(old_text) = previous {
        // Wait for the foreground application to process WM_PASTE before restoring clipboard,
        // and restore even if send_ctrl_v() reported an error.
        thread::sleep(Duration::from_millis(180));
        let _ = write_clipboard_text(owner.0, &old_text, false);
    }

    paste_res
}

fn send_ctrl_v() -> Result<(), String> {
    let make = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let seq = [
        make(VK_CONTROL, false),
        make(VK_V, false),
        make(VK_V, true),
        make(VK_CONTROL, true),
    ];
    let sent = unsafe { SendInput(&seq, size_of::<INPUT>() as i32) };
    if sent != seq.len() as u32 {
        return Err("发送 Ctrl+V 失败".to_string());
    }
    Ok(())
}

fn open_clipboard_with_retry(owner: HWND) -> Result<ClipboardGuard, String> {
    for _ in 0..8 {
        if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
            return Ok(ClipboardGuard);
        }
        thread::sleep(Duration::from_millis(12));
    }
    Err("无法打开 Windows 剪贴板".to_string())
}

fn snapshot_clipboard_text(owner: HWND) -> ClipboardSnapshot {
    let Ok(_guard) = open_clipboard_with_retry(owner) else {
        return ClipboardSnapshot::Empty;
    };
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
            return if CountClipboardFormats() > 0 {
                ClipboardSnapshot::NonText
            } else {
                ClipboardSnapshot::Empty
            };
        }
        let Ok(handle) = GetClipboardData(CF_UNICODETEXT.0 as u32) else {
            return ClipboardSnapshot::Empty;
        };
        let hglobal = HGLOBAL(handle.0);
        let max_units = GlobalSize(hglobal) / size_of::<u16>();
        if max_units == 0 {
            return ClipboardSnapshot::Empty;
        }
        let ptr = GlobalLock(hglobal) as *const u16;
        if ptr.is_null() {
            return ClipboardSnapshot::Empty;
        }
        let bounded = std::slice::from_raw_parts(ptr, max_units);
        let len = bounded.iter().position(|&u| u == 0).unwrap_or(max_units);
        let s = String::from_utf16_lossy(&bounded[..len]);
        let _ = GlobalUnlock(hglobal);
        ClipboardSnapshot::Text(s)
    }
}

fn set_clipboard_dword_flag(format_name: &str, value: u32) {
    let wide: Vec<u16> = OsStr::new(format_name)
        .encode_wide()
        .chain(Some(0))
        .collect();
    unsafe {
        let fmt = RegisterClipboardFormatW(PCWSTR(wide.as_ptr()));
        if fmt == 0 {
            return;
        }
        let Ok(hglobal) = GlobalAlloc(GMEM_MOVEABLE, size_of::<u32>()) else {
            return;
        };
        let dst = GlobalLock(hglobal) as *mut u32;
        if dst.is_null() {
            let _ = GlobalFree(Some(hglobal));
            return;
        }
        *dst = value;
        let _ = GlobalUnlock(hglobal);
        if SetClipboardData(fmt, Some(HANDLE(hglobal.0))).is_err() {
            let _ = GlobalFree(Some(hglobal));
        }
    }
}

fn write_clipboard_text(owner: HWND, text: &str, mark_ephemeral: bool) -> Result<(), String> {
    let _guard = open_clipboard_with_retry(owner)?;
    unsafe {
        EmptyClipboard().map_err(|e| format!("清空剪贴板失败: {e}"))?;
        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let bytes = wide.len() * size_of::<u16>();
        let hglobal =
            GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(|e| format!("分配剪贴板内存失败: {e}"))?;
        let dst = GlobalLock(hglobal) as *mut u16;
        if dst.is_null() {
            let _ = GlobalFree(Some(hglobal));
            return Err("锁定剪贴板内存失败".to_string());
        }
        copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        let _ = GlobalUnlock(hglobal);

        if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hglobal.0))) {
            // MSDN: caller retains ownership of hglobal when SetClipboardData fails.
            let _ = GlobalFree(Some(hglobal));
            return Err(format!("写入剪贴板失败: {e}"));
        }
        if mark_ephemeral {
            // Keep temporary dictation snippets out of Win+V Clipboard History & Cloud Clipboard.
            set_clipboard_dword_flag("ExcludeClipboardContentFromMonitorProcessing", 0);
            set_clipboard_dword_flag("CanIncludeInClipboardHistory", 0);
            set_clipboard_dword_flag("CanUploadToCloudClipboard", 0);
        }
        Ok(())
    }
}
