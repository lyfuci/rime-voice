use crate::config::{HotkeyConfig, HotkeyKind};
use crate::hotkey::{HotkeyAction, KeyEdge, LogicalKey, TapDetector};
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_CAPITAL, VK_ESCAPE, VK_F8, VK_F9, VK_LCONTROL, VK_LMENU, VK_RCONTROL, VK_RMENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// Unassigned virtual key code used by AutoHotkey (`#MenuMaskKey`) to cancel
/// Windows menu-bar activation when releasing a bare Alt tap.
const VK_MENU_MASK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

/// Windows generates a synthetic `VK_LCONTROL` with scan code `0x021D` alongside
/// `VK_RMENU` on international AltGr keyboard layouts.
const ALTGR_SYNTHETIC_LCTRL_SCANCODE: u32 = 0x021D;

struct HookContext {
    detector: Mutex<TapDetector>,
    trigger_vk: Mutex<u32>,
    trigger_is_modifier: AtomicBool,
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
            cfg.trigger.is_modifier(),
            cfg.cancel_with_escape,
            Duration::from_millis(cfg.debounce_ms),
        );
        let _ = HOOK_CTX.set(HookContext {
            detector: Mutex::new(detector),
            trigger_vk: Mutex::new(hotkey_to_vk(cfg.trigger)),
            trigger_is_modifier: AtomicBool::new(cfg.trigger.is_modifier()),
            is_recording,
            on_action: Box::new(on_action),
        });
        Self::update_config(cfg);

        let hmod = unsafe { GetModuleHandleW(None).ok().map(Into::into) };
        let hhook = unsafe {
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), hmod, 0)
                .map_err(|e| format!("安装 Windows 全局键盘钩子失败: {e}"))?
        };
        Ok(Self { hhook })
    }

    pub fn update_config(cfg: &HotkeyConfig) {
        if let Some(ctx) = HOOK_CTX.get() {
            if let Ok(mut vk) = ctx.trigger_vk.lock() {
                *vk = hotkey_to_vk(cfg.trigger);
            }
            ctx.trigger_is_modifier
                .store(cfg.trigger.is_modifier(), Ordering::Relaxed);
            if let Ok(mut det) = ctx.detector.lock() {
                det.update_settings(
                    cfg.trigger.is_alt(),
                    cfg.trigger.is_modifier(),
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

    // Ignore Windows's synthetic AltGr Left-Ctrl event so holding Right Alt on international
    // layouts does not falsely downgrade a bare Right Alt tap into a chord.
    if target_vk == VK_RMENU.0 as u32
        && kb.vkCode == VK_LCONTROL.0 as u32
        && kb.scanCode == ALTGR_SYNTHETIC_LCTRL_SCANCODE
    {
        return CallNextHookEx(None, code, wparam, lparam);
    }

    let logical = if kb.vkCode == target_vk {
        LogicalKey::Target
    } else if kb.vkCode == VK_ESCAPE.0 as u32 {
        LogicalKey::Escape
    } else {
        LogicalKey::Other
    };

    let recording = ctx.is_recording.load(Ordering::Relaxed);
    let is_modifier_trigger = ctx.trigger_is_modifier.load(Ordering::Relaxed);
    let outcome = match ctx.detector.lock() {
        Ok(mut det) => {
            // Self-heal if OS dropped a modifier Target KeyUp (e.g. UAC / elevated window took focus).
            // Only applies to modifier triggers whose Down event is NOT swallowed (swallowed non-modifier
            // keys never set GetAsyncKeyState bit 15).
            if is_modifier_trigger
                && logical != LogicalKey::Target
                && det.is_armed_or_chord()
                && GetAsyncKeyState(target_vk as i32) >= 0
            {
                det.reset_if_target_released();
            }
            det.on_key(logical, edge, recording, Instant::now())
        }
        Err(_) => return CallNextHookEx(None, code, wparam, lparam),
    };

    if outcome.need_menu_mask {
        // Inject unassigned VK=0xE8 while Alt is still logically down so Windows
        // treats the sequence as a non-menu chord and will NOT focus the app menu bar.
        send_menu_mask_key();
    }

    if let Some(action) = outcome.action {
        (ctx.on_action)(action);
    }

    if outcome.consume_key {
        return LRESULT(1);
    }

    CallNextHookEx(None, code, wparam, lparam)
}
