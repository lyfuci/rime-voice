use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW,
    EndPaint, FillRect, InvalidateRect, SelectObject, SetBkMode, SetTextColor, SetWindowRgn,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, FF_SWISS, FW_SEMIBOLD, HGDIOBJ, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, KillTimer, RegisterClassW,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, SystemParametersInfoW,
    CS_HREDRAW, CS_VREDRAW, HWND_TOPMOST, LWA_ALPHA, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOSIZE,
    SW_HIDE, SW_SHOWNOACTIVATE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_PAINT, WM_TIMER, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const HUD_WIDTH: i32 = 400;
const HUD_HEIGHT: i32 = 44;
const HUD_HIDE_TIMER_ID: usize = 1001;

#[derive(Debug, Clone)]
pub struct HudDisplay {
    pub dot_rgb: u32,
    pub text: String,
    pub level: Option<f32>,
}

impl Default for HudDisplay {
    fn default() -> Self {
        Self {
            dot_rgb: rgb(56, 189, 248),
            text: String::new(),
            level: None,
        }
    }
}

thread_local! {
    static HUD_STATE: RefCell<HudDisplay> = RefCell::new(HudDisplay::default());
}

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

pub struct HudWindow {
    hwnd: HWND,
    enabled: bool,
}

impl HudWindow {
    pub fn create(enabled: bool) -> Result<Self, String> {
        let class_name = to_wide("RimeVoiceHudPillClass");
        let hinstance =
            unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW 失败: {e}"))?;

        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(hud_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }

        let (x, y) = compute_bottom_center_pos();
        let ex_style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED;
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                x,
                y,
                HUD_WIDTH,
                HUD_HEIGHT,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
            .map_err(|e| format!("创建浮动状态条窗口失败: {e}"))?
        };

        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 232, LWA_ALPHA);
            let rgn = CreateRoundRectRgn(0, 0, HUD_WIDTH + 1, HUD_HEIGHT + 1, 20, 20);
            if !rgn.is_invalid() && SetWindowRgn(hwnd, Some(rgn), false) == 0 {
                // Only free HRGN if SetWindowRgn failed; on success Windows owns it.
                let _ = DeleteObject(HGDIOBJ(rgn.0));
            }
        }

        Ok(Self { hwnd, enabled })
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.hide();
        }
    }

    pub fn show_recording(
        &self,
        elapsed_sec: u64,
        lang_label: &str,
        hotkey_label: &str,
        level: f32,
    ) {
        if !self.enabled {
            return;
        }
        let mins = elapsed_sec / 60;
        let secs = elapsed_sec % 60;
        let text =
            format!("录音中 {mins:02}:{secs:02} [{lang_label}] · {hotkey_label}结束 / Esc取消");
        self.update_and_show(
            HudDisplay {
                dot_rgb: rgb(239, 68, 68),
                text,
                level: Some(level),
            },
            None,
        );
    }

    pub fn show_transcribing(&self, backend_label: &str) {
        if !self.enabled {
            return;
        }
        self.update_and_show(
            HudDisplay {
                dot_rgb: rgb(245, 158, 11),
                text: format!("正在识别 [{backend_label}]…"),
                level: None,
            },
            None,
        );
    }

    pub fn show_polishing(&self) {
        if !self.enabled {
            return;
        }
        self.update_and_show(
            HudDisplay {
                dot_rgb: rgb(168, 85, 247),
                text: "LLM 润色中…".to_string(),
                level: None,
            },
            None,
        );
    }

    pub fn show_ready(&self, hotkey_label: &str, backend_label: &str, already_running: bool) {
        let prefix = if already_running {
            "已在运行"
        } else {
            "已就绪"
        };
        self.update_and_show(
            HudDisplay {
                dot_rgb: rgb(56, 189, 248),
                text: format!("{prefix} · {hotkey_label}开关 [{backend_label}]（托盘可配置）"),
                level: None,
            },
            Some(3000),
        );
    }

    pub fn show_done(&self, preview: &str) {
        if !self.enabled {
            return;
        }
        let short: String = preview.chars().take(18).collect();
        let suffix = if preview.chars().count() > 18 {
            "…"
        } else {
            ""
        };
        self.update_and_show(
            HudDisplay {
                dot_rgb: rgb(34, 197, 94),
                text: format!("已上屏：{short}{suffix}"),
                level: None,
            },
            Some(1200),
        );
    }

    pub fn show_empty(&self) {
        if !self.enabled {
            return;
        }
        self.update_and_show(
            HudDisplay {
                dot_rgb: rgb(148, 163, 184),
                text: "未识别到清晰语音".to_string(),
                level: None,
            },
            Some(1200),
        );
    }

    pub fn show_error(&self, err: &str) {
        if !self.enabled {
            return;
        }
        let short: String = err.chars().take(28).collect();
        let suffix = if err.chars().count() > 28 { "…" } else { "" };
        self.update_and_show(
            HudDisplay {
                dot_rgb: rgb(248, 113, 113),
                text: format!("失败：{short}{suffix}"),
                level: None,
            },
            Some(3200),
        );
    }

    pub fn hide(&self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), HUD_HIDE_TIMER_ID);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn update_and_show(&self, state: HudDisplay, auto_hide_ms: Option<u32>) {
        HUD_STATE.with(|slot| {
            *slot.borrow_mut() = state;
        });
        let (x, y) = compute_bottom_center_pos();
        unsafe {
            let _ = KillTimer(Some(self.hwnd), HUD_HIDE_TIMER_ID);
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(self.hwnd), None, true);
            if let Some(ms) = auto_hide_ms {
                let _ = SetTimer(Some(self.hwnd), HUD_HIDE_TIMER_ID, ms, None);
            }
        }
    }
}

