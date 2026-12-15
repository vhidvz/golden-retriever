//! Local voice processing: mono mixing, resampling, energy VAD and PCM16 WAV encoding.
//!
//! Pure and tested without a microphone. The capture thread feeds device samples here; the
//! VAD emits at most one level report every two seconds and utterances of 0.5 to 15 seconds,
//! already 16 kHz mono, ready for the local transcription endpoint. Nothing is stored.

use std::collections::VecDeque;

/// The rate the transcription endpoint expects from our WAV files.
pub const TARGET_RATE: u32 = 16_000;
/// Utterance duration bounds.
pub const MIN_UTTERANCE_SECS: f64 = 0.5;
pub const MAX_UTTERANCE_SECS: f64 = 15.0;
/// How long silence is kept before an utterance ends.
pub const HANGOVER_SECS: f64 = 0.6;
/// How long a loud signal must last before an utterance starts.
pub const ATTACK_SECS: f64 = 0.06;
/// How much audio before the trigger is kept.
pub const PRE_ROLL_SECS: f64 = 0.2;
/// Level reports are emitted at most this often.
pub const LEVEL_EVERY_SECS: f64 = 2.0;

#[derive(Clone, Debug, PartialEq)]
pub enum VoiceEvent {
    /// Loudness, 0 (silent) ..= 1 (loud), at most every two seconds.
    Level(f64),
    /// A speech stretch: 16 kHz mono samples, between 0.5 and 15 seconds.
    Utterance(Vec<f32>),
}

/// Averages interleaved channels into mono. An empty or zero-channel slice gives an empty vec.
pub fn to_mono(samples: &[f32], channels: usize) -> Vec<f32> {
    if channels == 0 || samples.is_empty() {
        return Vec::new();
    }
    if channels == 1 {
        return samples.to_vec();
    }
    samples.chunks_exact(channels).map(|frame| frame.iter().sum::<f32>() / channels as f32).collect()
}

/// Linear-interpolation resampling. Sufficient for speech at 16 kHz and pure, so tests can
/// drive it. A same-rate request is a copy.
pub fn resample_linear(samples: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if samples.is_empty() || from_rate == 0 || to_rate == 0 {
        return Vec::new();
    }
    if from_rate == to_rate {
        return samples.to_vec();
    }
    let out_len = ((samples.len() as u64 * u64::from(to_rate)) / u64::from(from_rate)).max(1) as usize;
    let step = f64::from(from_rate) / f64::from(to_rate);
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * step;
        let index = pos.floor() as usize;
        let frac = (pos - index as f64) as f32;
        let a = samples[index.min(samples.len() - 1)];
        let b = samples[(index + 1).min(samples.len() - 1)];
        out.push(a + (b - a) * frac);
    }
    out
}

