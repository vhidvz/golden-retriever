//! Microphone capture through cpal, feeding the pure VAD and producing WAV utterances.
//!
//! The device callback only copies samples into a channel; the worker loop mixes to mono,
//! resamples to 16 kHz, runs [`crate::senses::voice::VoiceActivity`] and hands WAV bytes to
//! the transcription queue. The stream stops and drops as soon as the stop flag is set (sense
//! off, privacy mode, or shutdown). No audio file is ever written.

use crate::senses::voice::{TARGET_RATE, VoiceActivity, VoiceEvent, resample_linear, to_mono, wav_pcm16};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

/// Whether a default input device exists. Does not open it.
pub fn microphone_available() -> bool {
    cpal::default_host().default_input_device().is_some()
}

fn to_f32<T: Sample>(data: &[T]) -> Vec<f32>
where
    f32: FromSample<T>,
{
    data.iter().map(|&sample| f32::from_sample(sample)).collect()
}

/// Captures until `stop` is set. Calls `on_level` with 0..=1 loudness and `on_utterance` with
/// PCM16 WAV bytes for each speech stretch. Returns an error string when no input device or
/// supported sample format is available.
pub fn run_microphone(
    stop: Arc<AtomicBool>,
    reset: Arc<AtomicU64>,
    on_level: Arc<dyn Fn(f64) + Send + Sync>,
    on_utterance: Arc<dyn Fn(Vec<u8>) + Send + Sync>,
) -> Result<(), String> {
    let host = cpal::default_host();
    let device = host.default_input_device().ok_or_else(|| "no microphone was found".to_string())?;
    let supported = device.default_input_config().map_err(|e| format!("microphone configuration failed: {e}"))?;
    let sample_format = supported.sample_format();
    let channels = supported.channels() as usize;
    let rate = supported.sample_rate();
    let config: cpal::StreamConfig = supported.into();
    let (tx, rx) = channel::<Vec<f32>>();
    let stream = match sample_format {
        SampleFormat::F32 => device.build_input_stream(
            config,
            move |data: &[f32], _: &cpal::InputCallbackInfo| {
                let _ = tx.send(data.to_vec());
            },
            |_err: cpal::Error| {},
            None,
        ),
        SampleFormat::I16 => device.build_input_stream(
            config,
            move |data: &[i16], _: &cpal::InputCallbackInfo| {
                let _ = tx.send(to_f32(data));
            },
            |_err: cpal::Error| {},
            None,
        ),
        SampleFormat::U16 => device.build_input_stream(
            config,
            move |data: &[u16], _: &cpal::InputCallbackInfo| {
                let _ = tx.send(to_f32(data));
            },
            |_err: cpal::Error| {},
            None,
        ),
        SampleFormat::I32 => device.build_input_stream(
            config,
            move |data: &[i32], _: &cpal::InputCallbackInfo| {
                let _ = tx.send(to_f32(data));
            },
            |_err: cpal::Error| {},
            None,
        ),
        other => return Err(format!("unsupported microphone sample format: {other}")),
    }
    .map_err(|e| format!("microphone could not start: {e}"))?;
    stream.play().map_err(|e| format!("microphone could not start: {e}"))?;
    let mut vad = VoiceActivity::new(TARGET_RATE);
    let mut last_level = 0.0;
    let mut generation = reset.load(Ordering::Relaxed);
    while !stop.load(Ordering::Relaxed) {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => {
                // A pet-to-talk gesture (D-064) resets the detector: speech that began before
                // the gesture is dropped, and queued audio from before it is discarded. Only
                // speech after the reset can become an utterance.
                let current = reset.load(Ordering::Relaxed);
                if current != generation {
                    generation = current;
                    vad = VoiceActivity::new(TARGET_RATE);
                    while rx.try_recv().is_ok() {}
                    if last_level > 0.0 {
                        last_level = 0.0;
                        on_level(0.0);
                    }
                    continue;
                }
                let mono = to_mono(&chunk, channels);
                let resampled = resample_linear(&mono, rate, TARGET_RATE);
                for event in vad.feed(&resampled) {
                    match event {
                        VoiceEvent::Level(level) => {
                            last_level = level;
                            on_level(level);
                        }
                        VoiceEvent::Utterance(samples) => on_utterance(wav_pcm16(&samples, TARGET_RATE)),
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    if last_level > 0.0 {
        on_level(0.0);
    }
    drop(stream);
    Ok(())
}