impl Drop for HudWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn compute_bottom_center_pos() -> (i32, i32) {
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
        let x = work.left + (work.right - work.left - HUD_WIDTH) / 2;
        let y = work.bottom - HUD_HEIGHT - 24;
        (x.max(0), y.max(0))
    } else {
        (600, 900)
    }
}

unsafe extern "system" fn hud_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER if wparam.0 == HUD_HIDE_TIMER_ID => {
            let _ = KillTimer(Some(hwnd), HUD_HIDE_TIMER_ID);
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let state = HUD_STATE.with(|s| s.borrow().clone());

            // Dark pill background (#181B22)
            let bg_brush = CreateSolidBrush(COLORREF(rgb(24, 27, 34)));
            let full_rect = RECT {
                left: 0,
                top: 0,
                right: HUD_WIDTH,
                bottom: HUD_HEIGHT,
            };
            FillRect(hdc, &full_rect, bg_brush);
            let _ = DeleteObject(HGDIOBJ(bg_brush.0));

            // Status indicator dot
            let dot_brush = CreateSolidBrush(COLORREF(state.dot_rgb));
            let dot_rect = RECT {
                left: 16,
                top: 17,
                right: 26,
                bottom: 27,
            };
            FillRect(hdc, &dot_rect, dot_brush);
            let _ = DeleteObject(HGDIOBJ(dot_brush.0));

            // Status label
            let font_face = to_wide("Microsoft YaHei UI");
            let font = CreateFontW(
                16,
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                PCWSTR(font_face.as_ptr()),
            );
            let old_font = SelectObject(hdc, HGDIOBJ(font.0));
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, COLORREF(rgb(241, 245, 249)));

            let mut text_rect = RECT {
                left: 36,
                top: 4,
                right: HUD_WIDTH - 14,
                bottom: if state.level.is_some() {
                    30
                } else {
                    HUD_HEIGHT - 4
                },
            };
            let mut wide_text: Vec<u16> = OsStr::new(&state.text).encode_wide().collect();
            if !wide_text.is_empty() {
                DrawTextW(
                    hdc,
                    &mut wide_text,
                    &mut text_rect,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
            SelectObject(hdc, old_font);
            let _ = DeleteObject(HGDIOBJ(font.0));

            // Live mic volume meter bar during recording
            if let Some(level) = state.level {
                let track_left = 36;
                let track_right = HUD_WIDTH - 18;
                let track_top = 33;
                let track_bottom = 37;
                let track_brush = CreateSolidBrush(COLORREF(rgb(51, 65, 85)));
                let track_rect = RECT {
                    left: track_left,
                    top: track_top,
                    right: track_right,
                    bottom: track_bottom,
                };
                FillRect(hdc, &track_rect, track_brush);
                let _ = DeleteObject(HGDIOBJ(track_brush.0));

                let fill_w = ((track_right - track_left) as f32 * level.clamp(0.04, 1.0)) as i32;
                let fill_brush = CreateSolidBrush(COLORREF(rgb(56, 189, 248)));
                let fill_rect = RECT {
                    left: track_left,
                    top: track_top,
                    right: track_left + fill_w,
                    bottom: track_bottom,
                };
                FillRect(hdc, &fill_rect, fill_brush);
                let _ = DeleteObject(HGDIOBJ(fill_brush.0));
            }

            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
