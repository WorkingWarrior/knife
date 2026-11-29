//! The Android output stream. kira's CPAL backend keeps its stream running for as long as it lives, so the
//! game in the background would go on mixing silence; this one closes the stream while paused. The mixer
//! stays, and with it every sound's position.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use kira::backend::{
    Backend, Renderer,
    cpal::{
        CpalBackendSettings, Error,
        cpal::{
            ErrorKind, Stream, StreamConfig, default_host,
            traits::{DeviceTrait, HostTrait, StreamTrait},
        },
    },
};
use parking_lot::Mutex;

/// The wait before trying again to open a stream, doubling with each failure.
const RETRY_FIRST: Duration = Duration::from_millis(500);
const RETRY_LAST: Duration = Duration::from_secs(8);
/// The most time the mixer catches up on at once without a stream.
const SILENT_STEP: Duration = Duration::from_millis(100);

pub struct Output {
    /// kira's mixer, handed to each stream's data callback
    renderer: Option<Arc<Mutex<Renderer>>>,
    config: StreamConfig,
    /// the rate the mixer is set to
    sample_rate: u32,
    stream: Option<Stream>,
    /// set by the stream's error callback when the stream is dead
    lost: Arc<AtomicBool>,
    paused: bool,
    retry: Duration,
    retry_at: Instant,
    /// the time the mixer has run to without a stream, and where its output goes then
    mixed_at: Instant,
    silence: Vec<f32>,
}

impl Backend for Output {
    type Settings = CpalBackendSettings;
    type Error = Error;

    fn setup(settings: Self::Settings, _internal_buffer_size: usize) -> Result<(Self, u32), Error> {
        let config = match settings.config {
            Some(config) => config,
            None => default_host().default_output_device().ok_or(Error::NoDefaultOutputDevice)?.default_output_config()?.config(),
        };
        let output = Self {
            renderer: None,
            config,
            sample_rate: config.sample_rate,
            stream: None,
            lost: Arc::default(),
            paused: false,
            retry: RETRY_FIRST,
            retry_at: Instant::now(),
            mixed_at: Instant::now(),
            silence: Vec::new(),
        };
        Ok((output, config.sample_rate))
    }

    fn start(&mut self, renderer: Renderer) -> Result<(), Error> {
        self.renderer = Some(Arc::new(Mutex::new(renderer)));
        // a failure here is tried again like any later one
        self.update();
        Ok(())
    }
}

impl Output {
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            self.stream = None;
        } else {
            self.retry = RETRY_FIRST;
            self.retry_at = Instant::now();
            self.mixed_at = Instant::now();
            self.update();
        }
    }

    /// Open a stream again after the last one died or opening failed; until one opens, run the mixer in
    /// silence so that sounds go on and finish. Called once a frame.
    pub fn update(&mut self) {
        if self.lost.swap(false, Ordering::Relaxed) {
            self.stream = None;
        }
        if self.paused {
            return;
        }
        if self.stream.is_none() && Instant::now() >= self.retry_at {
            // the new device may want another configuration
            if let Some(config) = super::backend_settings().config {
                self.config = config;
            }
            match self.open() {
                Ok(()) => self.retry = RETRY_FIRST,
                Err(e) => tracing::warn!("audio output, trying again in {:?}: {e}", self.retry),
            }
            self.retry_at = Instant::now() + self.retry;
            if self.stream.is_none() {
                self.retry = (self.retry * 2).min(RETRY_LAST);
            }
        }
        let now = Instant::now();
        if self.stream.is_none() {
            self.mix_silently(now.duration_since(self.mixed_at).min(SILENT_STEP));
        }
        self.mixed_at = now;
    }

    fn mix_silently(&mut self, time: Duration) {
        let Some(renderer) = &self.renderer else { return };
        let channels = self.config.channels;
        let frames = (time.as_secs_f64() * f64::from(self.sample_rate)) as usize;
        self.silence.resize(frames * usize::from(channels), 0.0);
        let mut renderer = renderer.lock();
        renderer.on_start_processing();
        renderer.process(&mut self.silence, channels);
    }

    fn open(&mut self) -> Result<(), Error> {
        let Some(renderer) = self.renderer.clone() else { return Ok(()) };
        let device = default_host().default_output_device().ok_or(Error::NoDefaultOutputDevice)?;
        if self.config.sample_rate != self.sample_rate {
            self.sample_rate = self.config.sample_rate;
            renderer.lock().on_change_sample_rate(self.sample_rate);
        }
        // each stream reports into a flag of its own, so a closed one cannot take the next down
        self.lost = Arc::default();
        let lost = self.lost.clone();
        let channels = self.config.channels;
        let stream = device.build_output_stream(
            self.config,
            move |data: &mut [f32], _| match renderer.try_lock() {
                Some(mut renderer) => {
                    renderer.on_start_processing();
                    renderer.process(data, channels);
                }
                // only while the stream before this one is still closing
                None => data.fill(0.0),
            },
            move |e| {
                // after these the stream plays on
                if !matches!(e.kind(), ErrorKind::Xrun | ErrorKind::RealtimeDenied | ErrorKind::DeviceChanged) {
                    lost.store(true, Ordering::Relaxed);
                }
            },
            None,
        )?;
        stream.play()?;
        self.stream = Some(stream);
        Ok(())
    }
}
