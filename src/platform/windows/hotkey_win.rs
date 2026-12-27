use crate::config::{HotkeyConfig, HotkeyKind};
use crate::hotkey::{HotkeyAction, KeyEdge, LogicalKey, TapDetector};
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
    VK_CAPITAL, VK_ESCAPE, VK_F8, VK_F9, VK_LMENU, VK_RCONTROL, VK_RMENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// Unassigned virtual key code used by AutoHotkey (`#MenuMaskKey`) to cancel
/// Windows menu-bar activation when releasing a bare Alt tap.
const VK_MENU_MASK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

struct HookContext {
    detector: Mutex<TapDetector>,
    trigger_vk: Mutex<u32>,
    is_recording: Arc<AtomicBool>,
    on_action: Box<dyn Fn(HotkeyAction) + Send + Sync>,
}

static HOOK_CTX: OnceLock<HookContext> = OnceLock::new();

pub fn hotkey_to_vk(kind: HotkeyKind) -> u32 {
    match kind {
        HotkeyKind::RightAlt => VK_RMENU.0 as u32,
        HotkeyKind::LeftAlt => VK_LMENU.0 as u32,
        HotkeyKind::RightCtrl => VK_RCONTROL.0 as u32,
        HotkeyKind::CapsLock => VK_CAPITAL.0 as u32,
        HotkeyKind::F8 => VK_F8.0 as u32,
        HotkeyKind::F9 => VK_F9.0 as u32,
    }
}

pub struct GlobalHotkeyHook {
    hhook: HHOOK,
}

impl GlobalHotkeyHook {
    /// Installs `WH_KEYBOARD_LL` on the current thread (which MUST run a Win32 message loop).
    pub fn install(
        cfg: &HotkeyConfig,
        is_recording: Arc<AtomicBool>,
        on_action: impl Fn(HotkeyAction) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let detector = TapDetector::new(
            cfg.trigger.is_alt(),
            cfg.cancel_with_escape,
            Duration::from_millis(cfg.debounce_ms),
        );
        let _ = HOOK_CTX.set(HookContext {
            detector: Mutex::new(detector),
            trigger_vk: Mutex::new(hotkey_to_vk(cfg.trigger)),
            is_recording,
            on_action: Box::new(on_action),
        });
        Self::update_config(cfg);

        let hhook = unsafe {
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0)
                .map_err(|e| format!("安装 Windows 全局键盘钩子失败: {e}"))?
        };
        Ok(Self { hhook })
    }

    pub fn update_config(cfg: &HotkeyConfig) {
        if let Some(ctx) = HOOK_CTX.get() {
            if let Ok(mut vk) = ctx.trigger_vk.lock() {
                *vk = hotkey_to_vk(cfg.trigger);
            }
            if let Ok(mut det) = ctx.detector.lock() {
                det.update_settings(
                    cfg.trigger.is_alt(),
                    cfg.cancel_with_escape,
                    Duration::from_millis(cfg.debounce_ms),
                );
            }
        }
    }
}

impl Drop for GlobalHotkeyHook {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWindowsHookEx(self.hhook);
        }
    }
}

fn send_menu_mask_key() {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_MENU_MASK,
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_MENU_MASK,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    unsafe {
        let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(None, code, wparam, lparam);
    }

    let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
    // Never react to our own synthesized SendInput events (menu mask, Unicode chars, Ctrl+V).
    if (kb.flags.0 & LLKHF_INJECTED.0) != 0 {
        return CallNextHookEx(None, code, wparam, lparam);
    }

    let edge = match wparam.0 as u32 {
        WM_KEYDOWN | WM_SYSKEYDOWN => KeyEdge::Down,
        WM_KEYUP | WM_SYSKEYUP => KeyEdge::Up,
        _ => return CallNextHookEx(None, code, wparam, lparam),
    };

    let Some(ctx) = HOOK_CTX.get() else {
        return CallNextHookEx(None, code, wparam, lparam);
    };

    let target_vk = ctx
        .trigger_vk
        .lock()
        .map(|g| *g)
        .unwrap_or(VK_RMENU.0 as u32);
    let logical = if kb.vkCode == target_vk {
        LogicalKey::Target
    } else if kb.vkCode == VK_ESCAPE.0 as u32 {
        LogicalKey::Escape
    } else {
        LogicalKey::Other
    };

    let recording = ctx.is_recording.load(Ordering::Relaxed);
    let outcome = match ctx.detector.lock() {
        Ok(mut det) => det.on_key(logical, edge, recording, Instant::now()),
        Err(_) => return CallNextHookEx(None, code, wparam, lparam),
    };

    if outcome.need_menu_mask {
        // Inject unassigned VK=0xE8 while Alt is still logically down so Windows
        // treats the sequence as a non-menu chord and will NOT focus the app menu bar.
        send_menu_mask_key();
    }

    if let Some(action) = outcome.action {
        (ctx.on_action)(action);
        if action == HotkeyAction::CancelRecording {
            // Consume Esc so canceling recording doesn't close a dialog in the active app.
            return LRESULT(1);
        }
    }

    CallNextHookEx(None, code, wparam, lparam)
}
