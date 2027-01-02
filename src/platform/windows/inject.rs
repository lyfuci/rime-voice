use crate::config::GeneralConfig;
use crate::remote::{
    is_remote_client_exe_with_extras, plan_injection, InjectionOptions, InjectionStrategy,
};
use std::cell::RefCell;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::copy_nonoverlapping;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, GlobalFree, SetLastError, ERROR_ACCESS_DENIED, HANDLE, HGLOBAL,
    HWND, LPARAM, LRESULT, NO_ERROR, WPARAM,
};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::DataExchange::{
    CloseClipboard, CountClipboardFormats, EmptyClipboard, GetClipboardData, GetClipboardOwner,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Ole::{
    CF_BITMAP, CF_DIB, CF_DIBV5, CF_ENHMETAFILE, CF_HDROP, CF_UNICODETEXT,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow,
    GetWindowThreadProcessId, PeekMessageW, RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG,
    PM_REMOVE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_DESTROYCLIPBOARD, WM_RENDERALLFORMATS,
    WM_RENDERFORMAT, WNDCLASSW,
};

const CLIPBOARD_OWNER_CLASS: &str = "RimeVoiceClipboardOwnerClass";
const POST_RENDER_SETTLE_MS: u64 = 120;
const MAX_DIAG_LOG_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetWindowSnapshot {
    pub hwnd: isize,
    pub pid: u32,
}

#[derive(Debug, Clone)]
struct ForegroundWindowInfo {
    hwnd: isize,
    pid: u32,
    exe_basename: Option<String>,
    access_denied: bool,
    target_elevated_over_self: bool,
}

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

struct ProcessHandleGuard(HANDLE);

impl Drop for ProcessHandleGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct DelayedRenderState {
    text: String,
    rendered: bool,
    rendered_at: Option<Instant>,
    rendered_after_paste: bool,
    paste_sent: bool,
    ownership_lost: bool,
    expected_seq: u32,
}

thread_local! {
    static DELAYED_STATE: RefCell<Option<DelayedRenderState>> = const { RefCell::new(None) };
}

static CLIPBOARD_CLASS_INIT: OnceLock<Result<(), String>> = OnceLock::new();
static BINARY_CLIPBOARD_FORMATS: OnceLock<Vec<u32>> = OnceLock::new();
static RICH_TEXT_CLIPBOARD_FORMATS: OnceLock<Vec<u32>> = OnceLock::new();
static SELF_ELEVATED: OnceLock<Option<bool>> = OnceLock::new();

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn ensure_clipboard_owner_class() -> Result<(), String> {
    CLIPBOARD_CLASS_INIT
        .get_or_init(|| {
            let class_name = to_wide(CLIPBOARD_OWNER_CLASS);
            let hinstance = unsafe { GetModuleHandleW(None).ok().map(Into::into) };
            let wc = WNDCLASSW {
                lpfnWndProc: Some(clipboard_wnd_proc),
                hInstance: hinstance.unwrap_or_default(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            let atom = unsafe { RegisterClassW(&wc) };
            if atom == 0 {
                return Err("注册剪贴板属主窗口类失败".to_string());
            }
            Ok(())
        })
        .clone()
}

fn alloc_utf16_hglobal(text: &str) -> Result<HGLOBAL, String> {
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let bytes = wide.len() * size_of::<u16>();
    unsafe {
        let hglobal =
            GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(|e| format!("分配剪贴板内存失败: {e}"))?;
        let dst = GlobalLock(hglobal) as *mut u16;
        if dst.is_null() {
            let _ = GlobalFree(Some(hglobal));
            return Err("锁定剪贴板内存失败".to_string());
        }
        copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        let _ = GlobalUnlock(hglobal);
        Ok(hglobal)
    }
}

unsafe extern "system" fn clipboard_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_RENDERFORMAT => {
            if wparam.0 as u32 == CF_UNICODETEXT.0 as u32 {
                // MSDN: clipboard is already open on behalf of the requester; do NOT call
                // OpenClipboard or CloseClipboard inside WM_RENDERFORMAT.
                DELAYED_STATE.with(|slot| {
                    if let Ok(mut guard) = slot.try_borrow_mut() {
                        if let Some(state) = guard.as_mut() {
                            if let Ok(hglobal) = alloc_utf16_hglobal(&state.text) {
                                if SetClipboardData(
                                    CF_UNICODETEXT.0 as u32,
                                    Some(HANDLE(hglobal.0)),
                                )
                                .is_ok()
                                {
                                    state.rendered = true;
                                    state.rendered_at = Some(Instant::now());
                                    if state.paste_sent {
                                        state.rendered_after_paste = true;
                                    }
                                    // Rendering calls SetClipboardData which increments the
                                    // clipboard sequence number; keep our fence synchronized.
                                    state.expected_seq = GetClipboardSequenceNumber();
                                } else {
                                    let _ = GlobalFree(Some(hglobal));
                                }
                            }
                        }
                    }
                });
            }
            LRESULT(0)
        }
        WM_RENDERALLFORMATS => {
            DELAYED_STATE.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(state) = guard.as_mut() {
                        if !state.rendered
                            && !state.ownership_lost
                            && OpenClipboard(Some(hwnd)).is_ok()
                        {
                            if let Ok(hglobal) = alloc_utf16_hglobal(&state.text) {
                                if SetClipboardData(
                                    CF_UNICODETEXT.0 as u32,
                                    Some(HANDLE(hglobal.0)),
                                )
                                .is_ok()
                                {
                                    state.rendered = true;
                                    state.expected_seq = GetClipboardSequenceNumber();
                                } else {
                                    let _ = GlobalFree(Some(hglobal));
                                }
                            }
                            let _ = CloseClipboard();
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_DESTROYCLIPBOARD => {
            DELAYED_STATE.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(state) = guard.as_mut() {
                        state.ownership_lost = true;
                    }
                }
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct TempOwnerWindow(HWND);

impl TempOwnerWindow {
    fn create() -> Result<Self, String> {
        ensure_clipboard_owner_class()?;
        let class = to_wide(CLIPBOARD_OWNER_CLASS);
        let hinstance = unsafe { GetModuleHandleW(None).ok().map(Into::into) };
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
                hinstance,
                None,
            )
            .map_err(|e| format!("创建剪贴板属主窗口失败: {e}"))?
        };
        Ok(Self(hwnd))
    }
}

impl Drop for TempOwnerWindow {
    fn drop(&mut self) {
        // DestroyWindow BEFORE clearing DELAYED_STATE so WM_RENDERALLFORMATS can still render
        // if an unrendered format somehow remains owned by this window.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
        DELAYED_STATE.with(|slot| {
            if let Ok(mut guard) = slot.try_borrow_mut() {
                *guard = None;
            }
        });
    }
}

enum ClipboardSnapshot {
    Empty,
    Unavailable,
    Text(String),
    NonText,
}

#[derive(Debug, Default)]
struct ClipboardDiag {
    seq_written: u32,
    seq_pre_paste: u32,
    seq_pre_restore: u32,
    rendered: bool,
    rendered_after_paste: bool,
    restore_outcome: &'static str,
}

fn is_process_handle_elevated(process: HANDLE) -> Option<bool> {
    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.is_err() {
        return None;
    }
    let _token_guard = ProcessHandleGuard(token);
    let mut elev = TOKEN_ELEVATION::default();
    let mut returned: u32 = 0;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut TOKEN_ELEVATION as *mut _),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    }
    .is_ok();
    if ok {
        Some(elev.TokenIsElevated != 0)
    } else {
        None
    }
}

fn self_is_elevated() -> Option<bool> {
    *SELF_ELEVATED.get_or_init(|| is_process_handle_elevated(unsafe { GetCurrentProcess() }))
}

/// Captures the foreground top-level window and PID (e.g. when recording stops) so injection
/// can detect unexpected focus drift if `abort_on_focus_change` is enabled.
pub fn capture_foreground_target() -> Option<TargetWindowSnapshot> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return None;
    }
    Some(TargetWindowSnapshot {
        hwnd: hwnd.0 as isize,
        pid,
    })
}

