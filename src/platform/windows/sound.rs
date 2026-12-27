use crate::audio_util::encode_wav_pcm16;
use crate::state::AudioCue;
use std::f32::consts::PI;
use std::sync::OnceLock;
use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

const CUE_SAMPLE_RATE: u32 = 22_050;

struct CueBank {
    start: Vec<u8>,
    stop: Vec<u8>,
    done: Vec<u8>,
    cancel: Vec<u8>,
    error: Vec<u8>,
}

static CUE_BANK: OnceLock<CueBank> = OnceLock::new();

fn synth_tone(segments: &[(f32, u32, f32)]) -> Vec<u8> {
    let mut samples = Vec::new();
    for &(freq_hz, duration_ms, amplitude) in segments {
        let count = (CUE_SAMPLE_RATE as u64 * duration_ms as u64 / 1000) as usize;
        for i in 0..count {
            let t = i as f32 / CUE_SAMPLE_RATE as f32;
            let env = if count > 1 {
                let x = i as f32 / (count - 1) as f32;
                // Smooth Hanning-like fade-in / fade-out prevents clicks.
                let edge = (x * 5.0).min(1.0).min(((1.0 - x) * 5.0).min(1.0));
                0.5 - 0.5 * (PI * edge).cos()
            } else {
                0.0
            };
            let v = if freq_hz <= 0.0 {
                0.0
            } else {
                (2.0 * PI * freq_hz * t).sin() * amplitude * env
            };
            samples.push(v);
        }
    }
    encode_wav_pcm16(CUE_SAMPLE_RATE, &samples)
}

fn bank() -> &'static CueBank {
    CUE_BANK.get_or_init(|| CueBank {
        start: synth_tone(&[(587.3, 45, 0.18), (880.0, 55, 0.20)]),
        stop: synth_tone(&[(784.0, 45, 0.16), (523.2, 55, 0.16)]),
        done: synth_tone(&[(1046.5, 55, 0.14)]),
        cancel: synth_tone(&[(330.0, 65, 0.14)]),
        error: synth_tone(&[(240.0, 70, 0.18), (0.0, 35, 0.0), (200.0, 90, 0.18)]),
    })
}

pub fn play_cue(cue: AudioCue, enabled: bool) {
    if !enabled {
        return;
    }
    let b = bank();
    let wav: &'static [u8] = match cue {
        AudioCue::Start => &b.start,
        AudioCue::Stop => &b.stop,
        AudioCue::Done => &b.done,
        AudioCue::Cancel => &b.cancel,
        AudioCue::Error => &b.error,
    };
    unsafe {
        let _ = PlaySoundW(
            PCWSTR(wav.as_ptr() as *const u16),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        );
    }
}
