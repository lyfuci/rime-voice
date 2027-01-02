use crate::floating_ball::{
    clamp_to_rect, default_ball_position, render_ball_bgra, BallGesture, BallRenderState,
    BallVisualPhase, DragMoveOutcome, ReleaseOutcome, ScreenRect, BALL_CANVAS_SIZE,
};
use std::cell::RefCell;
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{copy_nonoverlapping, null_mut};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetMonitorInfoW,
    MonitorFromPoint, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowRect, LoadCursorW,
    PostMessageW, RegisterClassW, SetCursor, SetWindowPos, ShowWindow, SystemParametersInfoW,
    UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, HWND_TOPMOST, IDC_HAND, IDC_SIZEALL,
    MA_NOACTIVATE, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, ULW_ALPHA, WM_APP, WM_CANCELMODE, WM_CAPTURECHANGED,
    WM_DISPLAYCHANGE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_RBUTTONUP,
    WM_SETCURSOR, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

// Standard WinUser.h WM_MOUSELEAVE (0x02A3), delivered by TrackMouseEvent(TME_LEAVE).
const WM_MOUSELEAVE: u32 = 0x02A3;

pub const WM_APP_BALL_TOGGLE: u32 = WM_APP + 10;
pub const WM_APP_BALL_RIGHT_CLICK: u32 = WM_APP + 11;
pub const WM_APP_BALL_MOVED: u32 = WM_APP + 12;

/// Reusable 64x64 32-bit premultiplied BGRA DIB surface avoiding per-frame GDI allocations
/// during 60ms recording halo updates.
struct BallSurface {
    mem_dc: HDC,
    dib_bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    bits_ptr: *mut u8,
    byte_len: usize,
}

impl BallSurface {
    fn new() -> Option<Self> {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: BALL_CANVAS_SIZE,
                biHeight: -BALL_CANVAS_SIZE, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let mem_dc = CreateCompatibleDC(None);
            if mem_dc.is_invalid() {
                return None;
            }
            let mut bits_raw: *mut core::ffi::c_void = null_mut();
            let Ok(dib_bmp) =
                CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_raw, None, 0)
            else {
                let _ = DeleteDC(mem_dc);
                return None;
            };
            if bits_raw.is_null() {
                let _ = DeleteObject(HGDIOBJ(dib_bmp.0));
                let _ = DeleteDC(mem_dc);
                return None;
            }
            let old_bmp = SelectObject(mem_dc, HGDIOBJ(dib_bmp.0));
            Some(Self {
                mem_dc,
                dib_bmp,
                old_bmp,
                bits_ptr: bits_raw as *mut u8,
                byte_len: (BALL_CANVAS_SIZE * BALL_CANVAS_SIZE * 4) as usize,
            })
        }
    }

    fn upload_and_present(&self, hwnd: HWND, state: BallRenderState) {
        let pixels = render_ball_bgra(state);
        debug_assert_eq!(pixels.len(), self.byte_len);
        unsafe {
            copy_nonoverlapping(pixels.as_ptr(), self.bits_ptr, self.byte_len);
            let size = SIZE {
                cx: BALL_CANVAS_SIZE,
                cy: BALL_CANVAS_SIZE,
            };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                None,
                None,
                Some(&size),
                Some(self.mem_dc),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }
}

impl Drop for BallSurface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.old_bmp);
            let _ = DeleteObject(HGDIOBJ(self.dib_bmp.0));
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

struct BallInnerState {
    controller_hwnd: HWND,
    surface: Option<BallSurface>,
    render: BallRenderState,
    gesture: BallGesture,
    pos_x: i32,
    pos_y: i32,
}

thread_local! {
    static BALL_STATE: RefCell<Option<BallInnerState>> = const { RefCell::new(None) };
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn primary_work_area() -> ScreenRect {
    let mut work = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut work as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if ok.is_ok() {
        ScreenRect::new(work.left, work.top, work.right, work.bottom)
    } else {
        ScreenRect::new(0, 0, 1920, 1040)
    }
}

fn monitor_rect_for_point(x: i32, y: i32, nearest: bool) -> Option<ScreenRect> {
    let flags = if nearest {
        MONITOR_DEFAULTTONEAREST
    } else {
        MONITOR_DEFAULTTONULL
    };
    let hmon = unsafe { MonitorFromPoint(POINT { x, y }, flags) };
    if hmon.is_invalid() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
        let r = info.rcMonitor;
        Some(ScreenRect::new(r.left, r.top, r.right, r.bottom))
    } else {
        None
    }
}