fn inspect_foreground_window() -> ForegroundWindowInfo {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return ForegroundWindowInfo {
            hwnd: 0,
            pid: 0,
            exe_basename: None,
            access_denied: false,
            target_elevated_over_self: false,
        };
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return ForegroundWindowInfo {
            hwnd: hwnd.0 as isize,
            pid: 0,
            exe_basename: None,
            access_denied: false,
            target_elevated_over_self: false,
        };
    }

    let raw_handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => h,
        Err(_) => {
            let denied = unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
            return ForegroundWindowInfo {
                hwnd: hwnd.0 as isize,
                pid,
                exe_basename: None,
                access_denied: denied,
                target_elevated_over_self: false,
            };
        }
    };
    let handle = ProcessHandleGuard(raw_handle);

    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let exe_basename = if unsafe {
        QueryFullProcessImageNameW(
            handle.0,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok()
        && len > 0
    {
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        full.rsplit(['\\', '/']).next().map(str::to_string)
    } else {
        None
    };

    // Only flag UIPI elevation block when we POSITIVELY prove self is non-elevated AND target
    // is elevated (avoid false positives when EDR hooks deny OpenProcessToken on normal apps).
    let target_elevated_over_self = matches!(
        (self_is_elevated(), is_process_handle_elevated(handle.0)),
        (Some(false), Some(true))
    );

    ForegroundWindowInfo {
        hwnd: hwnd.0 as isize,
        pid,
        exe_basename,
        access_denied: false,
        target_elevated_over_self,
    }
}

pub fn inject_text(
    text: &str,
    cfg: &GeneralConfig,
    expected_target: Option<TargetWindowSnapshot>,
    diag_dir: Option<&Path>,
) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    let started = Instant::now();
    wait_for_modifiers_released(Duration::from_millis(350));

    let fg = inspect_foreground_window();
    let exe_label = fg.exe_basename.as_deref().unwrap_or("unknown");

    // Never inject keystrokes into our own hidden controller window or a missing foreground window.
    if fg.pid == 0 || fg.pid == std::process::id() {
        let err = "当前没有可输入的前台窗口，已取消上屏".to_string();
        append_inject_diag(
            diag_dir,
            "aborted_no_target",
            text.encode_utf16().count(),
            exe_label,
            false,
            fg.access_denied,
            &ClipboardDiag::default(),
            started.elapsed().as_millis(),
            Err("no_target_window"),
        );
        return Err(err);
    }

    if cfg.abort_on_focus_change {
        if let Some(exp) = expected_target {
            let pid_changed = exp.pid != 0 && fg.pid != exp.pid;
            let hwnd_changed = fg.hwnd != 0 && exp.hwnd != 0 && fg.hwnd != exp.hwnd;
            if pid_changed || hwnd_changed {
                let err = "识别期间焦点已切换到其他窗口，已取消上屏以防输错位置".to_string();
                append_inject_diag(
                    diag_dir,
                    "aborted_focus",
                    text.encode_utf16().count(),
                    exe_label,
                    false,
                    fg.access_denied,
                    &ClipboardDiag::default(),
                    started.elapsed().as_millis(),
                    Err("focus_changed"),
                );
                return Err(err);
            }
        }
    }

    if fg.target_elevated_over_self {
        let err =
            "目标窗口处于管理员权限，无法向其注入文本（请以管理员运行 rime-voice 或切回普通窗口）"
                .to_string();
        append_inject_diag(
            diag_dir,
            "aborted_uipi",
            text.encode_utf16().count(),
            exe_label,
            false,
            true,
            &ClipboardDiag::default(),
            started.elapsed().as_millis(),
            Err("uipi_elevated"),
        );
        return Err(err);
    }

    let utf16: Vec<u16> = text.encode_utf16().collect();
    let target_is_remote = fg
        .exe_basename
        .as_deref()
        .map(|exe| is_remote_client_exe_with_extras(exe, &cfg.extra_remote_clients))
        .unwrap_or(false);
    let opts = InjectionOptions::from(cfg);
    let has_non_text = if opts.restore_clipboard && !target_is_remote {
        has_non_text_clipboard_data()
    } else {
        false
    };

    let strategy = plan_injection(opts, text, has_non_text, target_is_remote, fg.access_denied);
    let mut diag = ClipboardDiag::default();

    let (strategy_name, result) = match strategy {
        InjectionStrategy::DirectSendInput => ("send_input", inject_via_send_input(&utf16)),
        InjectionStrategy::ClipboardPaste {
            exclude_from_monitors,
            use_delayed_rendering,
            pre_paste_delay_ms,
            restore_delay_ms,
            allow_send_input_fallback,
        } => {
            let sname = if use_delayed_rendering {
                "clipboard_delayed"
            } else {
                "clipboard_eager"
            };
            let res = inject_via_clipboard_impl(
                text,
                opts.restore_clipboard,
                exclude_from_monitors,
                use_delayed_rendering,
                pre_paste_delay_ms,
                restore_delay_ms,
                &mut diag,
                send_ctrl_v,
                None,
                None,
            );
            if res.is_err() && allow_send_input_fallback && !target_is_remote {
                ("send_input_fallback", inject_via_send_input(&utf16))
            } else {
                (sname, res)
            }
        }
    };

    append_inject_diag(
        diag_dir,
        strategy_name,
        utf16.len(),
        exe_label,
        target_is_remote,
        fg.access_denied,
        &diag,
        started.elapsed().as_millis(),
        result.as_ref().map(|_| ()).map_err(|_| "inject_err"),
    );

    result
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

fn registered_binary_formats() -> &'static [u32] {
    BINARY_CLIPBOARD_FORMATS.get_or_init(|| {
        ["PNG", "image/png", "Preferred DropEffect"]
            .iter()
            .filter_map(|name| {
                let wide = to_wide(name);
                let fmt = unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) };
                (fmt != 0).then_some(fmt)
            })
            .collect()
    })
}