/// Encodes 16-bit mono PCM WAV bytes. Samples are clamped to [-1, 1].
pub fn wav_pcm16(samples: &[f32], rate: u32) -> Vec<u8> {
    let data_len = samples.len() * 2;
    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    for sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

/// A fixed frame length for a sample rate and frame duration in milliseconds.
fn frames_for(rate: u32, ms: u32) -> usize {
    ((u64::from(rate) * u64::from(ms)) / 1_000).max(1) as usize
}

/// Energy-based voice activity detection with an adaptive noise floor, pre-roll, attack and
/// hangover. Feed it 16 kHz mono samples in any block size; it returns events as they happen.
pub struct VoiceActivity {
    frame_len: usize,
    pending: Vec<f32>,
    noise_floor: f32,
    active: bool,
    loud_frames: usize,
    silent_frames: usize,
    hangover_frames: usize,
    attack_frames: usize,
    max_frames: usize,
    min_frames: usize,
    pre_roll: VecDeque<Vec<f32>>,
    pre_roll_frames: usize,
    utterance: Vec<f32>,
    level_frames: usize,
    level_counter: usize,
    level_peak: f32,
}

impl VoiceActivity {
    pub fn new(rate: u32) -> Self {
        let rate = if rate == 0 { TARGET_RATE } else { rate };
        let frame_len = frames_for(rate, 20);
        let secs = |s: f64| (s * f64::from(rate)).round() as usize;
        let hangover_frames = (secs(HANGOVER_SECS) / frame_len).max(1);
        let attack_frames = (secs(ATTACK_SECS) / frame_len).max(1);
        let max_frames = (secs(MAX_UTTERANCE_SECS) / frame_len).max(1);
        let min_frames = (secs(MIN_UTTERANCE_SECS) / frame_len).max(1);
        let pre_roll_frames = (secs(PRE_ROLL_SECS) / frame_len).max(1);
        let level_frames = (secs(LEVEL_EVERY_SECS) / frame_len).max(1);
        VoiceActivity {
            frame_len,
            pending: Vec::new(),
            noise_floor: 0.005,
            active: false,
            loud_frames: 0,
            silent_frames: 0,
            hangover_frames,
            attack_frames,
            max_frames,
            min_frames,
            pre_roll: VecDeque::with_capacity(pre_roll_frames),
            pre_roll_frames,
            utterance: Vec::new(),
            level_frames,
            level_counter: 0,
            level_peak: 0.0,
        }
    }

    /// Loudness of one frame: RMS scaled so ordinary speech sits around 0.1–0.8.
    fn rms(frame: &[f32]) -> f32 {
        if frame.is_empty() {
            return 0.0;
        }
        let sum: f32 = frame.iter().map(|s| s * s).sum();
        (sum / frame.len() as f32).sqrt()
    }

    fn threshold(&self) -> f32 {
        (self.noise_floor * 3.0).max(0.015)
    }

    pub fn feed(&mut self, samples: &[f32]) -> Vec<VoiceEvent> {
        self.pending.extend_from_slice(samples);
        let mut events = Vec::new();
        let mut offset = 0;
        while offset + self.frame_len <= self.pending.len() {
            let frame: Vec<f32> = self.pending[offset..offset + self.frame_len].to_vec();
            offset += self.frame_len;
            self.process(&frame, &mut events);
        }
        if offset > 0 {
            self.pending.drain(..offset);
        }
        events
    }

    fn process(&mut self, frame: &[f32], events: &mut Vec<VoiceEvent>) {
        let rms = Self::rms(frame);
        let level = (rms * 5.0).clamp(0.0, 1.0);
        self.level_peak = self.level_peak.max(level);
        self.level_counter += 1;
        if self.level_counter >= self.level_frames {
            events.push(VoiceEvent::Level(f64::from(self.level_peak)));
            self.level_peak = 0.0;
            self.level_counter = 0;
        }
        let threshold = self.threshold();
        if !self.active {
            // Learn the room while quiet, slowly enough that a brief noise does not raise it.
            if rms < threshold {
                self.noise_floor = (self.noise_floor * 0.98 + rms * 0.02).min(0.1);
            }
            self.pre_roll.push_back(frame.to_vec());
            if self.pre_roll.len() > self.pre_roll_frames {
                self.pre_roll.pop_front();
            }
            if rms > threshold {
                self.loud_frames += 1;
                if self.loud_frames >= self.attack_frames {
                    self.active = true;
                    self.silent_frames = 0;
                    self.loud_frames = 0;
                    self.utterance.clear();
                    for buffered in self.pre_roll.drain(..) {
                        self.utterance.extend_from_slice(&buffered);
                    }
                }
            } else {
                self.loud_frames = 0;
            }
            return;
        }
        self.utterance.extend_from_slice(frame);
        if rms > threshold * 0.6 {
            self.silent_frames = 0;
        } else {
            self.silent_frames += 1;
        }
        let frames = self.utterance.len() / self.frame_len;
        let too_long = frames >= self.max_frames;
        let ended = self.silent_frames >= self.hangover_frames;
        if ended || too_long {
            // Trim the trailing hangover silence before deciding whether it is long enough.
            let keep_frames = if ended { frames.saturating_sub(self.silent_frames) } else { frames };
            let keep = keep_frames.min(frames) * self.frame_len;
            let utterance: Vec<f32> = self.utterance[..keep.min(self.utterance.len())].to_vec();
            if keep_frames >= self.min_frames {
                events.push(VoiceEvent::Utterance(utterance));
            }
            self.active = false;
            self.loud_frames = 0;
            self.silent_frames = 0;
            self.utterance.clear();
            self.pre_roll.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(seconds: f64, rate: u32, amplitude: f32) -> Vec<f32> {
        let n = (seconds * f64::from(rate)) as usize;
        (0..n).map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / rate as f32).sin() * amplitude).collect()
    }

    #[test]
    fn mono_mix_and_resample_keep_the_signal_shape() {
        assert_eq!(to_mono(&[1.0, 0.0, 0.5, 0.5], 2), vec![0.5, 0.5]);
        assert_eq!(to_mono(&[], 2), Vec::<f32>::new());
        assert_eq!(to_mono(&[0.25, 0.75], 0), Vec::<f32>::new());
        let source = tone(0.1, 48_000, 0.5);
        let resampled = resample_linear(&source, 48_000, 16_000);
        assert_eq!(resampled.len(), 1_600);
        assert!(resampled.iter().all(|s| s.abs() <= 0.51));
        assert_eq!(resample_linear(&source, 16_000, 16_000), source);
    }

    #[test]
    fn wav_has_a_valid_header_and_clamped_pcm16_samples() {
        let wav = wav_pcm16(&[0.0, 1.0, -1.0, 2.0], 16_000);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1, "mono");
        assert_eq!(u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]), 16_000);
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16, "16-bit");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]), 8);
        let samples: Vec<i16> = wav[44..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        assert_eq!(samples[0], 0);
        assert_eq!(samples[1], 32_767);
        assert_eq!(samples[2], -32_767);
        assert_eq!(samples[3], 32_767, "clamped");
    }

    #[test]
    fn silence_produces_no_utterance() {
        let mut vad = VoiceActivity::new(TARGET_RATE);
        let events = vad.feed(&vec![0.0; 16_000]);
        assert!(events.iter().all(|e| matches!(e, VoiceEvent::Level(_))), "{events:?}");
        assert!(events.iter().all(|e| matches!(e, VoiceEvent::Level(level) if *level == 0.0)));
    }

    #[test]
    fn a_speech_burst_becomes_a_trimmed_utterance() {
        let mut vad = VoiceActivity::new(TARGET_RATE);
        let mut events = vad.feed(&tone(1.0, TARGET_RATE, 0.2));
        events.extend(vad.feed(&vec![0.0; 16_000]));
        let utterance = events.iter().find_map(|e| match e {
            VoiceEvent::Utterance(samples) => Some(samples.clone()),
            _ => None,
        });
        let utterance = utterance.expect("a one-second burst is an utterance");
        let secs = utterance.len() as f64 / TARGET_RATE as f64;
        assert!((0.5..=1.2).contains(&secs), "duration {secs}");
        // The hangover silence is trimmed from the end.
        assert!(utterance.iter().rev().take(8_000).any(|s| s.abs() > 0.05));
        let levels: Vec<f64> = events
            .iter()
            .filter_map(|e| match e {
                VoiceEvent::Level(l) => Some(*l),
                _ => None,
            })
            .collect();
        assert!(!levels.is_empty() && levels.iter().all(|l| (0.0..=1.0).contains(l)));
    }

    #[test]
    fn a_long_speech_stretch_splits_at_the_maximum() {
        let mut vad = VoiceActivity::new(TARGET_RATE);
        let mut events = Vec::new();
        for _ in 0..16 {
            events.extend(vad.feed(&tone(1.0, TARGET_RATE, 0.2)));
        }
        events.extend(vad.feed(&vec![0.0; 16_000]));
        let utterances: Vec<Vec<f32>> = events
            .iter()
            .filter_map(|e| match e {
                VoiceEvent::Utterance(samples) => Some(samples.clone()),
                _ => None,
            })
            .collect();
        assert!(utterances.len() >= 2, "a 16-second burst splits, got {}", utterances.len());
        for utterance in &utterances {
            let secs = utterance.len() as f64 / TARGET_RATE as f64;
            assert!((0.5..=15.05).contains(&secs), "duration {secs}");
        }
    }

    #[test]
    fn levels_are_reported_at_most_every_two_seconds() {
        let mut vad = VoiceActivity::new(TARGET_RATE);
        let events = vad.feed(&vec![0.0; 16_000 * 5]);
        assert_eq!(events.iter().filter(|e| matches!(e, VoiceEvent::Level(_))).count(), 2, "5 s yields two reports");
        for event in events {
            if let VoiceEvent::Level(level) = event {
                assert!((0.0..=1.0).contains(&level));
            }
        }
    }
}
