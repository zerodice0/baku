//! The operating system's own audio output, through cpal.
use super::State;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::{sync::{Arc, Mutex}, time::Instant};

pub(super) use cpal::Stream;

pub(super) fn open(state: &Arc<Mutex<State>>) -> Result<Stream, String> {
    let device = cpal::default_host().default_output_device().ok_or("No audio output device")?;
    let config = device.default_output_config().map_err(|e| e.to_string())?;
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => build::<f32>(&device, &config.config(), state),
        cpal::SampleFormat::I16 => build::<i16>(&device, &config.config(), state),
        cpal::SampleFormat::U16 => build::<u16>(&device, &config.config(), state),
        cpal::SampleFormat::I32 => build::<i32>(&device, &config.config(), state),
        cpal::SampleFormat::F64 => build::<f64>(&device, &config.config(), state),
        format => return Err(format!("Unsupported audio output format: {format:?}")),
    }?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

fn build<T: cpal::SizedSample + cpal::FromSample<f32>>(
    device: &cpal::Device, config: &cpal::StreamConfig, state: &Arc<Mutex<State>>,
) -> Result<Stream, String> {
    let channels = usize::from(config.channels);
    let rate = config.sample_rate.0;
    let (reader, reporter) = (Arc::clone(state), Arc::clone(state));
    device.build_output_stream(config, move |output: &mut [T], info| {
        output.fill(T::from_sample(0.));
        let stamp = info.timestamp();
        let delay = stamp.playback.duration_since(&stamp.callback).unwrap_or_default();
        if let Ok(mut state) = reader.try_lock() {
            state.fill(output, channels, rate, Instant::now() + delay, T::from_sample);
        }
    }, move |error| {
        if let Ok(mut state) = reporter.lock() { state.error = Some(error.to_string()); }
    }, None).map_err(|e| e.to_string())
}
