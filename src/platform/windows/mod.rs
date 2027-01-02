pub mod audio;
pub mod autostart;
pub mod floating_ball_win;
pub mod hotkey_win;
pub mod hud;
pub mod inject;
pub mod sound;
pub mod tray;

use crate::asr::{AsrManager, AsrRequest};
use crate::audio_util::AudioClip;
use crate::config::{
    load_or_init, resolve_hotwords_path, save_config, AppConfig, GeneralConfig, Language,
};
use crate::config_ui;
use crate::floating_ball::BallVisualPhase;
use crate::hotkey::HotkeyAction;
use crate::polish::polish_text;
use crate::postprocess::HotwordReplacer;
use crate::state::{AppEffect, AppEvent, AppPhase, SessionMachine};
use audio::AudioService;
use floating_ball_win::{
    FloatingBallWindow, WM_APP_BALL_MOVED, WM_APP_BALL_RIGHT_CLICK, WM_APP_BALL_TOGGLE,
};
use hotkey_win::GlobalHotkeyHook;
use hud::HudWindow;
use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};
use tray::{TrayCommand, TrayController, TrayIconState, WM_TRAY_CALLBACK};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
use windows::Win32::System::Console::{
    AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, IsWindow, KillTimer, MessageBoxW,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
    SetTimer, TranslateMessage, MB_ICONERROR, MB_OK, MSG, WINDOW_EX_STYLE, WM_APP, WM_INPUT,
    WM_LBUTTONUP, WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_OVERLAPPED,
};

pub const ALREADY_RUNNING_MARKER: &str = "rime-voice 已在运行中";

const CONTROLLER_CLASS_NAME: &str = "RimeVoiceDaemonControllerClass";
const WM_APP_WAKE: u32 = WM_APP + 1;
const WM_APP_SHOW_READY: u32 = WM_APP + 2;
const WM_APP_RELOAD_CONFIG: u32 = WM_APP + 3;
const RECORDING_TICK_TIMER_ID: usize = 2001;
const TRAY_RETRY_TIMER_ID: usize = 2002;
const TRAY_RETRY_MAX_ATTEMPTS: u8 = 20;

static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

enum WorkerJob {
    Transcribe {
        cfg: AppConfig,
        config_path: PathBuf,
        replacer: HotwordReplacer,
        clip: AudioClip,
    },
    Polish {
        cfg: AppConfig,
        raw_text: String,
        hotwords: Vec<String>,
    },
    Inject {
        text: String,
        general_cfg: GeneralConfig,
        expected_target: Option<inject::TargetWindowSnapshot>,
        diag_dir: Option<PathBuf>,
    },
    SaveBallPosition {
        config_path: PathBuf,
        x: i32,
        y: i32,
    },
    Shutdown,
}

enum UiNotice {
    Hotkey(HotkeyAction),
    CaptureStopped(Option<(AudioClip, Duration)>),
    CaptureError(String),
    TranscriptReady {
        cleaned_text: String,
        polish_enabled: bool,
    },
    TranscriptFailed(String),
    PolishReady(String),
    PolishFailed(String),
    InjectSucceeded,
    InjectFailed(String),
}

enum DeferredShellAction {
    OpenUrl(String),
    OpenPath(PathBuf),
}

struct DaemonController {
    hwnd: HWND,
    config_path: PathBuf,
    cfg: AppConfig,
    replacer: HotwordReplacer,
    machine: SessionMachine,
    is_recording_flag: Arc<AtomicBool>,
    live_level_bits: Arc<AtomicU32>,
    recording_started_at: Option<Instant>,
    stopping_capture: bool,
    pending_target: Option<inject::TargetWindowSnapshot>,
    audio_service: AudioService,
    asr_manager: Arc<AsrManager>,
    hud: HudWindow,
    floating_ball: FloatingBallWindow,
    tray: TrayController,
    tray_retry_remaining: u8,
    paused: bool,
    config_wizard_url: Option<String>,
    ui_tx: mpsc::Sender<UiNotice>,
    rx: mpsc::Receiver<UiNotice>,
    worker_tx: mpsc::Sender<WorkerJob>,
}

thread_local! {
    static DAEMON: RefCell<Option<DaemonController>> = const { RefCell::new(None) };
    static MENU_OPEN: RefCell<bool> = const { RefCell::new(false) };
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn post_wake(hwnd_raw: isize, tx: &mpsc::Sender<UiNotice>, notice: UiNotice) {
    let _ = tx.send(notice);
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd_raw as *mut _)),
            WM_APP_WAKE,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

