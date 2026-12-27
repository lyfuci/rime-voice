use crate::audio_util::{normalize_to_16k_mono, rms_level, AudioClip};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream};
use std::sync::{Arc, Mutex};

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

pub struct ActiveRecording {
    stream: Stream,
    samples: Arc<Mutex<Vec<f32>>>,
    sample_rate: u32,
    channels: usize,
}

impl ActiveRecording {
    pub fn start(
        preferred_device: &str,
        on_level: Arc<dyn Fn(f32) + Send + Sync>,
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

        let err_fn = |err| {
            eprintln!("[rime-voice] 录音流错误: {err}");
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
        })
    }

    pub fn stop(self) -> AudioClip {
        drop(self.stream);
        let raw = self
            .samples
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        normalize_to_16k_mono(&raw, self.sample_rate, self.channels)
    }

    pub fn discard(self) {
        drop(self.stream);
    }
}