fn registered_rich_text_formats() -> &'static [u32] {
    RICH_TEXT_CLIPBOARD_FORMATS.get_or_init(|| {
        ["HTML Format", "Rich Text Format"]
            .iter()
            .filter_map(|name| {
                let wide = to_wide(name);
                let fmt = unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) };
                (fmt != 0).then_some(fmt)
            })
            .collect()
    })
}

/// Returns `true` when the clipboard holds true non-text binary/file/image data
/// (`CF_HDROP`, `CF_DIB`, `PNG`, etc.) or lacks `CF_UNICODETEXT` altogether.
fn has_binary_clipboard_data() -> bool {
    unsafe {
        let formats = CountClipboardFormats();
        if formats == 0 {
            return false;
        }
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
            return true;
        }
        let standard_binary = [
            CF_HDROP.0 as u32,
            CF_DIB.0 as u32,
            CF_DIBV5.0 as u32,
            CF_BITMAP.0 as u32,
            CF_ENHMETAFILE.0 as u32,
        ];
        if standard_binary
            .iter()
            .any(|&fmt| IsClipboardFormatAvailable(fmt).is_ok())
        {
            return true;
        }
        registered_binary_formats()
            .iter()
            .any(|&fmt| IsClipboardFormatAvailable(fmt).is_ok())
    }
}

