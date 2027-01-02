//! Pure cross-platform geometry, click/drag gesture disambiguation, and anti-aliased
//! premultiplied-BGRA rendering for the optional clickable floating microphone ball.

/// Square logical pixel dimensions of the layered floating ball window.
/// Includes margin around the 46px orb for soft drop shadow and live recording volume halo.
pub const BALL_CANVAS_SIZE: i32 = 64;

/// Minimum pointer movement (in pixels along either axis) before a left-press becomes a drag.
pub const DRAG_THRESHOLD_PX: i32 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ScreenRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    pub const fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }

    pub const fn contains_point(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BallVisualPhase {
    #[default]
    Idle,
    Recording,
    Busy,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BallRenderState {
    pub phase: BallVisualPhase,
    pub hovered: bool,
    pub pressed: bool,
    /// Normalized microphone RMS level in `0.0..=1.0`, used for the outer recording halo.
    pub level: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragMoveOutcome {
    Ignored,
    Moved { x: i32, y: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseOutcome {
    None,
    Clicked,
    DragFinished { x: i32, y: i32 },
}

/// Pure click-vs-drag gesture state machine for the floating ball.
#[derive(Debug, Clone, Copy, Default)]
pub struct BallGesture {
    pressed: bool,
    dragging: bool,
    press_cursor_x: i32,
    press_cursor_y: i32,
    press_win_x: i32,
    press_win_y: i32,
    last_win_x: i32,
    last_win_y: i32,
}

impl BallGesture {
    pub fn is_pressed(&self) -> bool {
        self.pressed
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    pub fn on_lbutton_down(&mut self, cursor_x: i32, cursor_y: i32, win_x: i32, win_y: i32) {
        self.pressed = true;
        self.dragging = false;
        self.press_cursor_x = cursor_x;
        self.press_cursor_y = cursor_y;
        self.press_win_x = win_x;
        self.press_win_y = win_y;
        self.last_win_x = win_x;
        self.last_win_y = win_y;
    }

    pub fn on_mouse_move(&mut self, cursor_x: i32, cursor_y: i32) -> DragMoveOutcome {
        if !self.pressed {
            return DragMoveOutcome::Ignored;
        }
        let dx = cursor_x.saturating_sub(self.press_cursor_x);
        let dy = cursor_y.saturating_sub(self.press_cursor_y);
        if !self.dragging && dx.abs().max(dy.abs()) < DRAG_THRESHOLD_PX {
            return DragMoveOutcome::Ignored;
        }
        self.dragging = true;
        let x = self.press_win_x.saturating_add(dx);
        let y = self.press_win_y.saturating_add(dy);
        self.last_win_x = x;
        self.last_win_y = y;
        DragMoveOutcome::Moved { x, y }
    }

    pub fn on_lbutton_up(&mut self, cursor_x: i32, cursor_y: i32) -> ReleaseOutcome {
        if !self.pressed {
            return ReleaseOutcome::None;
        }
        let was_dragging = self.dragging;
        self.pressed = false;
        self.dragging = false;
        if was_dragging {
            let dx = cursor_x.saturating_sub(self.press_cursor_x);
            let dy = cursor_y.saturating_sub(self.press_cursor_y);
            let x = self.press_win_x.saturating_add(dx);
            let y = self.press_win_y.saturating_add(dy);
            self.last_win_x = x;
            self.last_win_y = y;
            ReleaseOutcome::DragFinished { x, y }
        } else {
            ReleaseOutcome::Clicked
        }
    }

    /// Resets gesture state on `WM_CAPTURECHANGED` / `WM_CANCELMODE`.
    /// Returns the last dragged coordinates if a drag was interrupted mid-flight.
    pub fn on_cancel(&mut self) -> Option<(i32, i32)> {
        let was_dragging = self.dragging;
        self.pressed = false;
        self.dragging = false;
        if was_dragging {
            Some((self.last_win_x, self.last_win_y))
        } else {
            None
        }
    }
}

/// Clamps the top-left corner of the floating ball canvas so it stays completely inside `bounds`.
pub fn clamp_to_rect(x: i32, y: i32, bounds: ScreenRect) -> (i32, i32) {
    let max_x = bounds.right.saturating_sub(BALL_CANVAS_SIZE);
    let max_y = bounds.bottom.saturating_sub(BALL_CANVAS_SIZE);
    let clamped_x = if max_x <= bounds.left {
        bounds.left
    } else {
        x.clamp(bounds.left, max_x)
    };
    let clamped_y = if max_y <= bounds.top {
        bounds.top
    } else {
        y.clamp(bounds.top, max_y)
    };
    (clamped_x, clamped_y)
}

/// Default placement: bottom-right of primary work area, above the taskbar and clear of the HUD pill.
pub fn default_ball_position(primary_work_area: ScreenRect) -> (i32, i32) {
    let x = primary_work_area
        .right
        .saturating_sub(BALL_CANVAS_SIZE)
        .saturating_sub(24);
    let y = primary_work_area
        .bottom
        .saturating_sub(BALL_CANVAS_SIZE)
        .saturating_sub(84);
    clamp_to_rect(x, y, primary_work_area)
}

/// Resolves the initial/restored floating ball position, falling back to `default_ball_position`
/// if a saved coordinate is missing or lies outside the current virtual desktop (e.g. unplugged monitor).
pub fn resolve_ball_position(
    saved: Option<(i32, i32)>,
    virtual_screen: ScreenRect,
    primary_work_area: ScreenRect,
) -> (i32, i32) {
    if let Some((x, y)) = saved {
        let center_x = x.saturating_add(BALL_CANVAS_SIZE / 2);
        let center_y = y.saturating_add(BALL_CANVAS_SIZE / 2);
        if virtual_screen.contains_point(center_x, center_y) {
            return clamp_to_rect(x, y, virtual_screen);
        }
    }
    default_ball_position(primary_work_area)
}

#[derive(Clone, Copy)]
struct PremulRgba {
    r: f32,
    g: f32,
    b: f32,
    a: f32,
}

impl PremulRgba {
    const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };

    fn from_straight(r: u8, g: u8, b: u8, alpha: f32) -> Self {
        let a = alpha.clamp(0.0, 1.0);
        Self {
            r: (r as f32 / 255.0) * a,
            g: (g as f32 / 255.0) * a,
            b: (b as f32 / 255.0) * a,
            a,
        }
    }

    fn over(self, dst: Self) -> Self {
        let inv = 1.0 - self.a;
        Self {
            r: self.r + dst.r * inv,
            g: self.g + dst.g * inv,
            b: self.b + dst.b * inv,
            a: self.a + dst.a * inv,
        }
    }
}

fn coverage_from_sdf(sdf: f32) -> f32 {
    (0.65 - sdf).clamp(0.0, 1.0)
}

fn sd_rounded_box(px: f32, py: f32, half_w: f32, half_h: f32, radius: f32) -> f32 {
    let qx = px.abs() - half_w + radius;
    let qy = py.abs() - half_h + radius;
    let out_dist = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let in_dist = qx.max(qy).min(0.0);
    out_dist + in_dist - radius
}

fn sd_capsule_vertical(px: f32, py: f32, top_y: f32, bottom_y: f32, radius: f32) -> f32 {
    let clamped_y = py.clamp(top_y, bottom_y);
    let dy = py - clamped_y;
    (px * px + dy * dy).sqrt() - radius
}

fn sd_mic_glyph(fx: f32, fy: f32) -> f32 {
    // Capsule head
    let head = sd_capsule_vertical(fx, fy, -7.2, -0.4, 3.7);
    // U-shaped cradle around the bottom of the mic capsule
    let arc_center_y = -0.8;
    let arc_dx = fx;
    let arc_dy = fy - arc_center_y;
    let arc_r = (arc_dx * arc_dx + arc_dy * arc_dy).sqrt();
    let cradle = if arc_dy >= 0.0 {
        (arc_r - 6.7).abs() - 1.15
    } else {
        // Vertical tips of the U extending slightly up to y = -1.6
        let tip_x = fx.abs() - 6.7;
        let tip_y = (fy - (-1.6)).min(0.0);
        let top_cap = (tip_x * tip_x + tip_y * tip_y).sqrt() - 1.15;
        if fy >= -1.6 {
            tip_x.abs() - 1.15
        } else {
            top_cap
        }
    };
    // Vertical stand stem
    let stem = sd_capsule_vertical(fx, fy, 6.4, 9.8, 1.15);
    // Horizontal base bar
    let base = sd_rounded_box(fx, fy - 10.2, 4.6, 1.15, 1.1);
    head.min(cradle).min(stem).min(base)
}

fn sd_busy_dots(fx: f32, fy: f32) -> f32 {
    let d1 = ((fx + 7.5).powi(2) + fy * fy).sqrt() - 2.4;
    let d2 = (fx * fx + fy * fy).sqrt() - 2.4;
    let d3 = ((fx - 7.5).powi(2) + fy * fy).sqrt() - 2.4;
    d1.min(d2).min(d3)
}

/// Renders a 64x64 top-down 32-bit premultiplied BGRA bitmap ready for `UpdateLayeredWindow`.
pub fn render_ball_bgra(state: BallRenderState) -> Vec<u8> {
    let size = BALL_CANVAS_SIZE as usize;
    let mut out = vec![0u8; size * size * 4];
    let center = (BALL_CANVAS_SIZE as f32 - 1.0) * 0.5;
    let orb_r = if state.pressed { 20.8 } else { 22.0 };
    let level = state.level.clamp(0.0, 1.0);

    let (fill_rgb, rim_rgb) = match state.phase {
        BallVisualPhase::Idle => {
            if state.hovered {
                ((39u8, 53u8, 76u8), (125u8, 211u8, 252u8))
            } else {
                ((26u8, 35u8, 50u8), (56u8, 189u8, 248u8))
            }
        }
        BallVisualPhase::Recording => {
            if state.hovered {
                ((220u8, 38u8, 38u8), (254u8, 202u8, 202u8))
            } else {
                ((239u8, 68u8, 68u8), (252u8, 165u8, 165u8))
            }
        }
        BallVisualPhase::Busy => {
            if state.hovered {
                ((245u8, 158u8, 11u8), (254u8, 240u8, 138u8))
            } else {
                ((217u8, 119u8, 6u8), (253u8, 230u8, 138u8))
            }
        }
    };

    for y in 0..BALL_CANVAS_SIZE {
        for x in 0..BALL_CANVAS_SIZE {
            let fx = x as f32 - center;
            let fy = y as f32 - center;
            let dist = (fx * fx + fy * fy).sqrt();
            let mut px = PremulRgba::TRANSPARENT;

            // 1. Soft drop shadow shifted slightly down.
            let s_dist = (fx * fx + (fy - 2.0) * (fy - 2.0)).sqrt();
            let shadow_outer = orb_r + 4.5;
            if s_dist < shadow_outer {
                let t = ((shadow_outer - s_dist) / 5.5).clamp(0.0, 1.0);
                let shadow = PremulRgba::from_straight(0, 0, 0, t * t * 0.28);
                px = shadow.over(px);
            }

            // 2. Live voice-reactive red halo during recording.
            if state.phase == BallVisualPhase::Recording {
                let halo_r = orb_r + 2.5 + level * 6.5;
                if dist < halo_r && dist > orb_r - 1.5 {
                    let t = ((halo_r - dist) / (halo_r - orb_r + 1.5)).clamp(0.0, 1.0);
                    let halo = PremulRgba::from_straight(239, 68, 68, t * 0.42);
                    px = halo.over(px);
                }
            } else if state.hovered {
                // Subtle hover glow ring.
                let glow_r = orb_r + 3.2;
                if dist < glow_r && dist > orb_r - 1.0 {
                    let t = ((glow_r - dist) / 4.2).clamp(0.0, 1.0);
                    let glow = PremulRgba::from_straight(rim_rgb.0, rim_rgb.1, rim_rgb.2, t * 0.28);
                    px = glow.over(px);
                }
            }

            // 3. Main circular orb + subtle top-left highlight + crisp rim.
            let body_cov = coverage_from_sdf(dist - orb_r);
            if body_cov > 0.0 {
                // Gentle vertical sheen so the orb looks dimensional rather than flat.
                let sheen = ((-fy / orb_r) * 0.5 + 0.5).clamp(0.0, 1.0) * 14.0;
                let br = (fill_rgb.0 as f32 + sheen).min(255.0) as u8;
                let bg = (fill_rgb.1 as f32 + sheen).min(255.0) as u8;
                let bb = (fill_rgb.2 as f32 + sheen).min(255.0) as u8;
                let body_alpha = if state.phase == BallVisualPhase::Idle && !state.hovered {
                    0.94
                } else {
                    0.98
                };
                px = PremulRgba::from_straight(br, bg, bb, body_cov * body_alpha).over(px);

                // Inner rim stroke (~2px wide)
                let rim_sdf = (dist - (orb_r - 1.1)).abs() - 0.95;
                let rim_cov = coverage_from_sdf(rim_sdf).min(body_cov);
                if rim_cov > 0.0 {
                    px = PremulRgba::from_straight(rim_rgb.0, rim_rgb.1, rim_rgb.2, rim_cov * 0.9)
                        .over(px);
                }
            }

            // 4. Crisp white center glyph.
            let glyph_sdf = match state.phase {
                BallVisualPhase::Idle => sd_mic_glyph(fx, fy),
                BallVisualPhase::Recording => sd_rounded_box(fx, fy, 6.6, 6.6, 2.4),
                BallVisualPhase::Busy => sd_busy_dots(fx, fy),
            };
            let glyph_cov = coverage_from_sdf(glyph_sdf);
            if glyph_cov > 0.0 {
                px = PremulRgba::from_straight(255, 255, 255, glyph_cov).over(px);
            }

            let idx = (y as usize * size + x as usize) * 4;
            let a = (px.a.clamp(0.0, 1.0) * 255.0).round() as u8;
            // Enforce strict premultiplied invariant (channel <= alpha) for Win32 ULW_ALPHA.
            let b = ((px.b.clamp(0.0, 1.0) * 255.0).round() as u8).min(a);
            let g = ((px.g.clamp(0.0, 1.0) * 255.0).round() as u8).min(a);
            let r = ((px.r.clamp(0.0, 1.0) * 255.0).round() as u8).min(a);
            out[idx] = b;
            out[idx + 1] = g;
            out[idx + 2] = r;
            out[idx + 3] = a;
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_jitter_still_counts_as_click_not_drag() {
        let mut g = BallGesture::default();
        g.on_lbutton_down(500, 500, 480, 480);
        assert!(g.is_pressed());
        assert!(!g.is_dragging());

        assert_eq!(g.on_mouse_move(504, 503), DragMoveOutcome::Ignored);
        assert!(!g.is_dragging());

        assert_eq!(g.on_lbutton_up(503, 502), ReleaseOutcome::Clicked);
        assert!(!g.is_pressed());
        assert!(!g.is_dragging());
    }

    #[test]
    fn movement_past_threshold_enters_drag_and_does_not_click() {
        let mut g = BallGesture::default();
        g.on_lbutton_down(500, 500, 480, 480);

        assert_eq!(
            g.on_mouse_move(500 + DRAG_THRESHOLD_PX, 502),
            DragMoveOutcome::Moved {
                x: 480 + DRAG_THRESHOLD_PX,
                y: 482
            }
        );
        assert!(g.is_dragging());

        assert_eq!(
            g.on_mouse_move(620, 410),
            DragMoveOutcome::Moved { x: 600, y: 390 }
        );
        assert_eq!(
            g.on_lbutton_up(620, 410),
            ReleaseOutcome::DragFinished { x: 600, y: 390 }
        );
        assert!(!g.is_pressed());
        assert!(!g.is_dragging());
    }

    #[test]
    fn stray_button_up_or_cancel_never_triggers_click() {
        let mut g = BallGesture::default();
        assert_eq!(g.on_lbutton_up(100, 100), ReleaseOutcome::None);

        g.on_lbutton_down(100, 100, 80, 80);
        assert_eq!(
            g.on_mouse_move(130, 120),
            DragMoveOutcome::Moved { x: 110, y: 100 }
        );
        assert_eq!(g.on_cancel(), Some((110, 100)));
        assert!(!g.is_pressed());
        assert_eq!(g.on_lbutton_up(130, 120), ReleaseOutcome::None);
    }

    #[test]
    fn resolve_position_keeps_valid_multimonitor_and_recovers_disconnected_monitor() {
        let primary = ScreenRect::new(0, 0, 1920, 1040);
        let dual_virtual = ScreenRect::new(-1920, 0, 1920, 1080);

        // Saved on left secondary monitor (negative X) is preserved cleanly.
        assert_eq!(
            resolve_ball_position(Some((-400, 300)), dual_virtual, primary),
            (-400, 300)
        );

        // After disconnecting secondary monitor, virtual screen shrinks to primary -> snaps back safely.
        let single_virtual = ScreenRect::new(0, 0, 1920, 1080);
        assert_eq!(
            resolve_ball_position(Some((-400, 300)), single_virtual, primary),
            default_ball_position(primary)
        );

        // First-time default sits inside primary work area.
        let (dx, dy) = default_ball_position(primary);
        assert!(dx >= primary.left && dx + BALL_CANVAS_SIZE <= primary.right);
        assert!(dy >= primary.top && dy + BALL_CANVAS_SIZE <= primary.bottom);
    }

    #[test]
    fn render_ball_enforces_premultiplied_alpha_transparent_corners_and_distinct_phases() {
        for phase in [
            BallVisualPhase::Idle,
            BallVisualPhase::Recording,
            BallVisualPhase::Busy,
        ] {
            let pixels = render_ball_bgra(BallRenderState {
                phase,
                hovered: false,
                pressed: false,
                level: 0.7,
            });
            assert_eq!(
                pixels.len(),
                (BALL_CANVAS_SIZE * BALL_CANVAS_SIZE * 4) as usize
            );
            // Corner pixel (0, 0) must be completely transparent for circular click-through.
            assert_eq!(pixels[3], 0);
            // Every pixel must obey strict premultiplied BGRA invariant for Win32 ULW_ALPHA.
            for chunk in pixels.chunks_exact(4) {
                assert!(chunk[0] <= chunk[3]);
                assert!(chunk[1] <= chunk[3]);
                assert!(chunk[2] <= chunk[3]);
            }
            // Center pixel must be opaque.
            let mid = ((32 * BALL_CANVAS_SIZE + 32) * 4) as usize;
            assert!(pixels[mid + 3] >= 230);
        }

        let idle = render_ball_bgra(BallRenderState {
            phase: BallVisualPhase::Idle,
            ..Default::default()
        });
        let rec = render_ball_bgra(BallRenderState {
            phase: BallVisualPhase::Recording,
            level: 0.8,
            ..Default::default()
        });
        let busy = render_ball_bgra(BallRenderState {
            phase: BallVisualPhase::Busy,
            ..Default::default()
        });
        assert_ne!(idle, rec);
        assert_ne!(rec, busy);
        assert_ne!(idle, busy);
    }
}