/// Attaches to the parent console when running CLI subcommands from a `windows_subsystem = "windows"`
/// build, without interfering with redirected stdout pipes (such as WSL or ProcessStartInfo).
pub fn attach_parent_console_if_needed() {
    unsafe {
        // In windows-0.61, GetStdHandle returns Err when the handle is NULL (typical for GUI apps
        // launched directly in cmd.exe / PowerShell without redirection).
        let needs_attach = match GetStdHandle(STD_OUTPUT_HANDLE) {
            Ok(stdout) => GetFileType(stdout) == FILE_TYPE_UNKNOWN,
            Err(_) => true,
        };
        if needs_attach {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

pub fn show_error_dialog(title: &str, msg: &str) {
    // Do not pop up an error box when a second instance simply woke the running daemon's HUD.
    if msg.contains(ALREADY_RUNNING_MARKER) {
        return;
    }
    let wide_title = to_wide(title);
    let wide_msg = to_wide(msg);
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(wide_msg.as_ptr()),
            PCWSTR(wide_title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

pub fn notify_running_daemon_reload() {
    let class_name = to_wide(CONTROLLER_CLASS_NAME);
    unsafe {
        if let Ok(existing) = FindWindowW(PCWSTR(class_name.as_ptr()), PCWSTR::null()) {
            let _ = PostMessageW(Some(existing), WM_APP_RELOAD_CONFIG, WPARAM(0), LPARAM(0));
        }
    }
}

struct SingleInstanceGuard {
    handle: HANDLE,
}

impl SingleInstanceGuard {
    fn acquire() -> Result<Self, String> {
        let name = to_wide("Local\\RimeVoiceSingleInstanceMutex");
        unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr()))
                .map_err(|e| format!("创建单实例互斥锁失败: {e}"))?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                let class_name = to_wide(CONTROLLER_CLASS_NAME);
                if let Ok(existing) = FindWindowW(PCWSTR(class_name.as_ptr()), PCWSTR::null()) {
                    let _ = PostMessageW(Some(existing), WM_APP_SHOW_READY, WPARAM(0), LPARAM(0));
                }
                return Err("rime-voice 已在运行中（请查看右下角系统托盘图标）。".to_string());
            }
            Ok(Self { handle })
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

pub fn run_daemon(config_path: PathBuf) -> Result<(), String> {
    let single_instance = SingleInstanceGuard::acquire()?;
    let cfg = load_or_init(&config_path)?;
    let hw_path = resolve_hotwords_path(&cfg, &config_path);
    let (replacer, initial_hw_err) = match HotwordReplacer::load_file(&hw_path) {
        Ok(r) => (r, None),
        Err(err) => (HotwordReplacer::default(), Some(err)),
    };

    let class_name = to_wide(CONTROLLER_CLASS_NAME);
    let tb_msg_name = to_wide("TaskbarCreated");
    let tb_msg = unsafe { RegisterWindowMessageW(PCWSTR(tb_msg_name.as_ptr())) };
    TASKBAR_CREATED_MSG.store(tb_msg, Ordering::Relaxed);

    let hinstance =
        unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW 失败: {e}"))?;
    let wc = WNDCLASSW {
        lpfnWndProc: Some(daemon_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    // Use a hidden top-level WS_OVERLAPPED window (not HWND_MESSAGE) so it receives
    // Explorer's TaskbarCreated broadcast and can be discovered via FindWindowW.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .map_err(|e| format!("创建隐藏消息窗口失败: {e}"))?
    };

    let (ui_tx, ui_rx) = mpsc::channel::<UiNotice>();
    let (worker_tx, worker_rx) = mpsc::channel::<WorkerJob>();
    let hwnd_raw = hwnd.0 as isize;

    // Share a single AsrManager between worker and config wizard so testing never duplicates ~300MB RAM.
    let shared_asr = Arc::new(AsrManager::new());
    let worker_asr = Arc::clone(&shared_asr);
    let worker_tx_ui = ui_tx.clone();
    let _worker_handle = thread::spawn(move || {
        while let Ok(job) = worker_rx.recv() {
            match job {
                WorkerJob::Transcribe {
                    cfg,
                    config_path,
                    replacer,
                    clip,
                } => {
                    if clip.samples.is_empty() {
                        post_wake(
                            hwnd_raw,
                            &worker_tx_ui,
                            UiNotice::TranscriptReady {
                                cleaned_text: String::new(),
                                polish_enabled: false,
                            },
                        );
                        continue;
                    }
                    let req = AsrRequest {
                        audio: clip,
                        language: cfg.general.language,
                        hotwords: replacer.prompt_hints(40),
                    };
                    match worker_asr.transcribe(&cfg, &config_path, None, &req) {
                        Ok(res) => {
                            let cleaned = replacer.apply(&res.text);
                            post_wake(
                                hwnd_raw,
                                &worker_tx_ui,
                                UiNotice::TranscriptReady {
                                    cleaned_text: cleaned,
                                    polish_enabled: cfg.polish.enabled,
                                },
                            );
                        }
                        Err(err) => {
                            post_wake(hwnd_raw, &worker_tx_ui, UiNotice::TranscriptFailed(err));
                        }
                    }
                }
                WorkerJob::Polish {
                    cfg,
                    raw_text,
                    hotwords,
                } => match polish_text(&cfg.polish, &raw_text, cfg.general.language, &hotwords) {
                    Ok(polished) => {
                        post_wake(hwnd_raw, &worker_tx_ui, UiNotice::PolishReady(polished))
                    }
                    Err(err) => post_wake(hwnd_raw, &worker_tx_ui, UiNotice::PolishFailed(err)),
                },
                WorkerJob::Inject {
                    text,
                    general_cfg,
                    expected_target,
                    diag_dir,
                } => match inject::inject_text(
                    &text,
                    &general_cfg,
                    expected_target,
                    diag_dir.as_deref(),
                ) {
                    Ok(()) => post_wake(hwnd_raw, &worker_tx_ui, UiNotice::InjectSucceeded),
                    Err(err) => post_wake(hwnd_raw, &worker_tx_ui, UiNotice::InjectFailed(err)),
                },
                WorkerJob::SaveBallPosition { config_path, x, y } => {
                    if let Ok(mut latest) = load_or_init(&config_path) {
                        latest.ui.floating_ball_x = Some(x);
                        latest.ui.floating_ball_y = Some(y);
                        let _ = save_config(&config_path, &latest);
                    }
                }
                WorkerJob::Shutdown => break,
            }
        }
    });

    let hud = HudWindow::create(cfg.ui.show_hud)?;
    let floating_ball = FloatingBallWindow::create(
        hwnd,
        cfg.ui.show_floating_ball,
        cfg.ui.floating_ball_x.zip(cfg.ui.floating_ball_y),
    )?;
    let tray = TrayController::install(hwnd, cfg.hotkey.trigger.display_zh())?;
    if let Some(hw_err) = initial_hw_err {
        hud.show_error(&hw_err);
    } else {
        hud.show_ready(
            cfg.hotkey.trigger.display_zh(),
            cfg.asr.active_backend.short_label(),
            false,
        );
    }
    tray.show_startup_balloon(
        "rime-voice 已就绪",
        &format!(
            "按 {} 开始/停止语音输入，右键右下角麦克风托盘图标打开「图形配置向导」（Win11 可能折在 ^ 区域内）。",
            cfg.hotkey.trigger.display_zh()
        ),
    );
    let tray_retry_remaining = if tray.is_installed() {
        0
    } else {
        unsafe {
            let _ = SetTimer(Some(hwnd), TRAY_RETRY_TIMER_ID, 1000, None);
        }
        TRAY_RETRY_MAX_ATTEMPTS
    };
    let machine = SessionMachine::new(Duration::from_millis(cfg.audio.min_duration_ms));
    let audio_service = AudioService::spawn();
    let is_recording_flag = Arc::new(AtomicBool::new(false));

    // Install WH_KEYBOARD_LL + RawInput LAST — right before entering GetMessageW — so the UI
    // thread begins pumping messages immediately and never triggers Windows' LowLevelHooksTimeout.
    let hook_tx = ui_tx.clone();
    let hook = GlobalHotkeyHook::install(
        hwnd,
        &cfg.hotkey,
        Arc::clone(&is_recording_flag),
        move |action| {
            post_wake(hwnd_raw, &hook_tx, UiNotice::Hotkey(action));
        },
    )?;

    DAEMON.with(|slot| {
        *slot.borrow_mut() = Some(DaemonController {
            hwnd,
            config_path,
            cfg,
            replacer,
            machine,
            is_recording_flag,
            live_level_bits: Arc::new(AtomicU32::new(0)),
            recording_started_at: None,
            stopping_capture: false,
            pending_target: None,
            audio_service,
            asr_manager: shared_asr,
            hud,
            floating_ball,
            tray,
            tray_retry_remaining,
            paused: false,
            config_wizard_url: None,
            ui_tx,
            rx: ui_rx,
            worker_tx: worker_tx.clone(),
        });
    });

    // Standard Win32 message loop drives WH_KEYBOARD_LL, Tray, HUD, and timers.
    // Check `.0 > 0` so GetMessageW error (-1) terminates cleanly rather than spinning.
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Critical teardown ordering:
    // 1. Unhook WH_KEYBOARD_LL FIRST so global keyboard input never stalls during shutdown.
    drop(hook);
    // 2. Take DaemonController out of RefCell BEFORE dropping it (avoids reentrant borrow panic
    //    if DestroyWindow / Shell_NotifyIconW dispatches messages during Drop).
    let controller = DAEMON.with(|slot| slot.borrow_mut().take());
    if let Some(ctrl) = controller {
        ctrl.audio_service.shutdown();
        drop(ctrl);
    }
    let _ = worker_tx.send(WorkerJob::Shutdown);
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    // 3. Release single-instance mutex immediately so user can relaunch without waiting on
    //    any in-flight network request on the detached worker thread.
    drop(single_instance);
    Ok(())
}

impl DaemonController {
    fn drain_notices(&mut self) {
        let notices: Vec<UiNotice> = self.rx.try_iter().collect();
        for notice in notices {
            match notice {
                UiNotice::Hotkey(HotkeyAction::ToggleRecording) => {
                    self.dispatch_event(AppEvent::ToggleHotkey);
                }
                UiNotice::Hotkey(HotkeyAction::CancelRecording) => {
                    self.dispatch_event(AppEvent::CancelHotkey);
                }
                UiNotice::CaptureStopped(captured) => {
                    self.stopping_capture = false;
                    self.recording_started_at = None;
                    match captured {
                        Some((clip, duration)) => {
                            let follow_effects =
                                self.machine.handle(AppEvent::RecordingStopped { duration });
                            let entered_transcribing =
                                matches!(self.machine.phase(), AppPhase::Transcribing);
                            self.sync_phase_indicators();
                            for fe in follow_effects {
                                self.execute_effect(fe);
                            }
                            if entered_transcribing {
                                let _ = self.worker_tx.send(WorkerJob::Transcribe {
                                    cfg: self.cfg.clone(),
                                    config_path: self.config_path.clone(),
                                    replacer: self.replacer.clone(),
                                    clip,
                                });
                            }
                        }
                        None => {
                            self.dispatch_event(AppEvent::CaptureError {
                                error: "录音设备未返回有效音频".to_string(),
                            });
                        }
                    }
                }
                UiNotice::CaptureError(error) => {
                    self.stopping_capture = false;
                    self.recording_started_at = None;
                    self.dispatch_event(AppEvent::CaptureError { error });
                }
                UiNotice::TranscriptReady {
                    cleaned_text,
                    polish_enabled,
                } => {
                    self.dispatch_event(AppEvent::TranscriptReady {
                        cleaned_text,
                        polish_enabled,
                    });
                }
                UiNotice::TranscriptFailed(error) => {
                    self.dispatch_event(AppEvent::TranscriptFailed { error });
                }
                UiNotice::PolishReady(text) => {
                    self.dispatch_event(AppEvent::PolishReady { text });
                }
                UiNotice::PolishFailed(error) => {
                    self.dispatch_event(AppEvent::PolishFailed { error });
                }
                UiNotice::InjectSucceeded => {
                    self.pending_target = None;
                    self.dispatch_event(AppEvent::InjectSucceeded);
                }
                UiNotice::InjectFailed(error) => {
                    self.pending_target = None;
                    self.dispatch_event(AppEvent::InjectFailed { error });
                }
            }
        }
    }

    fn on_recording_tick(&mut self) {
        if self.stopping_capture {
            return;
        }
        if let Some(started_at) = self.recording_started_at {
            let elapsed = started_at.elapsed();
            let max_sec = self.cfg.audio.max_duration_sec.max(5);
            if elapsed >= Duration::from_secs(max_sec) {
                self.dispatch_event(AppEvent::MaxDurationReached);
                return;
            }
            let level = f32::from_bits(self.live_level_bits.load(Ordering::Relaxed));
            self.hud.show_recording(
                elapsed.as_secs(),
                self.cfg.general.language.short_label(),
                self.cfg.hotkey.trigger.display_zh(),
                level,
            );
            self.floating_ball.set_recording_level(level);
        }
    }

    fn dispatch_event(&mut self, event: AppEvent) {
        let effects = self.machine.handle(event);
        self.sync_phase_indicators();
        for eff in effects {
            self.execute_effect(eff);
        }
        self.sync_phase_indicators();
    }

    fn execute_effect(&mut self, effect: AppEffect) {
        match effect {
            AppEffect::PlayCue(cue) => {
                sound::play_cue(cue, self.cfg.ui.play_sound);
            }
            AppEffect::StartCapture => {
                let level_bits = Arc::clone(&self.live_level_bits);
                level_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
                let on_level = Arc::new(move |lv: f32| {
                    level_bits.store(lv.to_bits(), Ordering::Relaxed);
                });
                let err_tx = self.ui_tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                let on_error = Arc::new(move |err: String| {
                    post_wake(hwnd_raw, &err_tx, UiNotice::CaptureError(err));
                });
                self.stopping_capture = false;
                self.recording_started_at = Some(Instant::now());
                self.pending_target = inject::capture_foreground_target();
                self.audio_service
                    .start(self.cfg.audio.input_device.clone(), on_level, on_error);
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), RECORDING_TICK_TIMER_ID, 60, None);
                }
            }
            AppEffect::StopCaptureAndSubmit => {
                if self.stopping_capture {
                    return;
                }
                self.stopping_capture = true;
                if self.pending_target.is_none() {
                    self.pending_target = inject::capture_foreground_target();
                }
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), RECORDING_TICK_TIMER_ID);
                }
                let tx = self.ui_tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                self.audio_service.stop_and_deliver(move |captured| {
                    post_wake(hwnd_raw, &tx, UiNotice::CaptureStopped(captured));
                });
            }
            AppEffect::StopCaptureDiscard => {
                self.stopping_capture = false;
                self.recording_started_at = None;
                self.pending_target = None;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), RECORDING_TICK_TIMER_ID);
                }
                self.audio_service.discard();
            }
            AppEffect::RunPolish(raw_text) => {
                let _ = self.worker_tx.send(WorkerJob::Polish {
                    cfg: self.cfg.clone(),
                    raw_text,
                    hotwords: self.replacer.prompt_hints(40),
                });
            }
            AppEffect::InjectText(text) => {
                let diag_dir = self
                    .config_path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(PathBuf::from);
                let _ = self.worker_tx.send(WorkerJob::Inject {
                    text,
                    general_cfg: self.cfg.general.clone(),
                    expected_target: self.pending_target,
                    diag_dir,
                });
            }
            AppEffect::ShowHudRecording => {
                self.hud.show_recording(
                    0,
                    self.cfg.general.language.short_label(),
                    self.cfg.hotkey.trigger.display_zh(),
                    0.0,
                );
            }
            AppEffect::ShowHudTranscribing => {
                self.hud
                    .show_transcribing(self.cfg.asr.active_backend.short_label());
            }
            AppEffect::ShowHudPolishing => {
                self.hud.show_polishing();
            }
            AppEffect::ShowHudDone(preview) => {
                self.hud.show_done(&preview);
            }
            AppEffect::ShowHudEmpty => {
                self.hud.show_empty();
            }
            AppEffect::ShowHudError(err) => {
                self.hud.show_error(&err);
            }
            AppEffect::HideHud => {
                self.hud.hide();
            }
        }
    }

    fn show_already_running_toast(&self) {
        self.hud.show_ready(
            self.cfg.hotkey.trigger.display_zh(),
            self.cfg.asr.active_backend.short_label(),
            true,
        );
    }

    fn reinstall_tray_icon(&mut self) {
        let (icon_state, tip) = self.current_tray_state();
        if self.tray.reinstall(icon_state, &tip) && self.tray_retry_remaining > 0 {
            self.tray_retry_remaining = 0;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TRAY_RETRY_TIMER_ID);
            }
        }
    }

    fn on_tray_retry_tick(&mut self) {
        if self.tray.is_installed() || self.tray_retry_remaining == 0 {
            self.tray_retry_remaining = 0;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TRAY_RETRY_TIMER_ID);
            }
            return;
        }
        self.tray_retry_remaining -= 1;
        let (icon_state, tip) = self.current_tray_state();
        if self.tray.reinstall(icon_state, &tip) || self.tray_retry_remaining == 0 {
            self.tray_retry_remaining = 0;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TRAY_RETRY_TIMER_ID);
            }
        }
    }

    fn current_tray_state(&self) -> (TrayIconState, String) {
        match self.machine.phase() {
            AppPhase::Idle if self.paused => (
                TrayIconState::Idle,
                "rime-voice 已暂停热键监听（右键托盘恢复）".to_string(),
            ),
            AppPhase::Idle => (
                TrayIconState::Idle,
                format!(
                    "rime-voice 就绪 [{} | {}]（{} 开关）",
                    self.cfg.asr.active_backend.short_label(),
                    self.cfg.general.language.short_label(),
                    self.cfg.hotkey.trigger.display_zh()
                ),
            ),
            AppPhase::Recording => (
                TrayIconState::Recording,
                format!(
                    "rime-voice 录音中…（{} 结束）",
                    self.cfg.hotkey.trigger.display_zh()
                ),
            ),
            AppPhase::Transcribing => (TrayIconState::Busy, "rime-voice 正在识别…".to_string()),
            AppPhase::Polishing { .. } => (TrayIconState::Busy, "rime-voice 正在润色…".to_string()),
            AppPhase::Injecting { .. } => (TrayIconState::Busy, "rime-voice 正在上屏…".to_string()),
        }
    }

    fn sync_phase_indicators(&self) {
        self.is_recording_flag
            .store(self.machine.is_recording(), Ordering::Relaxed);
        let ball_phase = match self.machine.phase() {
            AppPhase::Idle => BallVisualPhase::Idle,
            AppPhase::Recording => BallVisualPhase::Recording,
            AppPhase::Transcribing | AppPhase::Polishing { .. } | AppPhase::Injecting { .. } => {
                BallVisualPhase::Busy
            }
        };
        self.floating_ball.set_phase(ball_phase);
        let (icon_state, tip) = self.current_tray_state();
        self.tray.set_state(icon_state, &tip);
    }

    fn apply_config(&mut self, new_cfg: AppConfig) -> Option<String> {
        let hw_path = resolve_hotwords_path(&new_cfg, &self.config_path);
        let hw_err = match HotwordReplacer::load_file(&hw_path) {
            Ok(r) => {
                self.replacer = r;
                None
            }
            Err(e) => Some(e),
        };
        GlobalHotkeyHook::update_config(&new_cfg.hotkey);
        self.machine
            .set_min_record_duration(Duration::from_millis(new_cfg.audio.min_duration_ms));
        self.hud.set_enabled(new_cfg.ui.show_hud);
        self.floating_ball.set_enabled(
            new_cfg.ui.show_floating_ball,
            new_cfg.ui.floating_ball_x.zip(new_cfg.ui.floating_ball_y),
        );
        self.cfg = new_cfg;
        self.sync_phase_indicators();
        hw_err
    }

    fn reload_from_disk(&mut self, toast: &str) {
        match load_or_init(&self.config_path) {
            Ok(new_cfg) => {
                if let Some(err) = self.apply_config(new_cfg) {
                    self.hud.show_error(&err);
                } else {
                    self.hud.show_done(toast);
                }
            }
            Err(err) => {
                self.hud.show_error(&err);
            }
        }
    }

    fn ensure_config_wizard_url(&mut self) -> Result<String, String> {
        if let Some(url) = &self.config_wizard_url {
            return Ok(url.clone());
        }
        let hwnd_raw = self.hwnd.0 as isize;
        let on_saved = Arc::new(move || unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd_raw as *mut _)),
                WM_APP_RELOAD_CONFIG,
                WPARAM(0),
                LPARAM(0),
            );
        });
        let handle = config_ui::spawn_config_server(
            self.config_path.clone(),
            Arc::clone(&self.asr_manager),
            on_saved,
        )?;
        self.config_wizard_url = Some(handle.url.clone());
        Ok(handle.url)
    }

    /// Merges a single tray-toggle change on top of the latest on-disk config.toml
    /// so manual edits to other fields are never silently overwritten, and syncs
    /// all live runtime state (hotkey, replacer, HUD, min duration) with the saved config.
    fn mutate_and_save_config(&mut self, mutate: impl FnOnce(&mut AppConfig)) {
        let mut latest = match load_or_init(&self.config_path) {
            Ok(cfg) => cfg,
            Err(err) => {
                self.hud
                    .show_error(&format!("配置文件存在错误，未覆盖保存：{err}"));
                return;
            }
        };
        mutate(&mut latest);
        if let Err(err) = save_config(&self.config_path, &latest) {
            self.hud.show_error(&err);
            return;
        }
        if let Some(hw_err) = self.apply_config(latest) {
            self.hud.show_error(&hw_err);
        }
    }

    fn phase_label(&self) -> &'static str {
        match self.machine.phase() {
            AppPhase::Idle if self.paused => "已暂停",
            AppPhase::Idle => "就绪",
            AppPhase::Recording => "录音中",
            AppPhase::Transcribing => "识别中",
            AppPhase::Polishing { .. } => "润色中",
            AppPhase::Injecting { .. } => "上屏中",
        }
    }

    /// Applies the selected tray command and returns any deferred `ShellExecuteW` action
    /// to execute AFTER the `DAEMON` `RefCell` borrow has been released.
    fn apply_tray_command(
        &mut self,
        cmd: TrayCommand,
        autostart_on: bool,
    ) -> Option<DeferredShellAction> {
        match cmd {
            TrayCommand::SelectBackend(kind) => {
                self.mutate_and_save_config(|c| c.asr.active_backend = kind);
            }
            TrayCommand::SelectLanguage(lang) => {
                self.mutate_and_save_config(|c| c.general.language = lang);
            }
            TrayCommand::TogglePolish => {
                let next = !self.cfg.polish.enabled;
                self.mutate_and_save_config(|c| c.polish.enabled = next);
            }
            TrayCommand::ToggleHud => {
                let next = !self.cfg.ui.show_hud;
                self.mutate_and_save_config(|c| c.ui.show_hud = next);
            }
            TrayCommand::ToggleFloatingBall => {
                let next = !self.cfg.ui.show_floating_ball;
                self.mutate_and_save_config(|c| c.ui.show_floating_ball = next);
            }
            TrayCommand::ToggleSound => {
                let next = !self.cfg.ui.play_sound;
                self.mutate_and_save_config(|c| c.ui.play_sound = next);
            }
            TrayCommand::ToggleAutostart => {
                let target = !autostart_on;
                if let Err(err) = autostart::set_enabled(target) {
                    self.hud.show_error(&err);
                }
            }
            TrayCommand::TogglePause => {
                self.paused = !self.paused;
                GlobalHotkeyHook::set_paused(self.paused);
                if self.paused && self.machine.is_recording() {
                    self.dispatch_event(AppEvent::CancelHotkey);
                }
                self.sync_phase_indicators();
                if self.paused {
                    self.hud.show_done("已暂停热键监听");
                } else {
                    self.hud.show_done("已恢复热键监听");
                }
            }
            TrayCommand::OpenWizard => match self.ensure_config_wizard_url() {
                Ok(url) => return Some(DeferredShellAction::OpenUrl(url)),
                Err(err) => self.hud.show_error(&err),
            },
            TrayCommand::OpenConfig => {
                return Some(DeferredShellAction::OpenPath(self.config_path.clone()));
            }
            TrayCommand::OpenHotwords => {
                let path = resolve_hotwords_path(&self.cfg, &self.config_path);
                return Some(DeferredShellAction::OpenPath(path));
            }
            TrayCommand::ReloadConfig => {
                self.reload_from_disk("已重新加载配置与热词");
            }
            TrayCommand::Exit => unsafe {
                PostQuitMessage(0);
            },
        }
        None
    }
}

