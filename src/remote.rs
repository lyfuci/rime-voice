//! Pure, platform-agnostic classification helpers for isolating remote-desktop /
//! virtual keyboard inputs from local physical keyboards and adapting text injection
//! when the focused window is a remote-desktop client.

use crate::config::InjectMode;

/// RawInput `RAWKEYBOARD.Flags` bit constants (matching Win32 `WinUser.h`).
pub const RI_KEY_BREAK_FLAG: u16 = 0x0001;
pub const RI_KEY_E0_FLAG: u16 = 0x0002;
pub const RI_KEY_E1_FLAG: u16 = 0x0004;

/// Virtual-key codes used in `RAWKEYBOARD` normalization.
pub const VK_CONTROL_CODE: u16 = 0x11;
pub const VK_MENU_CODE: u16 = 0x12;
pub const VK_LCONTROL_CODE: u32 = 0xA2;
pub const VK_RCONTROL_CODE: u32 = 0xA3;
pub const VK_LMENU_CODE: u32 = 0xA4;
pub const VK_RMENU_CODE: u32 = 0xA5;

/// Classification of a Win32 RawInput keyboard device (`RIDI_DEVICENAME`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardDeviceKind {
    Physical,
    VirtualOrRemote,
}

/// Classifies a Win32 RawInput keyboard device path (`GetRawInputDeviceInfoW(RIDI_DEVICENAME)`).
///
/// Real physical keyboards enumerate on hardware buses (`HID#VID_...&PID_...`, `ACPI#PNP0303`,
/// `HID#BTHLEDEVICE...`, etc.). Remote-control and virtual drivers enumerate either under `ROOT#`
/// (e.g., Windows RDP `Root#RDP_KBD`), Microsoft's Virtual HID Framework (`HID_DEVICE_SYSTEM_VHF`,
/// used by NetEase UU Remote / GameViewer and virtual HID drivers), synthetic dummy VID/PID
/// `VID_0000&PID_0000`, or vendor-named virtual keyboard drivers.
pub fn classify_raw_keyboard_device(device_name: &str) -> KeyboardDeviceKind {
    let trimmed = device_name.trim();
    if trimmed.is_empty() {
        return KeyboardDeviceKind::VirtualOrRemote;
    }

    let upper = trimmed.to_ascii_uppercase();

    // Strip standard Win32 device namespace prefixes (`\\?\` or `\??\`).
    let normalized = upper
        .strip_prefix("\\\\?\\")
        .or_else(|| upper.strip_prefix("\\??\\"))
        .unwrap_or(&upper);

    // Root-enumerated devices have no physical hardware bus (RDP_KBD, virtual HID, ViGEm, etc.).
    if normalized.starts_with("ROOT#") || normalized.starts_with("ROOT\\") {
        return KeyboardDeviceKind::VirtualOrRemote;
    }

    // Known virtual / remote-desktop HID keyboard identifiers.
    const VIRTUAL_MARKERS: &[&str] = &[
        "HID_DEVICE_SYSTEM_VHF", // Microsoft Virtual HID Framework (NetEase UU Remote / GameViewer, etc.)
        "RDP_KBD",               // Windows Remote Desktop Protocol virtual keyboard
        "TERMINAL_SERVER",       // Terminal Services virtual input
        "VID_0000&PID_0000",     // Synthetic virtual HID with zero VID/PID
        "VIGEM",
        "PARSEC",
        "SUNSHINE",
        "APOLLO",
        "VMULTI",
        "RUSTDESK",
        "SEANRD",
        "TODESK",
        "ORAY",
        "SUNLOGIN",
        "GAMEVIEWER",
        "ANYDESK",
        "TEAMVIEWER",
        "VIRTUAL_HID",
        "VIRTUALHID",
    ];

    if VIRTUAL_MARKERS.iter().any(|m| normalized.contains(m)) {
        KeyboardDeviceKind::VirtualOrRemote
    } else {
        KeyboardDeviceKind::Physical
    }
}

/// Normalizes a Win32 `RAWKEYBOARD` `(VKey, MakeCode, Flags)` tuple into a left/right-specific
/// virtual key code matching `hotkey_win::hotkey_to_vk`.
///
/// Returns `None` for keyboard overrun sentinel (`0xFF`), zero VKey, or synthetic AltGr/Pause
/// `RI_KEY_E1` control events.
pub fn raw_keyboard_to_vk(vkey: u16, make_code: u16, flags: u16) -> Option<u32> {
    if vkey == 0 || vkey == 0xFF {
        return None;
    }
    let is_e0 = (flags & RI_KEY_E0_FLAG) != 0;
    let is_e1 = (flags & RI_KEY_E1_FLAG) != 0;
    match vkey {
        VK_MENU_CODE => Some(if is_e0 { VK_RMENU_CODE } else { VK_LMENU_CODE }),
        VK_CONTROL_CODE => {
            // Ignore synthetic AltGr Left-Ctrl (`make_code == 0x021D`) and Pause `RI_KEY_E1` prefix.
            if is_e1 || make_code == 0x021D {
                None
            } else if is_e0 {
                Some(VK_RCONTROL_CODE)
            } else {
                Some(VK_LCONTROL_CODE)
            }
        }
        other => Some(other as u32),
    }
}