/// Resolves a saved or restored position against actual attached monitors (avoiding dead-space
/// holes in mismatched multi-monitor bounding rectangles).
fn resolve_on_active_monitors(saved: Option<(i32, i32)>) -> (i32, i32) {
    if let Some((x, y)) = saved {
        let cx = x.saturating_add(BALL_CANVAS_SIZE / 2);
        let cy = y.saturating_add(BALL_CANVAS_SIZE / 2);
        if let Some(mon_rect) = monitor_rect_for_point(cx, cy, false) {
            return clamp_to_rect(x, y, mon_rect);
        }
    }
    default_ball_position(primary_work_area())
}

/// Clamps a live drag coordinate onto the nearest real monitor's bounds.
fn clamp_to_nearest_monitor(x: i32, y: i32) -> (i32, i32) {
    let cx = x.saturating_add(BALL_CANVAS_SIZE / 2);
    let cy = y.saturating_add(BALL_CANVAS_SIZE / 2);
    let bounds = monitor_rect_for_point(cx, cy, true).unwrap_or_else(primary_work_area);
    clamp_to_rect(x, y, bounds)
}

fn paint_current_ball(hwnd: HWND) {
    BALL_STATE.with(|slot| {
        if let Ok(guard) = slot.try_borrow() {
            if let Some(st) = guard.as_ref() {
                if let Some(surf) = st.surface.as_ref() {
                    surf.upload_and_present(hwnd, st.render);
                }
            }
        }
    });
}

pub struct FloatingBallWindow {
    hwnd: HWND,
    enabled: bool,
}

impl FloatingBallWindow {
    pub fn create(
        controller_hwnd: HWND,
        enabled: bool,
        saved_pos: Option<(i32, i32)>,
    ) -> Result<Self, String> {
        let class_name = to_wide("RimeVoiceFloatingBallClass");
        let hinstance =
            unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW 失败: {e}"))?;

        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(ball_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }

        let (x, y) = resolve_on_active_monitors(saved_pos);
        let ex_style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED;
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                x,
                y,
                BALL_CANVAS_SIZE,
                BALL_CANVAS_SIZE,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
            .map_err(|e| format!("创建桌面悬浮球窗口失败: {e}"))?
        };

        let render = BallRenderState::default();
        BALL_STATE.with(|slot| {
            *slot.borrow_mut() = Some(BallInnerState {
                controller_hwnd,
                surface: BallSurface::new(),
                render,
                gesture: BallGesture::default(),
                pos_x: x,
                pos_y: y,
            });
        });

