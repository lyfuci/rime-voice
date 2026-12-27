use std::fs;
use std::path::Path;
use std::time::Duration;

pub const TARGET_SAMPLE_RATE: u32 = 16_000;

#[derive(Debug, Clone)]
pub struct AudioClip {
    pub sample_rate: u32,
    pub samples: Vec<f32>,
}

impl AudioClip {
    pub fn duration(&self) -> Duration {
        if self.sample_rate == 0 || self.samples.is_empty() {
            return Duration::ZERO;
        }
        let secs = self.samples.len() as f64 / self.sample_rate as f64;
        Duration::from_secs_f64(secs)
    }

    pub fn to_wav_pcm16(&self) -> Vec<u8> {
        encode_wav_pcm16(self.sample_rate, &self.samples)
    }
}

pub fn downmix_to_mono(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    let frames = interleaved.len() / channels;
    let mut mono = Vec::with_capacity(frames);
    let inv = 1.0 / channels as f32;
    for frame in interleaved.chunks_exact(channels) {
        let sum: f32 = frame.iter().copied().sum();
        mono.push(sum * inv);
    }
    mono
}

pub fn resample_linear(samples: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if samples.is_empty() || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }
    if src_rate == dst_rate {
        return samples.to_vec();
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let out_len = ((samples.len() as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    let last_idx = samples.len() - 1;
    for i in 0..out_len {
        let src_pos = i as f64 * ratio;
        let idx = (src_pos.floor() as usize).min(last_idx);
        let next = (idx + 1).min(last_idx);
        let frac = (src_pos - idx as f64) as f32;
        let v = samples[idx] * (1.0 - frac) + samples[next] * frac;
        out.push(v);
    }
    out
}

pub fn normalize_to_16k_mono(interleaved: &[f32], src_rate: u32, channels: usize) -> AudioClip {
    let mono = downmix_to_mono(interleaved, channels);
    let resampled = resample_linear(&mono, src_rate, TARGET_SAMPLE_RATE);
    AudioClip {
        sample_rate: TARGET_SAMPLE_RATE,
        samples: resampled,
    }
}

/// Returns a visually friendly loudness meter in `0.0..=1.0`.
pub fn rms_level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mean_sq = samples
        .iter()
        .map(|s| (*s as f64) * (*s as f64))
        .sum::<f64>()
        / samples.len() as f64;
    let rms = mean_sq.sqrt() as f32;
    // Scale speech RMS (~0.02..0.25) smoothly into 0.0..1.0.
    (rms * 4.5).clamp(0.0, 1.0)
}

pub fn encode_wav_pcm16(sample_rate: u32, samples: &[f32]) -> Vec<u8> {
    let num_channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let bytes_per_sample = (bits_per_sample as u32) / 8;
    let byte_rate: u32 = sample_rate
        .saturating_mul(num_channels as u32)
        .saturating_mul(bytes_per_sample);
    let block_align: u16 = num_channels * (bits_per_sample / 8);
    // Clamp sample count so RIFF chunk size (36 + data_bytes) can never overflow u32.
    let max_samples = ((u32::MAX - 36) / 2) as usize;
    let safe_samples = &samples[..samples.len().min(max_samples)];
    let data_bytes: u32 = (safe_samples.len() * 2) as u32;
    let riff_size: u32 = 36 + data_bytes;

    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&num_channels.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&bits_per_sample.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());

    for &s in safe_samples {
        let clamped = s.clamp(-1.0, 1.0);
        let pcm = (clamped * 32767.0).round() as i16;
        buf.extend_from_slice(&pcm.to_le_bytes());
    }
    buf
}

/// Reads standard PCM16 or IEEE-float32 WAV files and normalizes to 16kHz mono `AudioClip`.
pub fn decode_wav_file(path: &Path) -> Result<AudioClip, String> {
    let bytes =
        fs::read(path).map_err(|e| format!("读取 WAV 文件失败 ({}): {e}", path.display()))?;
    decode_wav_bytes(&bytes)
}

pub fn decode_wav_bytes(bytes: &[u8]) -> Result<AudioClip, String> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("不是有效的 RIFF/WAVE 音频文件".to_string());
    }

    let mut pos = 12usize;
    let mut audio_format: Option<u16> = None;
    let mut channels: Option<u16> = None;
    let mut sample_rate: Option<u32> = None;
    let mut bits_per_sample: Option<u16> = None;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= bytes.len() {
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let payload_start = pos + 8;
        let payload_end = payload_start.saturating_add(chunk_size).min(bytes.len());
        let payload = &bytes[payload_start..payload_end];

        if chunk_id == b"fmt " && payload.len() >= 16 {
            audio_format = Some(u16::from_le_bytes(payload[0..2].try_into().unwrap()));
            channels = Some(u16::from_le_bytes(payload[2..4].try_into().unwrap()));
            sample_rate = Some(u32::from_le_bytes(payload[4..8].try_into().unwrap()));
            bits_per_sample = Some(u16::from_le_bytes(payload[14..16].try_into().unwrap()));
        } else if chunk_id == b"data" {
            data_slice = Some(payload);
        }

        // Chunks are 2-byte aligned in RIFF.
        pos = payload_start.saturating_add(chunk_size + (chunk_size % 2));
    }

    let fmt = audio_format.ok_or("WAV 缺少 fmt 块")?;
    let ch = channels.ok_or("WAV 缺少声道信息")? as usize;
    let sr = sample_rate.ok_or("WAV 缺少采样率信息")?;
    let bps = bits_per_sample.ok_or("WAV 缺少位深信息")?;
    let raw = data_slice.ok_or("WAV 缺少 data 块")?;

    let samples: Vec<f32> = match (fmt, bps) {
        (1, 16) => raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c) as f32 / 32768.0)
            .collect(),
        (3, 32) => raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect(),
        _ => {
            return Err(format!(
                "暂仅支持 16-bit PCM 或 32-bit float WAV（收到 format={fmt}, bits={bps}）"
            ));
        }
    };

    Ok(normalize_to_16k_mono(&samples, sr, ch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_pcm16_round_trip() {
        let orig: Vec<f32> = (0..1600).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        let encoded = encode_wav_pcm16(16_000, &orig);
        let decoded = decode_wav_bytes(&encoded).unwrap();
        assert_eq!(decoded.sample_rate, 16_000);
        assert_eq!(decoded.samples.len(), orig.len());
        for (a, b) in orig.iter().zip(decoded.samples.iter()) {
            assert!((a - b).abs() < 0.001);
        }
    }

    #[test]
    fn stereo_48k_normalizes_to_16k_mono() {
        // 0.5s of 48kHz stereo = 24,000 frames = 48,000 samples.
        let mut stereo = Vec::with_capacity(48_000);
        for _ in 0..24_000 {
            stereo.push(0.4);
            stereo.push(0.8);
        }
        let clip = normalize_to_16k_mono(&stereo, 48_000, 2);
        assert_eq!(clip.sample_rate, 16_000);
        assert_eq!(clip.samples.len(), 8_000);
        assert!((clip.samples[100] - 0.6).abs() < 1e-4);
    }

    #[test]
    fn rms_level_clamps_to_unit_interval() {
        assert_eq!(rms_level(&[]), 0.0);
        assert_eq!(rms_level(&[0.0; 100]), 0.0);
        assert_eq!(rms_level(&[1.0; 100]), 1.0);
    }
}
