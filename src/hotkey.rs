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
    cancel_with_escape: bool,
    debounce: Duration,
    last_toggle_at: Option<Instant>,
}

impl TapDetector {
    pub fn new(trigger_is_alt: bool, cancel_with_escape: bool, debounce: Duration) -> Self {
        Self {
            state: DetectorState::Idle,
            trigger_is_alt,
            cancel_with_escape,
            debounce,
            last_toggle_at: None,
        }
    }

    pub fn update_settings(
        &mut self,
        trigger_is_alt: bool,
        cancel_with_escape: bool,
        debounce: Duration,
    ) {
        self.trigger_is_alt = trigger_is_alt;
        self.cancel_with_escape = cancel_with_escape;
        self.debounce = debounce;
        self.state = DetectorState::Idle;
    }

    pub fn on_key(
        &mut self,
        key: LogicalKey,
        edge: KeyEdge,
        is_recording: bool,
        now: Instant,
    ) -> TapOutcome {
        match (self.state, key, edge) {
            // Press target trigger while idle -> arm bare-tap detection.
            (DetectorState::Idle, LogicalKey::Target, KeyEdge::Down) => {
                self.state = DetectorState::Armed;
                TapOutcome {
                    action: None,
                    need_menu_mask: false,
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
            },
            // Any other key pressed while target is held -> mark as chord, do not toggle on release.
            (DetectorState::Armed, LogicalKey::Other | LogicalKey::Escape, KeyEdge::Down) => {
                self.state = DetectorState::ChordConsumed;
                TapOutcome {
                    action: None,
                    need_menu_mask: false,
                }
            }
            // Bare tap completed on target release -> emit ToggleRecording (with debounce + Alt menu mask).
            (DetectorState::Armed, LogicalKey::Target, KeyEdge::Up) => {
                self.state = DetectorState::Idle;
                let debounced = self
                    .last_toggle_at
                    .map(|prev| now.saturating_duration_since(prev) < self.debounce)
                    .unwrap_or(false);
                let action = if debounced {
                    None
                } else {
                    self.last_toggle_at = Some(now);
                    Some(HotkeyAction::ToggleRecording)
                };
                TapOutcome {
                    action,
                    need_menu_mask: self.trigger_is_alt,
                }
            }
            // Release after chord -> return cleanly to idle without toggling.
            (DetectorState::ChordConsumed, LogicalKey::Target, KeyEdge::Up) => {
                self.state = DetectorState::Idle;
                TapOutcome {
                    action: None,
                    need_menu_mask: false,
                }
            }
            // Escape while idle and actively recording -> cancel recording.
            (DetectorState::Idle, LogicalKey::Escape, KeyEdge::Down)
                if is_recording && self.cancel_with_escape =>
            {
                TapOutcome {
                    action: Some(HotkeyAction::CancelRecording),
                    need_menu_mask: false,
                }
            }
            _ => TapOutcome {
                action: None,
                need_menu_mask: false,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_right_alt_tap_toggles_and_requests_menu_mask() {
        let mut det = TapDetector::new(true, true, Duration::from_millis(150));
        let t0 = Instant::now();
        let down = det.on_key(LogicalKey::Target, KeyEdge::Down, false, t0);
        assert_eq!(down.action, None);
        assert!(!down.need_menu_mask);

        let up = det.on_key(
            LogicalKey::Target,
            KeyEdge::Up,
            false,
            t0 + Duration::from_millis(40),
        );
        assert_eq!(up.action, Some(HotkeyAction::ToggleRecording));
        assert!(up.need_menu_mask);
    }

    #[test]
    fn auto_repeat_while_holding_does_not_fire_twice() {
        let mut det = TapDetector::new(true, true, Duration::from_millis(150));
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
        let mut det = TapDetector::new(true, true, Duration::from_millis(150));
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
        let mut det = TapDetector::new(true, true, Duration::from_millis(150));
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
    fn escape_cancels_only_when_recording_and_idle() {
        let mut det = TapDetector::new(true, true, Duration::from_millis(150));
        let t0 = Instant::now();
        assert_eq!(
            det.on_key(LogicalKey::Escape, KeyEdge::Down, false, t0)
                .action,
            None
        );
        assert_eq!(
            det.on_key(LogicalKey::Escape, KeyEdge::Down, true, t0)
                .action,
            Some(HotkeyAction::CancelRecording)
        );
    }
}
