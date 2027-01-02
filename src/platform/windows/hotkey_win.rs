use crate::config::{HotkeyConfig, HotkeyKind};
use crate::hotkey::{HotkeyAction, KeyEdge, LogicalKey, TapDetector};
use crate::remote::{
    classify_raw_keyboard_device, raw_keyboard_to_vk, KeyboardDeviceKind, RI_KEY_BREAK_FLAG,
};
use std::collections::HashMap;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_CAPITAL, VK_ESCAPE, VK_F8, VK_F9, VK_LCONTROL, VK_LMENU, VK_RCONTROL, VK_RMENU,
};
use windows::Win32::UI::Input::{
    GetRawInputData, GetRawInputDeviceInfoW, GetRawInputDeviceList, RegisterRawInputDevices,
    HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTDEVICELIST, RAWINPUTHEADER, RIDEV_INPUTSINK,
    RIDEV_REMOVE, RIDI_DEVICENAME, RID_INPUT, RIM_TYPEKEYBOARD,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetSystemMetrics, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK,
    KBDLLHOOKSTRUCT, LLKHF_INJECTED, SM_REMOTESESSION, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// Unassigned virtual key code used by AutoHotkey (`#MenuMaskKey`) to cancel
/// Windows menu-bar activation when releasing a bare Alt tap.
const VK_MENU_MASK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

/// Windows generates a synthetic `VK_LCONTROL` with scan code `0x021D` alongside
/// `VK_RMENU` on international AltGr keyboard layouts.
const ALTGR_SYNTHETIC_LCTRL_SCANCODE: u32 = 0x021D;

/// HID Generic Desktop Keyboard usage page / usage ID.
const HID_USAGE_PAGE_GENERIC: u16 = 0x01;
const HID_USAGE_GENERIC_KEYBOARD: u16 = 0x06;

struct HookContext {
    detector: Mutex<TapDetector>,
    /// Lightweight shadow detector used solely in `WH_KEYBOARD_LL` when `WM_INPUT` drives
    /// trigger detection, to emit `send_menu_mask_key()` before `Alt Up` reaches focused apps
    /// and to consume `Esc` cancel while recording.
    menu_mask_detector: Mutex<TapDetector>,
    trigger_vk: AtomicU32,
    trigger_is_modifier: AtomicBool,
    ignore_remote_input: AtomicBool,
    paused: AtomicBool,
    raw_input_active: AtomicBool,
    active_target_down_virtual: AtomicBool,
    started_at: Instant,
    last_virtual_key_ms: AtomicU64,
    last_physical_key_ms: AtomicU64,
    device_cache: Mutex<HashMap<isize, KeyboardDeviceKind>>,
    is_recording: Arc<AtomicBool>,
    on_action: Box<dyn Fn(HotkeyAction) + Send + Sync>,
}

impl HookContext {
    /// Returns `true` when `WM_INPUT` (RawInput) is the authoritative trigger detector.
    /// Modifier triggers (`Right Alt`, `Left Alt`, `Right Ctrl`) are never consumed by
    /// `WH_KEYBOARD_LL`, so every press/release is guaranteed to reach `WM_INPUT` with its
    /// exact originating hardware/virtual `hDevice`.
    fn raw_input_handles_trigger(&self) -> bool {
        self.raw_input_active.load(Ordering::Relaxed)
            && self.ignore_remote_input.load(Ordering::Relaxed)
            && self.trigger_is_modifier.load(Ordering::Relaxed)
    }

    fn elapsed_ms(&self) -> u64 {
        self.started_at
            .elapsed()
            .as_millis()
            .min(u64::MAX as u128)
            .max(1) as u64
    }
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

pub fn is_rdp_remote_session() -> bool {
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

fn query_raw_device_name(hdevice: HANDLE) -> Option<String> {
    if hdevice.0.is_null() {
        return None;
    }
    let mut len: u32 = 0;
    let first = unsafe { GetRawInputDeviceInfoW(Some(hdevice), RIDI_DEVICENAME, None, &mut len) };
    if first == u32::MAX || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    let second = unsafe {
        GetRawInputDeviceInfoW(
            Some(hdevice),
            RIDI_DEVICENAME,
            Some(buf.as_mut_ptr().cast()),
            &mut len,
        )
    };
    if second == u32::MAX {
        return None;
    }
    let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

/// Enumerates all Win32 RawInput keyboards alongside RDP session status for `rime-voice doctor`.
pub fn keyboard_diagnostics() -> (bool, Vec<(String, KeyboardDeviceKind)>) {
    let is_rdp = is_rdp_remote_session();
    let mut count: u32 = 0;
    let entry_size = size_of::<RAWINPUTDEVICELIST>() as u32;
    let r = unsafe { GetRawInputDeviceList(None, &mut count, entry_size) };
    if r == u32::MAX || count == 0 {
        return (is_rdp, Vec::new());
    }
    let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
    let got = unsafe { GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut count, entry_size) };
    if got == u32::MAX {
        return (is_rdp, Vec::new());
    }
    list.truncate(got as usize);

    let mut out = Vec::new();
    for dev in list {
        if dev.dwType == RIM_TYPEKEYBOARD {
            let name = query_raw_device_name(dev.hDevice).unwrap_or_default();
            let kind = classify_raw_keyboard_device(&name);
            out.push((name, kind));
        }
    }
    (is_rdp, out)
}

fn classify_hdevice_cached(ctx: &HookContext, hdevice: HANDLE) -> KeyboardDeviceKind {
    if hdevice.0.is_null() {
        return KeyboardDeviceKind::VirtualOrRemote;
    }
    let key = hdevice.0 as isize;
    if let Ok(cache) = ctx.device_cache.lock() {
        if let Some(&kind) = cache.get(&key) {
            return kind;
        }
    }
    let kind = query_raw_device_name(hdevice)
        .map(|name| classify_raw_keyboard_device(&name))
        .unwrap_or(KeyboardDeviceKind::VirtualOrRemote);
    if let Ok(mut cache) = ctx.device_cache.lock() {
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.insert(key, kind);
    }
    kind
}

pub struct GlobalHotkeyHook {
    hhook: HHOOK,
    raw_input_registered: bool,
}

impl GlobalHotkeyHook {
    /// Installs `WH_KEYBOARD_LL` and registers background RawInput (`RIDEV_INPUTSINK`) on
    /// `daemon_hwnd` (whose thread MUST immediately enter a Win32 message loop).
    pub fn install(
        daemon_hwnd: HWND,
        cfg: &HotkeyConfig,
        is_recording: Arc<AtomicBool>,
        on_action: impl Fn(HotkeyAction) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let rid = RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: HID_USAGE_GENERIC_KEYBOARD,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: daemon_hwnd,
        };
        let raw_input_registered =
            unsafe { RegisterRawInputDevices(&[rid], size_of::<RAWINPUTDEVICE>() as u32) }.is_ok();

        let make_detector = || {
            TapDetector::new(
                cfg.trigger.is_alt(),
                cfg.trigger.is_modifier(),
                cfg.cancel_with_escape,
                Duration::from_millis(cfg.debounce_ms),
            )
        };
        let _ = HOOK_CTX.set(HookContext {
            detector: Mutex::new(make_detector()),
            menu_mask_detector: Mutex::new(make_detector()),
            trigger_vk: AtomicU32::new(hotkey_to_vk(cfg.trigger)),
            trigger_is_modifier: AtomicBool::new(cfg.trigger.is_modifier()),
            ignore_remote_input: AtomicBool::new(cfg.ignore_remote_input),
            paused: AtomicBool::new(false),
            raw_input_active: AtomicBool::new(raw_input_registered),
            active_target_down_virtual: AtomicBool::new(false),
            started_at: Instant::now(),
            last_virtual_key_ms: AtomicU64::new(0),
            last_physical_key_ms: AtomicU64::new(0),
            device_cache: Mutex::new(HashMap::new()),
            is_recording,
            on_action: Box::new(on_action),
        });
        if let Some(ctx) = HOOK_CTX.get() {
            ctx.raw_input_active
                .store(raw_input_registered, Ordering::Relaxed);
        }
        Self::update_config(cfg);

        let hmod = unsafe { GetModuleHandleW(None).ok().map(Into::into) };
        let hhook =
            match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), hmod, 0) } {
                Ok(h) => h,
                Err(e) => {
                    if raw_input_registered {
                        unregister_raw_input();
                    }
                    return Err(format!("安装 Windows 全局键盘钩子失败: {e}"));
                }
            };
        Ok(Self {
            hhook,
            raw_input_registered,
        })
    }

    pub fn update_config(cfg: &HotkeyConfig) {
        if let Some(ctx) = HOOK_CTX.get() {
            ctx.trigger_vk
                .store(hotkey_to_vk(cfg.trigger), Ordering::Relaxed);
            ctx.trigger_is_modifier
                .store(cfg.trigger.is_modifier(), Ordering::Relaxed);
            ctx.ignore_remote_input
                .store(cfg.ignore_remote_input, Ordering::Relaxed);
            ctx.active_target_down_virtual
                .store(false, Ordering::Relaxed);
            if let Ok(mut det) = ctx.detector.lock() {
                det.update_settings(
                    cfg.trigger.is_alt(),
                    cfg.trigger.is_modifier(),
                    cfg.cancel_with_escape,
                    Duration::from_millis(cfg.debounce_ms),
                );
            }
            if let Ok(mut det) = ctx.menu_mask_detector.lock() {
                det.update_settings(
                    cfg.trigger.is_alt(),
                    cfg.trigger.is_modifier(),
                    cfg.cancel_with_escape,
                    Duration::from_millis(cfg.debounce_ms),
                );
            }
        }
    }

    pub fn set_paused(paused: bool) {
        if let Some(ctx) = HOOK_CTX.get() {
            ctx.paused.store(paused, Ordering::Relaxed);
            ctx.active_target_down_virtual
                .store(false, Ordering::Relaxed);
            if let Ok(mut det) = ctx.detector.lock() {
                det.reset_if_target_released();
            }
            if let Ok(mut det) = ctx.menu_mask_detector.lock() {
                det.reset_if_target_released();
            }
        }
    }
}