/// Returns `true` when the clipboard holds binary/file/image formats OR mixed rich text
/// (e.g. `CF_UNICODETEXT` alongside `HTML Format` / `Rich Text Format`) so `auto` mode
/// prefers direct `SendInput` for local apps and preserves formatting completely untouched.
fn has_non_text_clipboard_data() -> bool {
    if has_binary_clipboard_data() {
        return true;
    }
    unsafe {
        registered_rich_text_formats()
            .iter()
            .any(|&fmt| IsClipboardFormatAvailable(fmt).is_ok())
    }
}

fn pump_owner_messages_until(owner: HWND, deadline: Instant) -> (bool, Option<Instant>, u32) {
    loop {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, Some(owner), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let (lost, rendered_at, expected_seq) = DELAYED_STATE.with(|slot| {
            slot.borrow()
                .as_ref()
                .map(|s| (s.ownership_lost, s.rendered_at, s.expected_seq))
                .unwrap_or((false, None, 0))
        });
        if lost || Instant::now() >= deadline {
            return (lost, rendered_at, expected_seq);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[allow(clippy::too_many_arguments)]
fn inject_via_clipboard_impl<F>(
    text: &str,
    restore_clipboard: bool,
    exclude_from_monitors: bool,
    use_delayed_rendering: bool,
    pre_paste_delay_ms: u64,
    restore_delay_ms: u64,
    diag: &mut ClipboardDiag,
    mut send_paste: F,
    mut after_write_hook: Option<&mut dyn FnMut(usize, u32)>,
    after_paste_hook: Option<&mut dyn FnMut(u32)>,
) -> Result<(), String>
where
    F: FnMut() -> Result<(), String>,
{
    let owner = TempOwnerWindow::create()?;
    let previous = if restore_clipboard {
        snapshot_clipboard_text(owner.0)
    } else {
        ClipboardSnapshot::Empty
    };

    // Only use delayed rendering when we actually have previous plain text to restore;
    // otherwise eager write leaves data cleanly on the clipboard without needing WM_RENDERALLFORMATS.
    let delayed = use_delayed_rendering && matches!(previous, ClipboardSnapshot::Text(_));

    // Pre-paste sequence-number fence with 1 automatic retry if an external syncer/monitor
    // modifies the clipboard during `pre_paste_delay_ms`.
    let mut seq_expected = 0u32;
    let mut fence_ok = false;
    for attempt in 0..2 {
        if delayed {
            DELAYED_STATE.with(|slot| {
                *slot.borrow_mut() = Some(DelayedRenderState {
                    text: text.to_string(),
                    rendered: false,
                    rendered_at: None,
                    rendered_after_paste: false,
                    paste_sent: false,
                    ownership_lost: false,
                    expected_seq: 0,
                });
            });
        }

        let seq_written =
            write_clipboard_text(owner.0, text, true, exclude_from_monitors, delayed)?;
        seq_expected = seq_written;
        diag.seq_written = seq_written;

        if delayed {
            DELAYED_STATE.with(|slot| {
                if let Some(s) = slot.borrow_mut().as_mut() {
                    s.expected_seq = seq_written;
                }
            });
        }

        if let Some(hook) = after_write_hook.as_deref_mut() {
            hook(attempt, seq_written);
        }

        let pre_deadline = Instant::now() + Duration::from_millis(pre_paste_delay_ms);
        let lost = if delayed {
            let (lost, _, updated_seq) = pump_owner_messages_until(owner.0, pre_deadline);
            if updated_seq != 0 {
                seq_expected = updated_seq;
            }
            lost
        } else {
            thread::sleep(Duration::from_millis(pre_paste_delay_ms));
            false
        };

        let seq_now = unsafe { GetClipboardSequenceNumber() };
        let still_owner = unsafe { GetClipboardOwner() } == Ok(owner.0);
        diag.seq_pre_paste = seq_now;
        if !lost && still_owner && seq_now == seq_expected {
            fence_ok = true;
            break;
        }
    }

    if !fence_ok {
        diag.restore_outcome = "aborted_pre_paste_tamper";
        return Err("剪贴板在粘贴前被其他程序修改，已中止粘贴以防串扰".to_string());
    }

    if delayed {
        DELAYED_STATE.with(|slot| {
            if let Some(s) = slot.borrow_mut().as_mut() {
                s.paste_sent = true;
            }
        });
    }

    let paste_res = send_paste();

    if let Some(hook) = after_paste_hook {
        hook(seq_expected);
    }

    match previous {
        ClipboardSnapshot::Text(old_text) => {
            let post_deadline = Instant::now() + Duration::from_millis(restore_delay_ms);
            let ownership_lost = if delayed {
                // Always wait at least `restore_delay_ms` (unless ownership is lost early) so an
                // eager background clipboard monitor (e.g. GameViewer/Snipaste) triggering
                // WM_RENDERFORMAT early can never cause premature restore before a slow target reads.
                let (lost, rendered_at, updated_seq) =
                    pump_owner_messages_until(owner.0, post_deadline);
                if updated_seq != 0 {
                    seq_expected = updated_seq;
                }
                let (rendered, rendered_after) = DELAYED_STATE.with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .map(|s| (s.rendered, s.rendered_after_paste))
                        .unwrap_or((false, false))
                });
                diag.rendered = rendered;
                diag.rendered_after_paste = rendered_after;

                // If WM_RENDERFORMAT fired near the end of `restore_delay_ms`, extend slightly
                // by `POST_RENDER_SETTLE_MS` so the late consumer finishes copying out of HGLOBAL.
                if let (false, Some(t_render)) = (lost, rendered_at) {
                    let settle_deadline = t_render + Duration::from_millis(POST_RENDER_SETTLE_MS);
                    if Instant::now() < settle_deadline {
                        let (lost2, _, updated_seq2) =
                            pump_owner_messages_until(owner.0, settle_deadline);
                        if updated_seq2 != 0 {
                            seq_expected = updated_seq2;
                        }
                        lost2
                    } else {
                        false
                    }
                } else {
                    lost
                }
            } else {
                // Sleep in short slices so we bail out immediately if another app overwrites
                // the clipboard during the restore wait window.
                let mut lost = false;
                while Instant::now() < post_deadline {
                    if unsafe { GetClipboardSequenceNumber() } != seq_expected {
                        lost = true;
                        break;
                    }
                    let remaining = post_deadline.saturating_duration_since(Instant::now());
                    thread::sleep(remaining.min(Duration::from_millis(20)));
                }
                lost
            };

            let seq_before_restore = unsafe { GetClipboardSequenceNumber() };
            let still_owner = unsafe { GetClipboardOwner() } == Ok(owner.0);
            diag.seq_pre_restore = seq_before_restore;
            if !ownership_lost && still_owner && seq_before_restore == seq_expected {
                // Silent restore: always set all 3 exclusion flags so restoring old_text never
                // creates a new Win+V history entry or triggers a remote clipboard sync broadcast.
                let _ = write_clipboard_text(owner.0, &old_text, true, true, false);
                diag.restore_outcome = "restored";
            } else {
                diag.restore_outcome = "skipped_seq_changed";
            }
        }
        ClipboardSnapshot::NonText => {
            diag.restore_outcome = "skipped_non_text";
        }
        ClipboardSnapshot::Unavailable => {
            diag.restore_outcome = "skipped_snapshot_failed";
        }
        ClipboardSnapshot::Empty => {
            diag.restore_outcome = if restore_clipboard {
                "skipped_empty"
            } else {
                "disabled"
            };
        }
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
        return ClipboardSnapshot::Unavailable;
    };
    unsafe {
        // Only treat true binary/image/file formats as non-restorable; mixed rich text copied
        // from browsers / VS Code / Office (`CF_UNICODETEXT` + `HTML Format`/`RTF`) still backs
        // up and restores its plain text when ClipboardPaste is required (e.g. remote desktop).
        if has_binary_clipboard_data() {
            return ClipboardSnapshot::NonText;
        }
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
            return ClipboardSnapshot::Empty;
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
    let wide = to_wide(format_name);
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

/// Writes `text` (or registers a delayed-render `CF_UNICODETEXT` placeholder when `delayed == true`)
/// and returns `GetClipboardSequenceNumber()` captured immediately AFTER `CloseClipboard()`
/// (because `CloseClipboard()` synthesizes `CF_LOCALE`/`CF_TEXT`/`CF_OEMTEXT` and increments the
/// sequence number by +3), while verifying `GetClipboardOwner() == owner` to catch instant hijacks.
fn write_clipboard_text(
    owner: HWND,
    text: &str,
    mark_ephemeral: bool,
    exclude_from_monitors: bool,
    delayed: bool,
) -> Result<u32, String> {
    {
        let _guard = open_clipboard_with_retry(owner)?;
        unsafe {
            EmptyClipboard().map_err(|e| format!("清空剪贴板失败: {e}"))?;
            if delayed {
                // MSDN: SetClipboardData(fmt, NULL) for delayed rendering returns NULL on success
                // (with GetLastError() == ERROR_SUCCESS), which `windows-rs` maps to `Err(0x0)`.
                // Clear last error first and treat `NO_ERROR` as success.
                SetLastError(NO_ERROR);
                if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, None) {
                    if GetLastError() != NO_ERROR {
                        return Err(format!("注册剪贴板延迟渲染失败: {e}"));
                    }
                }
            } else {
                let hglobal = alloc_utf16_hglobal(text)?;
                if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hglobal.0))) {
                    // MSDN: caller retains ownership of hglobal when SetClipboardData fails.
                    let _ = GlobalFree(Some(hglobal));
                    return Err(format!("写入剪贴板失败: {e}"));
                }
            }
            if mark_ephemeral {
                // Keep temporary dictation snippets & silent restores out of Win+V Clipboard History
                // and Cloud Clipboard. Only omit `ExcludeClipboardContentFromMonitorProcessing` when
                // writing dictated text intended for remote-desktop clipboard sync.
                if exclude_from_monitors {
                    set_clipboard_dword_flag("ExcludeClipboardContentFromMonitorProcessing", 0);
                }
                set_clipboard_dword_flag("CanIncludeInClipboardHistory", 0);
                set_clipboard_dword_flag("CanUploadToCloudClipboard", 0);
            }
        }
    }
    // `_guard` dropped -> CloseClipboard() completed synthesized formats.
    let seq = unsafe { GetClipboardSequenceNumber() };
    if unsafe { GetClipboardOwner() } != Ok(owner) {
        return Err("剪贴板写入后立即被其他程序抢占".to_string());
    }
    Ok(seq)
}

