use crate::config::InjectMode;
use std::mem::size_of;
use std::ptr::copy_nonoverlapping;
use std::thread;
use std::time::Duration;
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    VIRTUAL_KEY, VK_CONTROL, VK_V,
};

pub fn inject_text(text: &str, mode: InjectMode, restore_clipboard: bool) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    // Give the foreground window a tiny moment after modifier release before injecting.
    thread::sleep(Duration::from_millis(25));

    let utf16: Vec<u16> = text.encode_utf16().collect();
    let use_clipboard = match mode {
        InjectMode::Clipboard => true,
        InjectMode::SendInput => false,
        InjectMode::Auto => utf16.len() > 12 || text.contains('\n') || text.contains('\r'),
    };

    if use_clipboard {
        if inject_via_clipboard(text, restore_clipboard).is_ok() {
            return Ok(());
        }
        // Fallback to direct Unicode keystrokes if clipboard is locked by another app.
        inject_via_send_input(&utf16)
    } else {
        inject_via_send_input(&utf16)
    }
}

fn inject_via_send_input(utf16: &[u16]) -> Result<(), String> {
    let mut inputs = Vec::with_capacity(utf16.len() * 2);
    for &unit in utf16 {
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
    Ok(())
}

fn inject_via_clipboard(text: &str, restore_clipboard: bool) -> Result<(), String> {
    let previous = if restore_clipboard {
        read_clipboard_text()
    } else {
        None
    };

    write_clipboard_text(text)?;
    thread::sleep(Duration::from_millis(20));
    send_ctrl_v()?;

    if let Some(old_text) = previous {
        // Wait for the target application to process WM_PASTE before restoring clipboard.
        thread::sleep(Duration::from_millis(140));
        let _ = write_clipboard_text(&old_text);
    }
    Ok(())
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

fn open_clipboard_with_retry() -> Result<(), String> {
    for _ in 0..8 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(12));
    }
    Err("无法打开 Windows 剪贴板".to_string())
}

fn read_clipboard_text() -> Option<String> {
    if open_clipboard_with_retry().is_err() {
        return None;
    }
    let result = unsafe {
        let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
        let hglobal = HGLOBAL(handle.0);
        let ptr = GlobalLock(hglobal) as *const u16;
        if ptr.is_null() {
            None
        } else {
            let mut len = 0usize;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let s = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(hglobal);
            Some(s)
        }
    };
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

fn write_clipboard_text(text: &str) -> Result<(), String> {
    open_clipboard_with_retry()?;
    let res = unsafe {
        let _ = EmptyClipboard();
        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let bytes = wide.len() * size_of::<u16>();
        let hglobal =
            GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(|e| format!("分配剪贴板内存失败: {e}"))?;
        let dst = GlobalLock(hglobal) as *mut u16;
        if dst.is_null() {
            return Err("锁定剪贴板内存失败".to_string());
        }
        copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        let _ = GlobalUnlock(hglobal);

        SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hglobal.0)))
            .map_err(|e| format!("写入剪贴板失败: {e}"))?;
        Ok(())
    };
    unsafe {
        let _ = CloseClipboard();
    }
    res
}