fn run_tray_menu_reentrancy_safe() {
    // Prevent opening two nested tray menus simultaneously.
    let already_open = MENU_OPEN.with(|m| {
        let mut flag = m.borrow_mut();
        if *flag {
            true
        } else {
            *flag = true;
            false
        }
    });
    if already_open {
        return;
    }

    // Capture the user's active external window BEFORE TrackPopupMenu calls
    // SetForegroundWindow(daemon_hwnd), so dismissing the menu or toggling an inline option
    // restores focus back to the editor (preventing subsequent floating-ball clicks from
    // injecting text into our hidden daemon window).
    let prev_external_fg = unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            None
        } else {
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            (pid != 0 && pid != std::process::id()).then_some(fg)
        }
    };

    // 1. Briefly borrow DAEMON only to snapshot menu inputs, then release the borrow
    //    BEFORE calling TrackPopupMenu (which runs a nested Win32 modal message loop).
    let snapshot = DAEMON.with(|slot| {
        slot.try_borrow().ok().and_then(|guard| {
            guard
                .as_ref()
                .map(|c| (c.hwnd, c.cfg.clone(), c.paused, c.phase_label()))
        })
    });
    let daemon_hwnd = snapshot.as_ref().map(|s| s.0);
    let autostart_on = autostart::is_enabled();

    let chosen = snapshot.and_then(|(hwnd, cfg, paused, phase_label)| {
        tray::show_context_menu_detached(hwnd, &cfg, autostart_on, paused, phase_label)
    });

    MENU_OPEN.with(|m| {
        *m.borrow_mut() = false;
    });

    // 2. Re-borrow briefly to apply state mutation, returning any ShellExecuteW action
    //    to run completely outside the RefCell borrow.
    let deferred = chosen.and_then(|cmd| {
        DAEMON.with(|slot| {
            slot.try_borrow_mut().ok().and_then(|mut guard| {
                guard
                    .as_mut()
                    .and_then(|c| c.apply_tray_command(cmd, autostart_on))
            })
        })
    });

    if let Some(action) = deferred {
        match action {
            DeferredShellAction::OpenUrl(url) => tray::open_url_in_browser(&url),
            DeferredShellAction::OpenPath(path) => tray::open_path_in_shell(&path),
        }
    } else if !matches!(chosen, Some(TrayCommand::Exit)) {
        if let (Some(prev), Some(dhwnd)) = (prev_external_fg, daemon_hwnd) {
            unsafe {
                if GetForegroundWindow() == dhwnd && IsWindow(Some(prev)).as_bool() {
                    let _ = SetForegroundWindow(prev);
                }
            }
        }
    }
}