/// Returns `true` when the given executable path or basename belongs to a known remote-desktop
/// client window (where `SendInput(KEYEVENTF_UNICODE)` often drops CJK text and clipboard sync
/// requires monitor visibility plus extra propagation delay).
pub fn is_remote_client_exe(exe_path_or_name: &str) -> bool {
    let trimmed = exe_path_or_name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let basename = trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let stem = basename.strip_suffix(".exe").unwrap_or(&basename);

    const REMOTE_CLIENT_STEMS: &[&str] = &[
        "mstsc",
        "msrdc",
        "windowsapp",
        "rustdesk",
        "seanrd",
        "gameviewer",
        "todesk",
        "sunloginclient",
        "orayremote",
        "parsec",
        "parsecd",
        "moonlight",
        "anydesk",
        "teamviewer",
        "vncviewer",
        "tvnviewer",
        "realvnc",
        "tightvnc",
        "remotedesktopmanager",
        "mremoteng",
    ];

    REMOTE_CLIENT_STEMS.contains(&stem)
}

/// Concrete injection plan selected for a single dictation commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectionStrategy {
    DirectSendInput,
    ClipboardPaste {
        /// Whether to set `ExcludeClipboardContentFromMonitorProcessing` (must be `false`
        /// when targeting remote-desktop windows so `rdpclip` / remote clipboard sync picks it up).
        exclude_from_monitors: bool,
        /// Delay after `CloseClipboard()` before pressing `Ctrl+V` (gives remote sync time to propagate).
        pre_paste_delay_ms: u64,
        /// Delay after `Ctrl+V` before restoring the user's previous clipboard text.
        restore_delay_ms: u64,
        /// Whether to fall back to `SendInput` if clipboard open/write fails.
        allow_send_input_fallback: bool,
    },
}

