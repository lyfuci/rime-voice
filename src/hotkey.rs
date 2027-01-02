use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalKey {
    Target,
    Escape,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyEdge {
    Down,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    ToggleRecording,
    CancelRecording,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TapOutcome {
    pub action: Option<HotkeyAction>,
    /// True when releasing an Alt trigger after a bare tap so Windows suppresses menu-bar focus.
    pub need_menu_mask: bool,
    /// True when the hook should swallow the key event so OS/apps do not receive it
    /// (e.g., Escape cancel down/up, or non-modifier triggers like CapsLock / F8 / F9).
    pub consume_key: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetectorState {
    Idle,
    Armed,
    ChordConsumed,
}

/// Pure, platform-agnostic state machine that detects bare taps of a trigger key
/// (such as Right Alt) without firing on key auto-repeat or shortcut chords.
#[derive(Debug)]
pub struct TapDetector {
    state: DetectorState,
    trigger_is_alt: bool,
    trigger_is_modifier: bool,
    cancel_with_escape: bool,
    debounce: Duration,
    last_toggle_at: Option<Instant>,
    swallow_next_escape_up: bool,
}

impl TapDetector {
    pub fn new(
        trigger_is_alt: bool,
        trigger_is_modifier: bool,
        cancel_with_escape: bool,
        debounce: Duration,
    ) -> Self {
        Self {
            state: DetectorState::Idle,
            trigger_is_alt,
            trigger_is_modifier,
            cancel_with_escape,
            debounce,
            last_toggle_at: None,
            swallow_next_escape_up: false,
        }
    }

    pub fn update_settings(
        &mut self,
        trigger_is_alt: bool,
        trigger_is_modifier: bool,
        cancel_with_escape: bool,
        debounce: Duration,
    ) {
        self.trigger_is_alt = trigger_is_alt;
        self.trigger_is_modifier = trigger_is_modifier;
        self.cancel_with_escape = cancel_with_escape;
        self.debounce = debounce;
        self.state = DetectorState::Idle;
        self.swallow_next_escape_up = false;
    }

    /// Resets a stale `Armed`/`ChordConsumed` state if the OS dropped a `KeyUp`
    /// (for instance when focus switched to a UAC or elevated window).
    pub fn reset_if_target_released(&mut self) {
        if self.state != DetectorState::Idle {
            self.state = DetectorState::Idle;
        }
    }

    pub fn is_armed_or_chord(&self) -> bool {
        self.state != DetectorState::Idle
    }

    pub fn on_key(
        &mut self,
        key: LogicalKey,
        edge: KeyEdge,
        is_recording: bool,
        now: Instant,
    ) -> TapOutcome {
        // Swallow matching Escape Up immediately following a consumed Escape Cancel Down.
        if key == LogicalKey::Escape && edge == KeyEdge::Up && self.swallow_next_escape_up {
            self.swallow_next_escape_up = false;
            return TapOutcome {
                action: None,
                need_menu_mask: false,
                consume_key: true,
            };
        }

        // Dedicated non-modifier keys (CapsLock / F8 / F9) trigger immediately on release
        // and consume both Down and Up so CapsLock LED / IDE shortcuts never misfire.
        if !self.trigger_is_modifier && key == LogicalKey::Target {
            return match (self.state, edge) {
                (DetectorState::Idle, KeyEdge::Down) => {
                    self.state = DetectorState::Armed;
                    TapOutcome {
                        action: None,
                        need_menu_mask: false,
                        consume_key: true,
                    }
                }
                (_, KeyEdge::Down) => TapOutcome {
                    action: None,
                    need_menu_mask: false,
                    consume_key: true,
                },
                (DetectorState::Armed, KeyEdge::Up) => {
                    self.state = DetectorState::Idle;
                    let action = self.try_emit_toggle(now);
                    TapOutcome {
                        action,
                        need_menu_mask: false,
                        consume_key: true,
                    }
                }
                (_, KeyEdge::Up) => {
                    self.state = DetectorState::Idle;
                    // Never swallow an orphan KeyUp whose KeyDown was not consumed (e.g., virtual
                    // keyboard or paused KeyDown), otherwise the OS receives an unbalanced KeyDown.
                    TapOutcome {
                        action: None,
                        need_menu_mask: false,
                        consume_key: false,
                    }
                }
            };
        }

        match (self.state, key, edge) {
            // Press target modifier while idle -> arm bare-tap detection.
            (DetectorState::Idle, LogicalKey::Target, KeyEdge::Down) => {
                self.state = DetectorState::Armed;
                TapOutcome {
                    action: None,
                    need_menu_mask: false,
                    consume_key: false,
                }
            }
            // OS key auto-repeat while holding target key -> ignore.
            (
                DetectorState::Armed | DetectorState::ChordConsumed,
                LogicalKey::Target,
                KeyEdge::Down,
            ) => TapOutcome {
                action: None,
                need_menu_mask: false,
                consume_key: false,
            },
            // Any other key pressed while target modifier is held -> chord, do not toggle.
            (DetectorState::Armed, LogicalKey::Other | LogicalKey::Escape, KeyEdge::Down) => {
                self.state = DetectorState::ChordConsumed;
                TapOutcome {
                    action: None,
                    need_menu_mask: false,
                    consume_key: false,
                }
            }
            // Bare tap completed on target release -> emit ToggleRecording (with debounce + Alt menu mask).
            (DetectorState::Armed, LogicalKey::Target, KeyEdge::Up) => {
                self.state = DetectorState::Idle;
                let action = self.try_emit_toggle(now);
                TapOutcome {
                    action,
                    need_menu_mask: self.trigger_is_alt,
                    consume_key: false,
                }
            }
            // Release after chord -> return cleanly to idle without toggling.
            (DetectorState::ChordConsumed, LogicalKey::Target, KeyEdge::Up) => {
                self.state = DetectorState::Idle;
                TapOutcome {
                    action: None,
                    need_menu_mask: false,
                    consume_key: false,
                }
            }
            // Escape while idle and actively recording -> cancel recording and swallow Esc Down + Up.
            (DetectorState::Idle, LogicalKey::Escape, KeyEdge::Down)
                if is_recording && self.cancel_with_escape =>
            {
                self.swallow_next_escape_up = true;
                TapOutcome {
                    action: Some(HotkeyAction::CancelRecording),
                    need_menu_mask: false,
                    consume_key: true,
                }
            }
            _ => TapOutcome {
                action: None,
                need_menu_mask: false,
                consume_key: false,
            },
        }
    }

    fn try_emit_toggle(&mut self, now: Instant) -> Option<HotkeyAction> {
        let debounced = self
            .last_toggle_at
            .map(|prev| now.saturating_duration_since(prev) < self.debounce)
            .unwrap_or(false);
        if debounced {
            None
        } else {
            self.last_toggle_at = Some(now);
            Some(HotkeyAction::ToggleRecording)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_right_alt_tap_toggles_and_requests_menu_mask() {
        let mut det = TapDetector::new(true, true, true, Duration::from_millis(150));
        let t0 = Instant::now();
        let down = det.on_key(LogicalKey::Target, KeyEdge::Down, false, t0);
        assert_eq!(down.action, None);
        assert!(!down.need_menu_mask);
        assert!(!down.consume_key);

        let up = det.on_key(
            LogicalKey::Target,
            KeyEdge::Up,
            false,
            t0 + Duration::from_millis(40),
        );
        assert_eq!(up.action, Some(HotkeyAction::ToggleRecording));
        assert!(up.need_menu_mask);
        assert!(!up.consume_key);
    }

    #[test]
    fn auto_repeat_while_holding_does_not_fire_twice() {
        let mut det = TapDetector::new(true, true, true, Duration::from_millis(150));
        let t0 = Instant::now();
        assert_eq!(
            det.on_key(LogicalKey::Target, KeyEdge::Down, false, t0)
                .action,
            None
        );
        assert_eq!(
            det.on_key(
                LogicalKey::Target,
                KeyEdge::Down,
                false,
                t0 + Duration::from_millis(300)
            )
            .action,
            None
        );
        let up = det.on_key(
            LogicalKey::Target,
            KeyEdge::Up,
            false,
            t0 + Duration::from_millis(500),
        );
        assert_eq!(up.action, Some(HotkeyAction::ToggleRecording));
    }

    #[test]
    fn chord_with_other_key_never_toggles() {
        let mut det = TapDetector::new(true, true, true, Duration::from_millis(150));
        let t0 = Instant::now();
        det.on_key(LogicalKey::Target, KeyEdge::Down, false, t0);
        det.on_key(
            LogicalKey::Other,
            KeyEdge::Down,
            false,
            t0 + Duration::from_millis(20),
        );
        det.on_key(
            LogicalKey::Other,
            KeyEdge::Up,
            false,
            t0 + Duration::from_millis(40),
        );
        let up = det.on_key(
            LogicalKey::Target,
            KeyEdge::Up,
            false,
            t0 + Duration::from_millis(60),
        );
        assert_eq!(up.action, None);
        assert!(!up.need_menu_mask);
    }

    #[test]
    fn debounce_absorbs_bounce_and_allows_subsequent_toggle() {
        let mut det = TapDetector::new(true, true, true, Duration::from_millis(150));
        let t0 = Instant::now();
        det.on_key(LogicalKey::Target, KeyEdge::Down, false, t0);
        assert_eq!(
            det.on_key(
                LogicalKey::Target,
                KeyEdge::Up,
                false,
                t0 + Duration::from_millis(30)
            )
            .action,
            Some(HotkeyAction::ToggleRecording)
        );
        // Bounce 50ms later -> suppressed, but still masks Alt menu bar.
        det.on_key(
            LogicalKey::Target,
            KeyEdge::Down,
            true,
            t0 + Duration::from_millis(60),
        );
        let bounce = det.on_key(
            LogicalKey::Target,
            KeyEdge::Up,
            true,
            t0 + Duration::from_millis(80),
        );
        assert_eq!(bounce.action, None);
        assert!(bounce.need_menu_mask);

        // Real stop press 300ms later -> fires.
        det.on_key(
            LogicalKey::Target,
            KeyEdge::Down,
            true,
            t0 + Duration::from_millis(300),
        );
        assert_eq!(
            det.on_key(
                LogicalKey::Target,
                KeyEdge::Up,
                true,
                t0 + Duration::from_millis(340)
            )
            .action,
            Some(HotkeyAction::ToggleRecording)
        );
    }

    #[test]
    fn escape_cancels_and_swallows_both_down_and_up() {
        let mut det = TapDetector::new(true, true, true, Duration::from_millis(150));
        let t0 = Instant::now();
        let idle_esc = det.on_key(LogicalKey::Escape, KeyEdge::Down, false, t0);
        assert_eq!(idle_esc.action, None);
        assert!(!idle_esc.consume_key);

        let rec_down = det.on_key(LogicalKey::Escape, KeyEdge::Down, true, t0);
        assert_eq!(rec_down.action, Some(HotkeyAction::CancelRecording));
        assert!(rec_down.consume_key);

        let rec_up = det.on_key(
            LogicalKey::Escape,
            KeyEdge::Up,
            false,
            t0 + Duration::from_millis(40),
        );
        assert_eq!(rec_up.action, None);
        assert!(rec_up.consume_key);
    }

    #[test]
    fn non_modifier_trigger_consumes_down_and_up() {
        let mut det = TapDetector::new(false, false, true, Duration::from_millis(150));
        let t0 = Instant::now();
        let down = det.on_key(LogicalKey::Target, KeyEdge::Down, false, t0);
        assert!(down.consume_key);
        assert_eq!(down.action, None);

        let up = det.on_key(
            LogicalKey::Target,
            KeyEdge::Up,
            false,
            t0 + Duration::from_millis(30),
        );
        assert!(up.consume_key);
        assert_eq!(up.action, Some(HotkeyAction::ToggleRecording));

        // An orphan KeyUp while Idle (when KeyDown was passed through) must NOT be consumed.
        let orphan_up = det.on_key(
            LogicalKey::Target,
            KeyEdge::Up,
            false,
            t0 + Duration::from_millis(300),
        );
        assert!(!orphan_up.consume_key);
        assert_eq!(orphan_up.action, None);
    }

    #[test]
    fn reset_recovers_after_dropped_key_up() {
        let mut det = TapDetector::new(true, true, true, Duration::from_millis(150));
        let t0 = Instant::now();
        det.on_key(LogicalKey::Target, KeyEdge::Down, false, t0);
        assert!(det.is_armed_or_chord());
        det.reset_if_target_released();
        assert!(!det.is_armed_or_chord());

        // Escape cancel works immediately after recovery.
        let esc = det.on_key(LogicalKey::Escape, KeyEdge::Down, true, t0);
        assert_eq!(esc.action, Some(HotkeyAction::CancelRecording));
    }
}