unsafe extern "system" fn daemon_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_INPUT => {
            hotkey_win::handle_raw_input(lparam);
            // MSDN: always forward WM_INPUT to DefWindowProcW for system cleanup.
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_APP_WAKE => {
            DAEMON.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(ctrl) = guard.as_mut() {
                        ctrl.drain_notices();
                    }
                }
            });
            LRESULT(0)
        }
        WM_APP_SHOW_READY => {
            DAEMON.with(|slot| {
                if let Ok(guard) = slot.try_borrow() {
                    if let Some(ctrl) = guard.as_ref() {
                        ctrl.show_already_running_toast();
                    }
                }
            });
            LRESULT(0)
        }
        WM_APP_RELOAD_CONFIG => {
            DAEMON.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(ctrl) = guard.as_mut() {
                        ctrl.reload_from_disk("配置已保存并热重载");
                    }
                }
            });
            LRESULT(0)
        }
        WM_APP_BALL_TOGGLE => {
            DAEMON.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(ctrl) = guard.as_mut() {
                        ctrl.dispatch_event(AppEvent::ToggleHotkey);
                    }
                }
            });
            LRESULT(0)
        }
        WM_APP_BALL_RIGHT_CLICK => {
            let canceled = DAEMON.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(ctrl) = guard.as_mut() {
                        if ctrl.machine.is_recording() {
                            ctrl.dispatch_event(AppEvent::CancelHotkey);
                            return true;
                        }
                    }
                }
                false
            });
            if !canceled {
                run_tray_menu_reentrancy_safe();
            }
            LRESULT(0)
        }
        WM_APP_BALL_MOVED => {
            let x = (wparam.0 as u32) as i32;
            let y = (lparam.0 as u32) as i32;
            // Persist coordinates off the WH_KEYBOARD_LL UI thread so dragging never stalls
            // keyboard hooks or resets TapDetector / hotwords.
            DAEMON.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(ctrl) = guard.as_mut() {
                        ctrl.cfg.ui.floating_ball_x = Some(x);
                        ctrl.cfg.ui.floating_ball_y = Some(y);
                        let _ = ctrl.worker_tx.send(WorkerJob::SaveBallPosition {
                            config_path: ctrl.config_path.clone(),
                            x,
                            y,
                        });
                    }
                }
            });
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == RECORDING_TICK_TIMER_ID => {
            DAEMON.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(ctrl) = guard.as_mut() {
                        ctrl.on_recording_tick();
                    }
                }
            });
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TRAY_RETRY_TIMER_ID => {
            DAEMON.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(ctrl) = guard.as_mut() {
                        ctrl.on_tray_retry_tick();
                    }
                }
            });
            LRESULT(0)
        }
        WM_TRAY_CALLBACK => {
            let event = lparam.0 as u32;
            if event == WM_RBUTTONUP || event == WM_LBUTTONUP {
                run_tray_menu_reentrancy_safe();
            }
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED_MSG.load(Ordering::Relaxed) => {
            DAEMON.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(ctrl) = guard.as_mut() {
                        ctrl.reinstall_tray_icon();
                    }
                }
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[allow(dead_code)]
fn _assert_lang_copy(_: Language) {}