pub fn plan_injection(
    mode: InjectMode,
    text: &str,
    restore_clipboard: bool,
    has_non_text_clipboard: bool,
    target_is_remote_client: bool,
) -> InjectionStrategy {
    let remote_clipboard = InjectionStrategy::ClipboardPaste {
        exclude_from_monitors: false,
        pre_paste_delay_ms: 80,
        restore_delay_ms: 450,
        allow_send_input_fallback: false,
    };
    let local_clipboard = |allow_fallback: bool| InjectionStrategy::ClipboardPaste {
        exclude_from_monitors: true,
        pre_paste_delay_ms: 20,
        restore_delay_ms: 180,
        allow_send_input_fallback: allow_fallback,
    };

    match mode {
        InjectMode::SendInput => InjectionStrategy::DirectSendInput,
        InjectMode::Clipboard => {
            if target_is_remote_client {
                remote_clipboard
            } else {
                local_clipboard(false)
            }
        }
        InjectMode::Auto => {
            if target_is_remote_client {
                // Remote-desktop clients frequently drop `KEYEVENTF_UNICODE` CJK keystrokes;
                // always prefer remote-sync-friendly clipboard paste.
                return InjectionStrategy::ClipboardPaste {
                    exclude_from_monitors: false,
                    pre_paste_delay_ms: 80,
                    restore_delay_ms: 450,
                    allow_send_input_fallback: true,
                };
            }
            let utf16_len = text.encode_utf16().count();
            let has_newline = text.contains('\n') || text.contains('\r');
            if utf16_len <= 12 && !has_newline {
                return InjectionStrategy::DirectSendInput;
            }
            if restore_clipboard && has_non_text_clipboard && !has_newline {
                return InjectionStrategy::DirectSendInput;
            }
            local_clipboard(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_physical_and_virtual_keyboards_accurately() {
        // Real USB, laptop ACPI, and Bluetooth keyboards -> Physical
        assert_eq!(
            classify_raw_keyboard_device(
                r"\\?\HID#VID_046D&PID_C52B&MI_00#a&3b5ae058&0&0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"
            ),
            KeyboardDeviceKind::Physical
        );
        assert_eq!(
            classify_raw_keyboard_device(
                r"\\?\HID#VID_258A&PID_010C&MI_00#a&37a7c83b&0&0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"
            ),
            KeyboardDeviceKind::Physical
        );
        assert_eq!(
            classify_raw_keyboard_device(
                r"\\?\ACPI#PNP0303#4&1a2b3c4d&0#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"
            ),
            KeyboardDeviceKind::Physical
        );
        assert_eq!(
            classify_raw_keyboard_device(
                r"\\?\HID#{00001124-0000-1000-8000-00805f9b34fb}_VID&000205ac_PID&0267#9&1234#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"
            ),
            KeyboardDeviceKind::Physical
        );

        // NetEase UU Remote / GameViewer Microsoft VHF virtual keyboard -> VirtualOrRemote
        assert_eq!(
            classify_raw_keyboard_device(
                r"\\?\HID#HID_DEVICE_SYSTEM_VHF&Col01#2&32bdcbc4&0&0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"
            ),
            KeyboardDeviceKind::VirtualOrRemote
        );
        // Windows RDP virtual keyboard -> VirtualOrRemote
        assert_eq!(
            classify_raw_keyboard_device(
                r"\??\Root#RDP_KBD#0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"
            ),
            KeyboardDeviceKind::VirtualOrRemote
        );
        // Root-enumerated virtual driver & empty name -> VirtualOrRemote
        assert_eq!(
            classify_raw_keyboard_device(r"\\?\ROOT#PARSEC_HID#0000#{884b96c3}"),
            KeyboardDeviceKind::VirtualOrRemote
        );
        assert_eq!(
            classify_raw_keyboard_device(""),
            KeyboardDeviceKind::VirtualOrRemote
        );
    }

    #[test]
    fn raw_keyboard_maps_left_right_modifiers_and_filters_sentinels() {
        assert_eq!(
            raw_keyboard_to_vk(VK_MENU_CODE, 0x38, RI_KEY_E0_FLAG),
            Some(VK_RMENU_CODE)
        );
        assert_eq!(
            raw_keyboard_to_vk(VK_MENU_CODE, 0x38, 0),
            Some(VK_LMENU_CODE)
        );
        assert_eq!(
            raw_keyboard_to_vk(VK_CONTROL_CODE, 0x1D, RI_KEY_E0_FLAG),
            Some(VK_RCONTROL_CODE)
        );
        assert_eq!(
            raw_keyboard_to_vk(VK_CONTROL_CODE, 0x1D, 0),
            Some(VK_LCONTROL_CODE)
        );
        // AltGr synthetic LControl / Pause E1 / overrun 0xFF are ignored
        assert_eq!(raw_keyboard_to_vk(VK_CONTROL_CODE, 0x021D, 0), None);
        assert_eq!(
            raw_keyboard_to_vk(VK_CONTROL_CODE, 0x1D, RI_KEY_E1_FLAG),
            None
        );
        assert_eq!(raw_keyboard_to_vk(0xFF, 0x00, 0), None);
        assert_eq!(raw_keyboard_to_vk(0x77, 0x42, 0), Some(0x77)); // F8
    }

    #[test]
    fn identifies_remote_desktop_client_executables() {
        assert!(is_remote_client_exe(r"C:\Windows\System32\mstsc.exe"));
        assert!(is_remote_client_exe(
            r"D:\Program Files\Netease\GameViewer\bin\GameViewer.exe"
        ));
        assert!(is_remote_client_exe(
            r"C:\Program Files\RustDesk\RustDesk.exe"
        ));
        assert!(is_remote_client_exe(r"C:\Apps\seanRD.exe"));
        assert!(is_remote_client_exe("ToDesk.exe"));
        assert!(!is_remote_client_exe(r"C:\Windows\notepad.exe"));
        assert!(!is_remote_client_exe(r"C:\Program Files\WeChat\WeChat.exe"));
        assert!(!is_remote_client_exe(""));
    }

    #[test]
    fn remote_client_auto_mode_forces_sync_friendly_clipboard_paste() {
        // Local short Chinese text -> DirectSendInput
        assert_eq!(
            plan_injection(InjectMode::Auto, "你好世界", true, false, false),
            InjectionStrategy::DirectSendInput
        );
        // Same short Chinese text into remote desktop -> ClipboardPaste without monitor exclusion
        assert_eq!(
            plan_injection(InjectMode::Auto, "你好世界", true, false, true),
            InjectionStrategy::ClipboardPaste {
                exclude_from_monitors: false,
                pre_paste_delay_ms: 80,
                restore_delay_ms: 450,
                allow_send_input_fallback: true,
            }
        );
        // Local long text -> ClipboardPaste WITH monitor exclusion and 180ms restore wait
        assert_eq!(
            plan_injection(
                InjectMode::Auto,
                "这是一段超过十二个字的中文测试文本用于验证本地剪贴板策略",
                true,
                false,
                false
            ),
            InjectionStrategy::ClipboardPaste {
                exclude_from_monitors: true,
                pre_paste_delay_ms: 20,
                restore_delay_ms: 180,
                allow_send_input_fallback: true,
            }
        );
    }
}
