use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppPhase {
    Idle,
    Recording,
    Transcribing,
    Polishing { raw_text: String },
    Injecting { text: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCue {
    Start,
    Stop,
    Done,
    Cancel,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEvent {
    ToggleHotkey,
    CancelHotkey,
    RecordingStopped {
        duration: Duration,
    },
    CaptureError {
        error: String,
    },
    MaxDurationReached,
    TranscriptReady {
        cleaned_text: String,
        polish_enabled: bool,
    },
    TranscriptFailed {
        error: String,
    },
    PolishReady {
        text: String,
    },
    PolishFailed {
        error: String,
    },
    InjectSucceeded,
    InjectFailed {
        error: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEffect {
    PlayCue(AudioCue),
    StartCapture,
    StopCaptureAndSubmit,
    StopCaptureDiscard,
    RunPolish(String),
    InjectText(String),
    ShowHudRecording,
    ShowHudTranscribing,
    ShowHudPolishing,
    ShowHudDone(String),
    ShowHudEmpty,
    ShowHudError(String),
    HideHud,
}

/// Pure session state machine enforcing legal transitions between
/// Idle -> Recording -> Transcribing -> (optional Polishing) -> Injecting -> Idle.
#[derive(Debug)]
pub struct SessionMachine {
    phase: AppPhase,
    min_record_duration: Duration,
}

impl SessionMachine {
    pub fn new(min_record_duration: Duration) -> Self {
        Self {
            phase: AppPhase::Idle,
            min_record_duration,
        }
    }

    pub fn set_min_record_duration(&mut self, duration: Duration) {
        self.min_record_duration = duration;
    }

    pub fn phase(&self) -> &AppPhase {
        &self.phase
    }

    pub fn is_recording(&self) -> bool {
        matches!(self.phase, AppPhase::Recording)
    }

    pub fn handle(&mut self, event: AppEvent) -> Vec<AppEffect> {
        match (&self.phase, event) {
            (AppPhase::Idle, AppEvent::ToggleHotkey) => {
                self.phase = AppPhase::Recording;
                vec![
                    AppEffect::PlayCue(AudioCue::Start),
                    AppEffect::ShowHudRecording,
                    AppEffect::StartCapture,
                ]
            }
            (AppPhase::Recording, AppEvent::ToggleHotkey | AppEvent::MaxDurationReached) => {
                vec![AppEffect::StopCaptureAndSubmit]
            }
            (AppPhase::Recording, AppEvent::CancelHotkey) => {
                self.phase = AppPhase::Idle;
                vec![
                    AppEffect::StopCaptureDiscard,
                    AppEffect::PlayCue(AudioCue::Cancel),
                    AppEffect::HideHud,
                ]
            }
            (AppPhase::Recording, AppEvent::CaptureError { error }) => {
                self.phase = AppPhase::Idle;
                vec![
                    AppEffect::StopCaptureDiscard,
                    AppEffect::PlayCue(AudioCue::Error),
                    AppEffect::ShowHudError(error),
                ]
            }
            (AppPhase::Recording, AppEvent::RecordingStopped { duration }) => {
                if duration < self.min_record_duration {
                    self.phase = AppPhase::Idle;
                    vec![AppEffect::PlayCue(AudioCue::Cancel), AppEffect::HideHud]
                } else {
                    self.phase = AppPhase::Transcribing;
                    vec![
                        AppEffect::PlayCue(AudioCue::Stop),
                        AppEffect::ShowHudTranscribing,
                    ]
                }
            }
            (
                AppPhase::Transcribing,
                AppEvent::TranscriptReady {
                    cleaned_text,
                    polish_enabled,
                },
            ) => {
                let trimmed = cleaned_text.trim().to_string();
                if trimmed.is_empty() {
                    self.phase = AppPhase::Idle;
                    vec![
                        AppEffect::PlayCue(AudioCue::Cancel),
                        AppEffect::ShowHudEmpty,
                    ]
                } else if polish_enabled {
                    self.phase = AppPhase::Polishing {
                        raw_text: trimmed.clone(),
                    };
                    vec![AppEffect::ShowHudPolishing, AppEffect::RunPolish(trimmed)]
                } else {
                    self.phase = AppPhase::Injecting {
                        text: trimmed.clone(),
                    };
                    vec![AppEffect::InjectText(trimmed)]
                }
            }
            (AppPhase::Transcribing, AppEvent::TranscriptFailed { error }) => {
                self.phase = AppPhase::Idle;
                vec![
                    AppEffect::PlayCue(AudioCue::Error),
                    AppEffect::ShowHudError(error),
                ]
            }
            (AppPhase::Polishing { raw_text }, AppEvent::PolishReady { text }) => {
                // Never drop the user's dictated text if polish returns empty (e.g. safety filter or reasoning exhaustion).
                let trimmed = text.trim();
                let final_text = if trimmed.is_empty() {
                    raw_text.clone()
                } else {
                    trimmed.to_string()
                };
                self.phase = AppPhase::Injecting {
                    text: final_text.clone(),
                };
                vec![AppEffect::InjectText(final_text)]
            }
            (AppPhase::Polishing { raw_text }, AppEvent::PolishFailed { error: _ }) => {
                // Graceful degradation: never drop the user's dictated text if optional polish fails.
                let fallback = raw_text.clone();
                self.phase = AppPhase::Injecting {
                    text: fallback.clone(),
                };
                vec![AppEffect::InjectText(fallback)]
            }
            (AppPhase::Injecting { text }, AppEvent::InjectSucceeded) => {
                let preview = text.clone();
                self.phase = AppPhase::Idle;
                vec![
                    AppEffect::PlayCue(AudioCue::Done),
                    AppEffect::ShowHudDone(preview),
                ]
            }
            (AppPhase::Injecting { .. }, AppEvent::InjectFailed { error }) => {
                self.phase = AppPhase::Idle;
                vec![
                    AppEffect::PlayCue(AudioCue::Error),
                    AppEffect::ShowHudError(error),
                ]
            }
            // Ignore hotkey presses during Transcribing/Polishing/Injecting or stale events.
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_happy_path_waits_for_inject_completion_before_done_cue() {
        let mut sm = SessionMachine::new(Duration::from_millis(250));
        assert_eq!(sm.phase(), &AppPhase::Idle);

        let e1 = sm.handle(AppEvent::ToggleHotkey);
        assert_eq!(sm.phase(), &AppPhase::Recording);
        assert!(e1.contains(&AppEffect::StartCapture));

        let e2 = sm.handle(AppEvent::ToggleHotkey);
        assert_eq!(e2, vec![AppEffect::StopCaptureAndSubmit]);

        let e3 = sm.handle(AppEvent::RecordingStopped {
            duration: Duration::from_millis(1200),
        });
        assert_eq!(sm.phase(), &AppPhase::Transcribing);
        assert!(e3.contains(&AppEffect::ShowHudTranscribing));

        // Hotkey while transcribing is ignored.
        assert!(sm.handle(AppEvent::ToggleHotkey).is_empty());

        let e4 = sm.handle(AppEvent::TranscriptReady {
            cleaned_text: "你好世界".into(),
            polish_enabled: false,
        });
        assert_eq!(
            sm.phase(),
            &AppPhase::Injecting {
                text: "你好世界".into()
            }
        );
        // Must NOT emit Done cue or ShowHudDone before injection actually finishes.
        assert_eq!(e4, vec![AppEffect::InjectText("你好世界".into())]);
        // Hotkey while injecting is ignored so concurrent clipboard/paste never collides.
        assert!(sm.handle(AppEvent::ToggleHotkey).is_empty());

        let e5 = sm.handle(AppEvent::InjectSucceeded);
        assert_eq!(sm.phase(), &AppPhase::Idle);
        assert_eq!(
            e5,
            vec![
                AppEffect::PlayCue(AudioCue::Done),
                AppEffect::ShowHudDone("你好世界".into()),
            ]
        );
    }

    #[test]
    fn inject_failure_transitions_cleanly_to_idle_with_error() {
        let mut sm = SessionMachine::new(Duration::from_millis(200));
        sm.handle(AppEvent::ToggleHotkey);
        sm.handle(AppEvent::RecordingStopped {
            duration: Duration::from_secs(1),
        });
        sm.handle(AppEvent::TranscriptReady {
            cleaned_text: "测试".into(),
            polish_enabled: false,
        });
        assert!(matches!(sm.phase(), AppPhase::Injecting { .. }));

        let e = sm.handle(AppEvent::InjectFailed {
            error: "clipboard tampered".into(),
        });
        assert_eq!(sm.phase(), &AppPhase::Idle);
        assert_eq!(
            e,
            vec![
                AppEffect::PlayCue(AudioCue::Error),
                AppEffect::ShowHudError("clipboard tampered".into()),
            ]
        );
    }

    #[test]
    fn short_accidental_tap_discards_audio() {
        let mut sm = SessionMachine::new(Duration::from_millis(250));
        sm.handle(AppEvent::ToggleHotkey);
        let e = sm.handle(AppEvent::RecordingStopped {
            duration: Duration::from_millis(80),
        });
        assert_eq!(sm.phase(), &AppPhase::Idle);
        assert_eq!(
            e,
            vec![AppEffect::PlayCue(AudioCue::Cancel), AppEffect::HideHud]
        );
    }

    #[test]
    fn capture_error_returns_cleanly_to_idle() {
        let mut sm = SessionMachine::new(Duration::from_millis(200));
        sm.handle(AppEvent::ToggleHotkey);
        let e = sm.handle(AppEvent::CaptureError {
            error: "mic unplugged".into(),
        });
        assert_eq!(sm.phase(), &AppPhase::Idle);
        assert!(e.contains(&AppEffect::StopCaptureDiscard));
        assert!(e.contains(&AppEffect::ShowHudError("mic unplugged".into())));
    }

    #[test]
    fn polish_failure_and_empty_response_both_fall_back_to_raw_transcript() {
        let mut sm = SessionMachine::new(Duration::from_millis(200));
        sm.handle(AppEvent::ToggleHotkey);
        sm.handle(AppEvent::RecordingStopped {
            duration: Duration::from_secs(2),
        });
        let e1 = sm.handle(AppEvent::TranscriptReady {
            cleaned_text: "测试原始转写".into(),
            polish_enabled: true,
        });
        assert!(matches!(sm.phase(), AppPhase::Polishing { .. }));
        assert!(e1.contains(&AppEffect::RunPolish("测试原始转写".into())));

        let e2 = sm.handle(AppEvent::PolishFailed {
            error: "timeout".into(),
        });
        assert!(matches!(sm.phase(), AppPhase::Injecting { .. }));
        assert_eq!(e2, vec![AppEffect::InjectText("测试原始转写".into())]);
        sm.handle(AppEvent::InjectSucceeded);
        assert_eq!(sm.phase(), &AppPhase::Idle);

        // Empty polish response must also preserve raw_text.
        sm.handle(AppEvent::ToggleHotkey);
        sm.handle(AppEvent::RecordingStopped {
            duration: Duration::from_secs(2),
        });
        sm.handle(AppEvent::TranscriptReady {
            cleaned_text: "不能丢的原文".into(),
            polish_enabled: true,
        });
        let e3 = sm.handle(AppEvent::PolishReady { text: "   ".into() });
        assert!(matches!(sm.phase(), AppPhase::Injecting { .. }));
        assert_eq!(e3, vec![AppEffect::InjectText("不能丢的原文".into())]);
        sm.handle(AppEvent::InjectSucceeded);
        assert_eq!(sm.phase(), &AppPhase::Idle);
    }
}
