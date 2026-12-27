use crate::audio_util::{normalize_to_16k_mono, rms_level, AudioClip};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    host.input_devices()
        .map(|iter| iter.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

fn select_input_device(preferred_substring: &str) -> Result<Device, String> {
    let host = cpal::default_host();
    let pref = preferred_substring.trim().to_ascii_lowercase();
    if !pref.is_empty() {
        if let Ok(devices) = host.input_devices() {
            for dev in devices {
                if let Ok(name) = dev.name() {
                    if name.to_ascii_lowercase().contains(&pref) {
                        return Ok(dev);
                    }
                }
            }
        }
    }
    host.default_input_device()
        .ok_or_else(|| "未检测到可用的 Windows 麦克风输入设备".to_string())
}

struct LiveCapture {
    stream: Stream,
    samples: Arc<Mutex<Vec<f32>>>,
    sample_rate: u32,
    channels: usize,
    started_at: Instant,
}

impl LiveCapture {
    fn start(
        preferred_device: &str,
        on_level: Arc<dyn Fn(f32) + Send + Sync>,
        on_error: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Result<Self, String> {
        let device = select_input_device(preferred_device)?;
        let supported = device
            .default_input_config()
            .map_err(|e| format!("读取默认麦克风格式失败: {e}"))?;

        let sample_rate = supported.sample_rate().0;
        let channels = supported.channels() as usize;
        let sample_format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();

        let samples: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::with_capacity(
            sample_rate as usize * channels * 10,
        )));
        let samples_cb = Arc::clone(&samples);
        let level_cb = Arc::clone(&on_level);
        let err_cb = Arc::clone(&on_error);

        let err_fn = move |err: cpal::StreamError| {
            err_cb(format!("麦克风录音中断：{err}"));
        };

        let stream = match sample_format {
            SampleFormat::F32 => device.build_input_stream(
                &config,
                move |data: &[f32], _| {
                    level_cb(rms_level(data));
                    if let Ok(mut buf) = samples_cb.lock() {
                        buf.extend_from_slice(data);
                    }
                },
                err_fn,
                None,
            ),
            SampleFormat::I16 => device.build_input_stream(
                &config,
                move |data: &[i16], _| {
                    let converted: Vec<f32> = data.iter().map(|&s| s as f32 / 32768.0).collect();
                    level_cb(rms_level(&converted));
                    if let Ok(mut buf) = samples_cb.lock() {
                        buf.extend_from_slice(&converted);
                    }
                },
                err_fn,
                None,
            ),
            SampleFormat::I32 => device.build_input_stream(
                &config,
                move |data: &[i32], _| {
                    let converted: Vec<f32> =
                        data.iter().map(|&s| s as f32 / 2_147_483_648.0).collect();
                    level_cb(rms_level(&converted));
                    if let Ok(mut buf) = samples_cb.lock() {
                        buf.extend_from_slice(&converted);
                    }
                },
                err_fn,
                None,
            ),
            SampleFormat::I64 => device.build_input_stream(
                &config,
                move |data: &[i64], _| {
                    let converted: Vec<f32> = data
                        .iter()
                        .map(|&s| (s as f64 / 9_223_372_036_854_775_808.0) as f32)
                        .collect();
                    level_cb(rms_level(&converted));
                    if let Ok(mut buf) = samples_cb.lock() {
                        buf.extend_from_slice(&converted);
                    }
                },
                err_fn,
                None,
            ),
            SampleFormat::U8 => device.build_input_stream(
                &config,
                move |data: &[u8], _| {
                    let converted: Vec<f32> =
                        data.iter().map(|&s| (s as f32 - 128.0) / 128.0).collect();
                    level_cb(rms_level(&converted));
                    if let Ok(mut buf) = samples_cb.lock() {
                        buf.extend_from_slice(&converted);
                    }
                },
                err_fn,
                None,
            ),
            SampleFormat::U16 => device.build_input_stream(
                &config,
                move |data: &[u16], _| {
                    let converted: Vec<f32> = data
                        .iter()
                        .map(|&s| (s as f32 - 32768.0) / 32768.0)
                        .collect();
                    level_cb(rms_level(&converted));
                    if let Ok(mut buf) = samples_cb.lock() {
                        buf.extend_from_slice(&converted);
                    }
                },
                err_fn,
                None,
            ),
            other => {
                return Err(format!("不支持的麦克风采样格式: {other:?}"));
            }
        }
        .map_err(|e| format!("打开麦克风录音流失败: {e}"))?;

        stream
            .play()
            .map_err(|e| format!("启动麦克风录音失败: {e}"))?;

        Ok(Self {
            stream,
            samples,
            sample_rate,
            channels,
            started_at: Instant::now(),
        })
    }

    fn stop(self) -> (AudioClip, Duration) {
        let elapsed = self.started_at.elapsed();
        let stream = self.stream;
        let _ = catch_unwind(AssertUnwindSafe(move || drop(stream)));
        let raw = self
            .samples
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();
        (
            normalize_to_16k_mono(&raw, self.sample_rate, self.channels),
            elapsed,
        )
    }

    fn discard(self) {
        let stream = self.stream;
        let _ = catch_unwind(AssertUnwindSafe(move || drop(stream)));
    }
}