fn unregister_raw_input() {
    let rid = RAWINPUTDEVICE {
        usUsagePage: HID_USAGE_PAGE_GENERIC,
        usUsage: HID_USAGE_GENERIC_KEYBOARD,
        dwFlags: RIDEV_REMOVE,
        hwndTarget: HWND::default(),
    };
    unsafe {
        let _ = RegisterRawInputDevices(&[rid], size_of::<RAWINPUTDEVICE>() as u32);
    }
}

impl Drop for GlobalHotkeyHook {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWindowsHookEx(self.hhook);
        }
        if self.raw_input_registered {
            unregister_raw_input();
        }
    }
}

/// Processes a Win32 `WM_INPUT` keyboard event on the UI thread.
///
/// Always tracks whether the originating device is physical vs. virtual/remote (`VHF`, `RDP_KBD`,
/// `SendInput` null handle), and drives authoritative bare-tap trigger detection for modifier
/// hotkeys when `ignore_remote_input` is enabled.
pub fn handle_raw_input(lparam: LPARAM) {
    let Some(ctx) = HOOK_CTX.get() else {
        return;
    };

    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    let res = unsafe {
        GetRawInputData(
            HRAWINPUT(lparam.0 as *mut _),
            RID_INPUT,
            Some(&mut raw as *mut RAWINPUT as *mut _),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if res == u32::MAX || raw.header.dwType != RIM_TYPEKEYBOARD.0 {
        return;
    }

    let kb = unsafe { raw.data.keyboard };
    let Some(vk) = raw_keyboard_to_vk(kb.VKey, kb.MakeCode, kb.Flags) else {
        return;
    };
    let edge = if (kb.Flags & RI_KEY_BREAK_FLAG) != 0 {
        KeyEdge::Up
    } else {
        KeyEdge::Down
    };

    let device_kind = classify_hdevice_cached(ctx, raw.header.hDevice);
    let is_virtual = device_kind == KeyboardDeviceKind::VirtualOrRemote;
    // Ignore null-handle RawInput (generated by `SendInput`, including rime-voice's own text
    // injection, menu mask, and IME/AHK) when updating physical/virtual timestamps; `WH_KEYBOARD_LL`
    // already filters injected keystrokes via `LLKHF_INJECTED`, whereas kernel virtual HID keyboards
    // (UU Remote VHF / RDP_KBD / Parsec) always have a non-null `hDevice`.
    if !raw.header.hDevice.0.is_null() {
        let now_ms = ctx.elapsed_ms();
        if is_virtual {
            ctx.last_virtual_key_ms.store(now_ms, Ordering::Relaxed);
        } else {
            ctx.last_physical_key_ms.store(now_ms, Ordering::Relaxed);
        }

        let target_vk = ctx.trigger_vk.load(Ordering::Relaxed);
        if vk == target_vk {
            match edge {
                KeyEdge::Down => ctx
                    .active_target_down_virtual
                    .store(is_virtual, Ordering::Relaxed),
                KeyEdge::Up => ctx
                    .active_target_down_virtual
                    .store(false, Ordering::Relaxed),
            }
        }
    }

    let target_vk = ctx.trigger_vk.load(Ordering::Relaxed);
    if ctx.paused.load(Ordering::Relaxed) || !ctx.raw_input_handles_trigger() {
        return;
    }
    if is_virtual || is_rdp_remote_session() {
        return;
    }

    let logical = if vk == target_vk {
        LogicalKey::Target
    } else if vk == VK_ESCAPE.0 as u32 {
        LogicalKey::Escape
    } else {
        LogicalKey::Other
    };

    let action = match ctx.detector.lock() {
        Ok(mut det) => {
            if logical != LogicalKey::Target
                && det.is_armed_or_chord()
                && unsafe { GetAsyncKeyState(target_vk as i32) } >= 0
            {
                det.reset_if_target_released();
            }
            // Pass `is_recording = false`: `WH_KEYBOARD_LL` is the sole emitter & consumer
            // of `Esc` cancel while recording.
            det.on_key(logical, edge, false, Instant::now()).action
        }
        Err(_) => None,
    };

    if let Some(HotkeyAction::ToggleRecording) = action {
        (ctx.on_action)(HotkeyAction::ToggleRecording);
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
    // Never react to our own synthesized SendInput events (menu mask, Unicode chars, Ctrl+V)
    // or user-mode remote desktop SendInput injection (e.g. RustDesk / seanRD).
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

    let recording = ctx.is_recording.load(Ordering::Relaxed);
    if ctx.paused.load(Ordering::Relaxed) {
        // When hotkey triggers are paused, still allow `Esc` to cancel an active recording
        // started via the clickable floating ball.
        if kb.vkCode != VK_ESCAPE.0 as u32 || (!recording && edge == KeyEdge::Down) {
            return CallNextHookEx(None, code, wparam, lparam);
        }
    }

    let target_vk = ctx.trigger_vk.load(Ordering::Relaxed);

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

    let ignore_remote = ctx.ignore_remote_input.load(Ordering::Relaxed);

    // Mode 1: RawInput (`WM_INPUT`) is driving modifier trigger detection with exact per-keystroke
    // hardware `hDevice` filtering. Here `WH_KEYBOARD_LL` ONLY handles `Esc` cancel while
    // recording and Alt menu-bar suppression before `Alt Up` reaches the focused window.
    if ctx.raw_input_handles_trigger() {
        let outcome = match ctx.menu_mask_detector.lock() {
            Ok(mut det) => {
                if logical != LogicalKey::Target
                    && det.is_armed_or_chord()
                    && GetAsyncKeyState(target_vk as i32) >= 0
                {
                    det.reset_if_target_released();
                }
                det.on_key(logical, edge, recording, Instant::now())
            }
            Err(_) => return CallNextHookEx(None, code, wparam, lparam),
        };

        if outcome.need_menu_mask
            && !ctx.active_target_down_virtual.load(Ordering::Relaxed)
            && !is_rdp_remote_session()
        {
            send_menu_mask_key();
        }
        if let Some(HotkeyAction::CancelRecording) = outcome.action {
            (ctx.on_action)(HotkeyAction::CancelRecording);
        }
        if outcome.consume_key {
            return LRESULT(1);
        }
        return CallNextHookEx(None, code, wparam, lparam);
    }

    // Mode 2: Non-modifier triggers (CapsLock / F8 / F9) or fallback when `ignore_remote_input`
    // is disabled / RawInput failed to register.
    if ignore_remote {
        if is_rdp_remote_session() {
            return CallNextHookEx(None, code, wparam, lparam);
        }
        if !ctx.trigger_is_modifier.load(Ordering::Relaxed) {
            let last_v = ctx.last_virtual_key_ms.load(Ordering::Relaxed);
            let last_p = ctx.last_physical_key_ms.load(Ordering::Relaxed);
            if last_v > 0 && last_v > last_p && !recording {
                return CallNextHookEx(None, code, wparam, lparam);
            }
        }
    }

    let is_modifier_trigger = ctx.trigger_is_modifier.load(Ordering::Relaxed);
    let outcome = match ctx.detector.lock() {
        Ok(mut det) => {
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
