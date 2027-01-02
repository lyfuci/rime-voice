use crate::floating_ball::{
    clamp_to_rect, render_ball_bgra, resolve_ball_position, BallGesture, BallRenderState,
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
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetSystemMetrics, GetWindowRect,
    LoadCursorW, PostMessageW, RegisterClassW, SetCursor, SetWindowPos, ShowWindow,
    SystemParametersInfoW, UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, HWND_TOPMOST, IDC_HAND,
    IDC_SIZEALL, MA_NOACTIVATE, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE,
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

struct BallInnerState {
    controller_hwnd: HWND,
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

fn virtual_screen_rect() -> ScreenRect {
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if w > 0 && h > 0 {
            ScreenRect::new(left, top, left + w, top + h)
        } else {
            primary_work_area()
        }
    }
}

fn paint_layered_ball(hwnd: HWND, state: BallRenderState) {
    let pixels = render_ball_bgra(state);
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
            return;
        }
        let mut bits_ptr: *mut core::ffi::c_void = null_mut();
        let Ok(bmp) = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        else {
            let _ = DeleteDC(mem_dc);
            return;
        };
        if !bits_ptr.is_null() {
            copy_nonoverlapping(pixels.as_ptr(), bits_ptr as *mut u8, pixels.len());
        }
        let old = SelectObject(mem_dc, HGDIOBJ(bmp.0));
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
            Some(mem_dc),
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        SelectObject(mem_dc, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem_dc);
    }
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

        let (x, y) = resolve_ball_position(saved_pos, virtual_screen_rect(), primary_work_area());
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
                render,
                gesture: BallGesture::default(),
                pos_x: x,
                pos_y: y,
            });
        });

        paint_layered_ball(hwnd, render);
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
        let (x, y) = resolve_ball_position(saved_pos, virtual_screen_rect(), primary_work_area());
        let (needs_move, render) = BALL_STATE.with(|slot| {
            let mut guard = slot.borrow_mut();
            if let Some(st) = guard.as_mut() {
                let moved = !was_enabled || st.pos_x != x || st.pos_y != y;
                st.pos_x = x;
                st.pos_y = y;
                (moved, st.render)
            } else {
                (true, BallRenderState::default())
            }
        });
        paint_layered_ball(self.hwnd, render);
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
        let next = BALL_STATE.with(|slot| {
            let mut guard = slot.borrow_mut();
            let st = guard.as_mut()?;
            let prev = st.render;
            st.render.phase = phase;
            if phase != BallVisualPhase::Recording {
                st.render.level = 0.0;
            }
            if st.render != prev {
                Some(st.render)
            } else {
                None
            }
        });
        if let Some(render) = next {
            if self.enabled {
                paint_layered_ball(self.hwnd, render);
            }
        }
    }

    pub fn set_recording_level(&self, level: f32) {
        if !self.enabled {
            return;
        }
        let next = BALL_STATE.with(|slot| {
            let mut guard = slot.borrow_mut();
            let st = guard.as_mut()?;
            if st.render.phase != BallVisualPhase::Recording {
                return None;
            }
            let clamped = level.clamp(0.0, 1.0);
            if (st.render.level - clamped).abs() < 0.02 {
                return None;
            }
            st.render.level = clamped;
            Some(st.render)
        });
        if let Some(render) = next {
            paint_layered_ball(self.hwnd, render);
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

            let render = BALL_STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let st = guard.as_mut()?;
                st.gesture.on_lbutton_down(pt.x, pt.y, rect.left, rect.top);
                st.render.pressed = true;
                Some(st.render)
            });
            if let Some(r) = render {
                paint_layered_ball(hwnd, r);
            }
            LRESULT(0)
        }

        WM_MOUSEMOVE => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            enum MoveAction {
                None,
                MoveWin(i32, i32),
                PaintHover(BallRenderState),
            }

            let action = BALL_STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(st) = guard.as_mut() else {
                    return MoveAction::None;
                };
                if st.gesture.is_pressed() {
                    match st.gesture.on_mouse_move(pt.x, pt.y) {
                        DragMoveOutcome::Moved { x, y } => {
                            let (cx, cy) = clamp_to_rect(x, y, virtual_screen_rect());
                            st.pos_x = cx;
                            st.pos_y = cy;
                            MoveAction::MoveWin(cx, cy)
                        }
                        DragMoveOutcome::Ignored => MoveAction::None,
                    }
                } else if !st.render.hovered {
                    st.render.hovered = true;
                    MoveAction::PaintHover(st.render)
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
                MoveAction::PaintHover(r) => {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    paint_layered_ball(hwnd, r);
                }
                MoveAction::None => {}
            }
            LRESULT(0)
        }

        WM_MOUSELEAVE => {
            let render = BALL_STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let st = guard.as_mut()?;
                if st.render.hovered {
                    st.render.hovered = false;
                    Some(st.render)
                } else {
                    None
                }
            });
            if let Some(r) = render {
                paint_layered_ball(hwnd, r);
            }
            LRESULT(0)
        }

        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            let result = BALL_STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let st = guard.as_mut()?;
                st.render.pressed = false;
                let outcome = st.gesture.on_lbutton_up(pt.x, pt.y);
                let final_outcome = match outcome {
                    ReleaseOutcome::DragFinished { x, y } => {
                        let (cx, cy) = clamp_to_rect(x, y, virtual_screen_rect());
                        st.pos_x = cx;
                        st.pos_y = cy;
                        ReleaseOutcome::DragFinished { x: cx, y: cy }
                    }
                    other => other,
                };
                Some((st.controller_hwnd, st.render, final_outcome))
            });

            if let Some((ctrl_hwnd, r, outcome)) = result {
                paint_layered_ball(hwnd, r);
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
                    let (cx, cy) = clamp_to_rect(x, y, virtual_screen_rect());
                    st.pos_x = cx;
                    st.pos_y = cy;
                    (cx, cy)
                });
                Some((st.controller_hwnd, was_pressed, st.render, dragged))
            });
            if let Some((ctrl_hwnd, was_pressed, r, dragged)) = result {
                if was_pressed {
                    paint_layered_ball(hwnd, r);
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
                let (nx, ny) = resolve_ball_position(
                    Some((st.pos_x, st.pos_y)),
                    virtual_screen_rect(),
                    primary_work_area(),
                );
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
        GetForegroundWindow, GetWindowLongPtrW, IsWindowVisible, SendMessageW, GWL_EXSTYLE,
    };

    #[test]
    fn floating_ball_window_is_non_activating_and_toggles_visibility_cleanly() {
        let prev_fg = unsafe { GetForegroundWindow() };
        let mut ball = FloatingBallWindow::create(HWND::default(), false, None).unwrap();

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
        ball.set_phase(BallVisualPhase::Recording);
        ball.set_recording_level(0.65);
        ball.set_phase(BallVisualPhase::Busy);
        ball.set_phase(BallVisualPhase::Idle);

        unsafe {
            assert!(IsWindowVisible(ball.hwnd).as_bool());
            // Showing and updating the floating ball must never steal foreground focus.
            assert_ne!(GetForegroundWindow(), ball.hwnd);
            if !prev_fg.is_invalid() {
                assert_eq!(GetForegroundWindow(), prev_fg);
            }
        }

        ball.set_enabled(false, None);
        unsafe {
            assert!(!IsWindowVisible(ball.hwnd).as_bool());
        }
    }
}