type StopCallback = Box<dyn FnOnce(Option<(AudioClip, Duration)>) + Send>;

enum AudioCommand {
    Start {
        preferred_device: String,
        on_level: Arc<dyn Fn(f32) + Send + Sync>,
        on_error: Arc<dyn Fn(String) + Send + Sync>,
    },
    StopAndDeliver {
        on_stopped: StopCallback,
    },
    Discard,
    Shutdown,
}

/// Dedicated off-UI-thread WASAPI capture owner.
/// Keeps all `cpal::Stream` creation, teardown (`thread.join()`), and resampling
/// completely off the Win32 `WH_KEYBOARD_LL` UI thread so hooks never stall.
pub struct AudioService {
    tx: mpsc::Sender<AudioCommand>,
}

impl AudioService {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel::<AudioCommand>();
        thread::spawn(move || {
            let mut active: Option<LiveCapture> = None;
            while let Ok(cmd) = rx.recv() {
                match cmd {
                    AudioCommand::Start {
                        preferred_device,
                        on_level,
                        on_error,
                    } => {
                        if let Some(old) = active.take() {
                            old.discard();
                        }
                        match LiveCapture::start(&preferred_device, on_level, Arc::clone(&on_error))
                        {
                            Ok(cap) => {
                                active = Some(cap);
                            }
                            Err(err) => {
                                on_error(err);
                            }
                        }
                    }
                    AudioCommand::StopAndDeliver { on_stopped } => {
                        let out = active.take().map(|cap| cap.stop());
                        on_stopped(out);
                    }
                    AudioCommand::Discard => {
                        if let Some(cap) = active.take() {
                            cap.discard();
                        }
                    }
                    AudioCommand::Shutdown => {
                        if let Some(cap) = active.take() {
                            cap.discard();
                        }
                        break;
                    }
                }
            }
        });
        Self { tx }
    }

    pub fn start(
        &self,
        preferred_device: String,
        on_level: Arc<dyn Fn(f32) + Send + Sync>,
        on_error: Arc<dyn Fn(String) + Send + Sync>,
    ) {
        let _ = self.tx.send(AudioCommand::Start {
            preferred_device,
            on_level,
            on_error,
        });
    }

    pub fn stop_and_deliver(
        &self,
        on_stopped: impl FnOnce(Option<(AudioClip, Duration)>) + Send + 'static,
    ) {
        let _ = self.tx.send(AudioCommand::StopAndDeliver {
            on_stopped: Box::new(on_stopped),
        });
    }

    pub fn discard(&self) {
        let _ = self.tx.send(AudioCommand::Discard);
    }

    pub fn shutdown(&self) {
        let _ = self.tx.send(AudioCommand::Shutdown);
    }
}