/// Appends one privacy-safe metadata line to `<diag_dir>/inject-diag.log` (rotating at 256 KiB).
/// Never logs dictated text, clipboard contents, or window titles.
#[allow(clippy::too_many_arguments)]
fn append_inject_diag(
    diag_dir: Option<&Path>,
    strategy: &str,
    utf16_len: usize,
    exe_basename: &str,
    target_remote: bool,
    access_denied: bool,
    diag: &ClipboardDiag,
    elapsed_ms: u128,
    outcome: Result<(), &str>,
) {
    let Some(dir) = diag_dir else {
        return;
    };
    let path = dir.join("inject-diag.log");
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > MAX_DIAG_LOG_BYTES {
            let _ = fs::remove_file(&path);
        }
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let status = match outcome {
        Ok(()) => "ok",
        Err(kind) => kind,
    };
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(
            f,
            "ts={ts} strategy={strategy} len={utf16_len} exe={exe_basename} remote={target_remote} denied={access_denied} seq_w={} seq_pre={} seq_post={} rendered={} restore={} ms={elapsed_ms} status={status}",
            diag.seq_written,
            diag.seq_pre_paste,
            diag.seq_pre_restore,
            diag.rendered_after_paste,
            if diag.restore_outcome.is_empty() { "n/a" } else { diag.restore_outcome },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    static CLIPBOARD_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn read_system_clipboard_text() -> Option<String> {
        let owner = TempOwnerWindow::create().ok()?;
        match snapshot_clipboard_text(owner.0) {
            ClipboardSnapshot::Text(s) => Some(s),
            _ => None,
        }
    }

    fn write_external_text(text: &str) {
        let owner = TempOwnerWindow::create().unwrap();
        let _ = write_clipboard_text(owner.0, text, false, false, false).unwrap();
    }

    #[test]
    fn t1_slow_consumer_reads_dictated_text_via_delayed_rendering_and_restores_old() {
        let _lock = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let saved = read_system_clipboard_text();
        write_external_text("OLD_TEXT_T1");

        let read_by_target = Arc::new(Mutex::new(None::<String>));
        let read_clone = Arc::clone(&read_by_target);
        let reader_handle = Arc::new(Mutex::new(None::<thread::JoinHandle<()>>));
        let reader_clone = Arc::clone(&reader_handle);

        let mut diag = ClipboardDiag::default();
        let res = inject_via_clipboard_impl(
            "DICTATED_CHINESE_语音测试_T1",
            true,
            true,
            true,
            20,
            700,
            &mut diag,
            move || {
                // Simulate a slow Electron/Chromium target reading clipboard 250ms after Ctrl+V.
                let rc = Arc::clone(&read_clone);
                let h = thread::spawn(move || {
                    thread::sleep(Duration::from_millis(250));
                    let owner = TempOwnerWindow::create().unwrap();
                    let _g = open_clipboard_with_retry(owner.0).unwrap();
                    unsafe {
                        let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).unwrap();
                        let hg = HGLOBAL(handle.0);
                        let max_units = GlobalSize(hg) / size_of::<u16>();
                        let ptr = GlobalLock(hg) as *const u16;
                        let slice = std::slice::from_raw_parts(ptr, max_units);
                        let len = slice.iter().position(|&u| u == 0).unwrap_or(max_units);
                        let got = String::from_utf16_lossy(&slice[..len]);
                        let _ = GlobalUnlock(hg);
                        *rc.lock().unwrap() = Some(got);
                    }
                });
                *reader_clone.lock().unwrap() = Some(h);
                Ok(())
            },
            None,
            None,
        );

        if let Some(h) = reader_handle.lock().unwrap().take() {
            h.join().unwrap();
        }
        assert!(res.is_ok(), "unexpected error: {res:?}");
        assert_eq!(
            read_by_target.lock().unwrap().as_deref(),
            Some("DICTATED_CHINESE_语音测试_T1")
        );
        // On a host with active clipboard monitors (e.g. GameViewer / Snipaste), WM_RENDERFORMAT
        // may fire early during pre_paste_delay_ms, in which case we still wait the full restore
        // delay so the 250ms slow target reads our dictated text cleanly.
        assert!(diag.rendered);
        assert_eq!(diag.restore_outcome, "restored");
        assert_eq!(read_system_clipboard_text().as_deref(), Some("OLD_TEXT_T1"));

        if let Some(orig) = saved {
            write_external_text(&orig);
        }
    }

    #[test]
    fn t2_pre_paste_external_overwrite_retries_instead_of_blind_paste() {
        let _lock = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let saved = read_system_clipboard_text();
        write_external_text("OLD_TEXT_T2");

        let pasted_value = Arc::new(Mutex::new(None::<String>));
        let pv = Arc::clone(&pasted_value);
        let mut diag = ClipboardDiag::default();

        // Inject a foreign overwrite right after attempt 0 writes the clipboard;
        // the sequence fence must catch it, retry once, and paste OUR text (not FOREIGN_TEXT).
        let mut tamper_once = |attempt: usize, _seq: u32| {
            if attempt == 0 {
                write_external_text("FOREIGN_SYNC_TEXT");
            }
        };
        let res = inject_via_clipboard_impl(
            "OUR_DICTATED_T2",
            true,
            true,
            false,
            20,
            120,
            &mut diag,
            move || {
                *pv.lock().unwrap() = read_system_clipboard_text();
                Ok(())
            },
            Some(&mut tamper_once),
            None,
        );
        assert!(res.is_ok(), "retry should recover cleanly: {res:?}");
        assert_eq!(
            pasted_value.lock().unwrap().as_deref(),
            Some("OUR_DICTATED_T2")
        );

        if let Some(orig) = saved {
            write_external_text(&orig);
        }
    }

    #[test]
    fn t2b_persistent_pre_paste_tamper_aborts_without_calling_paste() {
        let _lock = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let saved = read_system_clipboard_text();
        write_external_text("OLD_TEXT_T2B");

        let paste_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pc = Arc::clone(&paste_calls);
        let mut diag = ClipboardDiag::default();
        let mut tamper_always = |_attempt: usize, _seq: u32| {
            write_external_text("FOREIGN_ALWAYS");
        };
        let res = inject_via_clipboard_impl(
            "OUR_DICTATED_T2B",
            true,
            true,
            false,
            15,
            120,
            &mut diag,
            move || {
                pc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
            Some(&mut tamper_always),
            None,
        );
        assert!(
            res.is_err(),
            "persistent tamper must abort instead of blind paste"
        );
        assert_eq!(paste_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(diag.restore_outcome, "aborted_pre_paste_tamper");

        if let Some(orig) = saved {
            write_external_text(&orig);
        }
    }

    #[test]
    fn t3_pre_restore_external_overwrite_skips_restore() {
        let _lock = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let saved = read_system_clipboard_text();
        write_external_text("OLD_TEXT_T3");

        let mut diag = ClipboardDiag::default();
        let mut overwrite_after_paste = |_seq: u32| {
            write_external_text("USER_NEW_COPY_T3");
        };
        let res = inject_via_clipboard_impl(
            "OUR_DICTATED_T3",
            true,
            true,
            false,
            20,
            120,
            &mut diag,
            || Ok(()),
            None,
            Some(&mut overwrite_after_paste),
        );
        assert!(res.is_ok());
        assert_eq!(diag.restore_outcome, "skipped_seq_changed");
        assert_eq!(
            read_system_clipboard_text().as_deref(),
            Some("USER_NEW_COPY_T3")
        );

        if let Some(orig) = saved {
            write_external_text(&orig);
        }
    }

    #[test]
    fn t4_mixed_html_and_text_clipboard_detected_as_non_text() {
        let _lock = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let saved = read_system_clipboard_text();

        {
            let owner = TempOwnerWindow::create().unwrap();
            let _g = open_clipboard_with_retry(owner.0).unwrap();
            unsafe {
                EmptyClipboard().unwrap();
                let hg = alloc_utf16_hglobal("rich text sample").unwrap();
                SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hg.0))).unwrap();
                let html_fmt = RegisterClipboardFormatW(PCWSTR(to_wide("HTML Format").as_ptr()));
                assert_ne!(html_fmt, 0);
                let hg_html = alloc_utf16_hglobal("<b>rich</b>").unwrap();
                SetClipboardData(html_fmt, Some(HANDLE(hg_html.0))).unwrap();
            }
        }
        assert!(has_non_text_clipboard_data());
        assert!(!has_binary_clipboard_data());

        // When ClipboardPaste is forced (e.g. remote desktop or multiline polish), plain text
        // from mixed HTML+text clipboard MUST be restored rather than permanently wiped.
        let mut diag = ClipboardDiag::default();
        let res = inject_via_clipboard_impl(
            "DICTATED_T4",
            true,
            true,
            false,
            20,
            80,
            &mut diag,
            || Ok(()),
            None,
            None,
        );
        assert!(res.is_ok());
        assert_eq!(diag.restore_outcome, "restored");
        assert_eq!(
            read_system_clipboard_text().as_deref(),
            Some("rich text sample")
        );

        if let Some(orig) = saved {
            write_external_text(&orig);
        }
    }
}