        paint_current_ball(hwnd);
        if enabled {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    x,
                    y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE,
                );
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }

        Ok(Self { hwnd, enabled })
    }

    pub fn set_enabled(&mut self, enabled: bool, saved_pos: Option<(i32, i32)>) {
        let was_enabled = self.enabled;
        self.enabled = enabled;
        if !enabled {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            return;
        }
        let (x, y) = resolve_on_active_monitors(saved_pos);
        let needs_move = BALL_STATE.with(|slot| {
            let mut guard = slot.borrow_mut();
            if let Some(st) = guard.as_mut() {
                let moved = !was_enabled || st.pos_x != x || st.pos_y != y;
                st.pos_x = x;
                st.pos_y = y;
                moved
            } else {
                true
            }
        });
        paint_current_ball(self.hwnd);
        unsafe {
            if needs_move {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    x,
                    y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            if !was_enabled {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }

    pub fn set_phase(&self, phase: BallVisualPhase) {
        let changed = BALL_STATE.with(|slot| {
            let mut guard = slot.borrow_mut();
            let Some(st) = guard.as_mut() else {
                return false;
            };
            let prev = st.render;
            st.render.phase = phase;
            if phase != BallVisualPhase::Recording {
                st.render.level = 0.0;
            }
            st.render != prev
        });
        if changed && self.enabled {
            paint_current_ball(self.hwnd);
        }
    }

    pub fn set_recording_level(&self, level: f32) {
        if !self.enabled {
            return;
        }
        let changed = BALL_STATE.with(|slot| {
            let mut guard = slot.borrow_mut();
            let Some(st) = guard.as_mut() else {
                return false;
            };
            if st.render.phase != BallVisualPhase::Recording {
                return false;
            }
            let clamped = level.clamp(0.0, 1.0);
            if (st.render.level - clamped).abs() < 0.02 {
                return false;
            }
            st.render.level = clamped;
            true
        });
        if changed {
            paint_current_ball(self.hwnd);
        }
    }
}

impl Drop for FloatingBallWindow {
    fn drop(&mut self) {
        BALL_STATE.with(|slot| {
            *slot.borrow_mut() = None;
        });
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn post_moved(controller_hwnd: HWND, x: i32, y: i32) {
    unsafe {
        let _ = PostMessageW(
            Some(controller_hwnd),
            WM_APP_BALL_MOVED,
            WPARAM(x as u32 as usize),
            LPARAM(y as u32 as isize),
        );
    }
}

unsafe extern "system" fn ball_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // CRITICAL: Never activate the floating ball on mouse click so the target editor
        // keeps keyboard focus for text injection (`SendInput` / `Ctrl+V`).
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),

        WM_SETCURSOR => {
            let dragging = BALL_STATE.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|st| st.gesture.is_dragging())
            });
            let cursor_id = if dragging { IDC_SIZEALL } else { IDC_HAND };
            if let Ok(cur) = LoadCursorW(None, cursor_id) {
                SetCursor(Some(cur));
            }
            LRESULT(1)
        }

        WM_LBUTTONDOWN => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mut rect = RECT::default();
            let _ = GetWindowRect(hwnd, &mut rect);
            SetCapture(hwnd);

            let updated = BALL_STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                st.gesture.on_lbutton_down(pt.x, pt.y, rect.left, rect.top);
                st.render.pressed = true;
                true
            });
            if updated {
                paint_current_ball(hwnd);
            }
            LRESULT(0)
        }

        WM_MOUSEMOVE => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            enum MoveAction {
                None,
                MoveWin(i32, i32),
                PaintHover,
            }

            let action = BALL_STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(st) = guard.as_mut() else {
                    return MoveAction::None;
                };
                if st.gesture.is_pressed() {
                    match st.gesture.on_mouse_move(pt.x, pt.y) {
                        DragMoveOutcome::Moved { x, y } => {
                            let (cx, cy) = clamp_to_nearest_monitor(x, y);
                            st.pos_x = cx;
                            st.pos_y = cy;
                            MoveAction::MoveWin(cx, cy)
                        }
                        DragMoveOutcome::Ignored => MoveAction::None,
                    }
                } else if !st.render.hovered {
                    st.render.hovered = true;
                    MoveAction::PaintHover
                } else {
                    MoveAction::None
                }
            });

            match action {
                MoveAction::MoveWin(x, y) => {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        x,
                        y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                MoveAction::PaintHover => {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    paint_current_ball(hwnd);
                }
                MoveAction::None => {}
            }
            LRESULT(0)
        }

        WM_MOUSELEAVE => {
            let changed = BALL_STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                if st.render.hovered {
                    st.render.hovered = false;
                    true
                } else {
                    false
                }
            });
            if changed {
                paint_current_ball(hwnd);
            }
            LRESULT(0)
        }

        WM_LBUTTONUP => {
            // CRITICAL ORDERING: Settle gesture state BEFORE calling `ReleaseCapture()`.
            // Win32 synchronously dispatches `WM_CAPTURECHANGED` inside `ReleaseCapture()`;
            // if `ReleaseCapture()` ran first, `WM_CAPTURECHANGED` would invoke `on_cancel()`
            // and wipe `pressed`/`dragging` before `on_lbutton_up()` could observe the click.
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            let result = BALL_STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let st = guard.as_mut()?;
                st.render.pressed = false;
                let outcome = st.gesture.on_lbutton_up(pt.x, pt.y);
                let final_outcome = match outcome {
                    ReleaseOutcome::DragFinished { x, y } => {
                        let (cx, cy) = clamp_to_nearest_monitor(x, y);
                        st.pos_x = cx;
                        st.pos_y = cy;
                        ReleaseOutcome::DragFinished { x: cx, y: cy }
                    }
                    other => other,
                };
                Some((st.controller_hwnd, final_outcome))
            });

            let _ = ReleaseCapture();

            if let Some((ctrl_hwnd, outcome)) = result {
                paint_current_ball(hwnd);
                match outcome {
                    ReleaseOutcome::Clicked => {
                        let _ =
                            PostMessageW(Some(ctrl_hwnd), WM_APP_BALL_TOGGLE, WPARAM(0), LPARAM(0));
                    }
                    ReleaseOutcome::DragFinished { x, y } => {
                        let _ = SetWindowPos(
                            hwnd,
                            Some(HWND_TOPMOST),
                            x,
                            y,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                        post_moved(ctrl_hwnd, x, y);
                    }
                    ReleaseOutcome::None => {}
                }
            }
            LRESULT(0)
        }

        WM_RBUTTONUP => {
            let ctrl_hwnd =
                BALL_STATE.with(|slot| slot.borrow().as_ref().map(|st| st.controller_hwnd));
            if let Some(ctrl_hwnd) = ctrl_hwnd {
                let _ = PostMessageW(
                    Some(ctrl_hwnd),
                    WM_APP_BALL_RIGHT_CLICK,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            LRESULT(0)
        }

        WM_CAPTURECHANGED | WM_CANCELMODE => {
            let result = BALL_STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let st = guard.as_mut()?;
                let was_pressed = st.render.pressed;
                st.render.pressed = false;
                let dragged = st.gesture.on_cancel().map(|(x, y)| {
                    let (cx, cy) = clamp_to_nearest_monitor(x, y);
                    st.pos_x = cx;
                    st.pos_y = cy;
                    (cx, cy)
                });
                Some((st.controller_hwnd, was_pressed, dragged))
            });
            if let Some((ctrl_hwnd, was_pressed, dragged)) = result {
                if was_pressed {
                    paint_current_ball(hwnd);
                }
                if let Some((x, y)) = dragged {
                    post_moved(ctrl_hwnd, x, y);
                }
            }
            LRESULT(0)
        }

        WM_DISPLAYCHANGE => {
            let adjusted = BALL_STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let st = guard.as_mut()?;
                let (nx, ny) = resolve_on_active_monitors(Some((st.pos_x, st.pos_y)));
                if nx != st.pos_x || ny != st.pos_y {
                    st.pos_x = nx;
                    st.pos_y = ny;
                    Some((nx, ny))
                } else {
                    None
                }
            });
            if let Some((x, y)) = adjusted {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    x,
                    y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowLongPtrW, IsWindowVisible, PeekMessageW, SendMessageW,
        GWL_EXSTYLE, HWND_MESSAGE, MSG, PM_REMOVE, WINDOW_EX_STYLE, WS_OVERLAPPED,
    };

    unsafe extern "system" fn test_recv_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    #[test]
    fn floating_ball_click_dispatches_toggle_without_stealing_focus() {
        let hinstance = unsafe { GetModuleHandleW(None) }.unwrap();
        let recv_class = to_wide("RimeVoiceBallTestReceiverClass");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(test_recv_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(recv_class.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }
        let recv_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(recv_class.as_ptr()),
                PCWSTR::null(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinstance.into()),
                None,
            )
            .unwrap()
        };

        let prev_fg = unsafe { GetForegroundWindow() };
        let mut ball = FloatingBallWindow::create(recv_hwnd, false, None).unwrap();

        unsafe {
            let ex = GetWindowLongPtrW(ball.hwnd, GWL_EXSTYLE) as u32;
            assert_ne!(ex & WS_EX_NOACTIVATE.0, 0);
            assert_ne!(ex & WS_EX_TOPMOST.0, 0);
            assert_ne!(ex & WS_EX_TOOLWINDOW.0, 0);
            assert_ne!(ex & WS_EX_LAYERED.0, 0);
            assert!(!IsWindowVisible(ball.hwnd).as_bool());

            let activate_res = SendMessageW(
                ball.hwnd,
                WM_MOUSEACTIVATE,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
            assert_eq!(activate_res.0, MA_NOACTIVATE as isize);
        }

        ball.set_enabled(true, Some((200, 200)));

        // Regression test for P0: real WM_LBUTTONDOWN (SetCapture) -> WM_LBUTTONUP (ReleaseCapture
        // synchronously triggers WM_CAPTURECHANGED) MUST still post WM_APP_BALL_TOGGLE!
        unsafe {
            let _ = SendMessageW(ball.hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(LPARAM(0)));
            let _ = SendMessageW(ball.hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(0)));

            let mut msg = MSG::default();
            let got_toggle = PeekMessageW(
                &mut msg,
                Some(recv_hwnd),
                WM_APP_BALL_TOGGLE,
                WM_APP_BALL_TOGGLE,
                PM_REMOVE,
            )
            .as_bool();
            assert!(
                got_toggle,
                "WM_LBUTTONUP must post WM_APP_BALL_TOGGLE before ReleaseCapture clears capture"
            );
        }

        ball.set_phase(BallVisualPhase::Recording);
        ball.set_recording_level(0.65);
        ball.set_phase(BallVisualPhase::Busy);
        ball.set_phase(BallVisualPhase::Idle);

        unsafe {
            assert!(IsWindowVisible(ball.hwnd).as_bool());
            assert_ne!(GetForegroundWindow(), ball.hwnd);
            if !prev_fg.is_invalid() {
                assert_eq!(GetForegroundWindow(), prev_fg);
            }
        }

        ball.set_enabled(false, None);
        unsafe {
            assert!(!IsWindowVisible(ball.hwnd).as_bool());
            let _ = DestroyWindow(recv_hwnd);
        }
    }
}
