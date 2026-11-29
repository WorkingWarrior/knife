//! Android H.264 decoding with the synchronous NDK MediaCodec buffer API.
//! Adapted from Iruma-chi/knife-android-, engine/knife/src/movie/android.rs,
//! commit a4303b6832bfafbc139fe1c77b9d33697643a609 (MPL-2.0).
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use ndk::media::{
    media_codec::{
        DequeuedInputBufferResult, DequeuedOutputBufferInfoResult, MediaCodec, MediaCodecDirection,
    },
    media_format::MediaFormat,
};

use super::{
    FrameDecoder, Output, Packet, StreamInfo,
    android_yuv::{Layout, PLANAR, SEMIPLANAR},
};

const MIME: &str = "video/avc";
const POLL: Duration = Duration::from_millis(20);
const STALL: Duration = Duration::from_secs(5);
const CODEC_CONFIG: u32 = 2;
const EOS: u32 = 4;
const SIZE: (u32, u32) = (super::super::W, super::super::H);

enum Poll {
    Waiting,
    Progress,
    End,
}

pub struct Decoder {
    codec: MediaCodec,
    layout: Option<Layout>,
    timescale: u32,
    origin: i64,
    /// Whether the common decoder worker can retry using an explicit software codec.
    retry_software: bool,
}

fn output_layout(format: MediaFormat) -> Result<Layout> {
    let value = |key| {
        format
            .i32(key)
            .with_context(|| format!("MediaCodec missing {key}"))
    };
    let width = value("width")?;
    let height = value("height")?;
    ensure!(
        width > 0 && height > 0,
        "invalid MediaCodec output dimensions {width}x{height}"
    );
    let crop = if let Some((l, t, r, b)) = format.rect("crop") {
        [l, t, r, b]
    } else {
        match ["crop-left", "crop-top", "crop-right", "crop-bottom"].map(|key| format.i32(key)) {
            [None, None, None, None] => [0, 0, width - 1, height - 1],
            [Some(l), Some(t), Some(r), Some(b)] => [l, t, r, b],
            _ => bail!("incomplete MediaCodec crop rectangle"),
        }
    };
    ensure!(
        crop.iter().all(|&n| n >= 0),
        "negative MediaCodec crop {crop:?}"
    );
    let layout = Layout {
        width: width as usize,
        height: height as usize,
        stride: format.i32("stride").unwrap_or(width).try_into()?,
        slice_height: format.i32("slice-height").unwrap_or(0).try_into()?,
        crop: crop.map(|n| n as usize),
        color: value("color-format")?,
    };
    tracing::debug!(?layout, "MediaCodec output format");
    Ok(layout)
}

impl Decoder {
    fn open(info: &StreamInfo, name: Option<&str>, color: i32) -> Result<Self> {
        ensure!(
            (info.width, info.height) == SIZE,
            "unexpected AVC dimensions {}x{}",
            info.width,
            info.height
        );
        ensure!(info.timescale > 0, "zero MP4 video timescale");
        let codec = match name {
            Some(name) => MediaCodec::from_codec_name(name),
            None => MediaCodec::from_decoder_type(MIME),
        }
        .context("Android AVC decoder unavailable")?;
        let mut format = MediaFormat::new();
        format.set_str("mime", MIME);
        format.set_i32("width", info.width.try_into()?);
        format.set_i32("height", info.height.try_into()?);
        format.set_i32("color-format", color);
        format.set_i32("max-input-size", (info.width * info.height * 2).try_into()?);
        for (key, kind) in [("csd-0", 7), ("csd-1", 8)] {
            let mut csd = Vec::new();
            for nal in &info.parameter_sets {
                if nal.first().is_some_and(|header| header & 31 == kind) {
                    csd.extend_from_slice(&[0, 0, 0, 1]);
                    csd.extend_from_slice(nal);
                }
            }
            ensure!(!csd.is_empty(), "missing AVC {key}");
            format.set_buffer(key, &csd);
        }
        codec
            .configure(&format, None, MediaCodecDirection::Decoder)
            .context("configuring AVC decoder")?;
        codec.start().context("starting AVC decoder")?;
        tracing::info!(codec = ?codec.name(), color, "started Android movie decoder");
        Ok(Self {
            codec,
            layout: None,
            timescale: info.timescale,
            // NDK input timestamps are unsigned. A common shift preserves B-frame order,
            // including preroll whose presentation timestamps precede zero.
            origin: info
                .presentation_times
                .iter()
                .copied()
                .min()
                .unwrap_or(0)
                .min(0),
            retry_software: name.is_none(),
        })
    }

    fn poll(&mut self, wait: Duration, output: &mut Output) -> Result<Poll> {
        match self.codec.dequeue_output_buffer(wait)? {
            DequeuedOutputBufferInfoResult::Buffer(buffer) => {
                let info = *buffer.info();
                let result = (|| {
                    let size =
                        usize::try_from(info.size()).context("negative MediaCodec output size")?;
                    if size == 0 || info.flags() & CODEC_CONFIG != 0 {
                        return Ok(None);
                    }
                    let layout = match self.layout {
                        Some(layout) => layout,
                        None => {
                            let layout = output_layout(buffer.format())?;
                            self.layout = Some(layout);
                            layout
                        }
                    };
                    // AMediaCodec_getOutputBuffer already points at the start of the data.
                    // NDK BufferInfo.offset is invalid through API 35 and always zero thereafter.
                    let data = buffer
                        .buffer()
                        .get(..size)
                        .context("truncated MediaCodec buffer")?;
                    layout.copy(data, SIZE, output.spare_planes()).map(Some)
                })();
                // Return the codec buffer even on conversion errors, and before emit can block.
                self.codec.release_output_buffer(buffer, false)?;
                if let Some(frame) = result? {
                    output.emit(frame);
                }
                Ok(if info.flags() & EOS != 0 {
                    Poll::End
                } else {
                    Poll::Progress
                })
            }
            DequeuedOutputBufferInfoResult::OutputFormatChanged => {
                self.layout = Some(output_layout(self.codec.output_format())?);
                Ok(Poll::Progress)
            }
            DequeuedOutputBufferInfoResult::OutputBuffersChanged => Ok(Poll::Progress),
            DequeuedOutputBufferInfoResult::TryAgainLater => Ok(Poll::Waiting),
        }
    }

    fn queue(&mut self, bytes: &[u8], pts: u64, flags: u32, output: &mut Output) -> Result<()> {
        let mut progress = Instant::now();
        while !output.closed {
            if let DequeuedInputBufferResult::Buffer(mut buffer) =
                self.codec.dequeue_input_buffer(POLL)?
            {
                if !bytes.is_empty() {
                    let dst = buffer
                        .buffer_mut()
                        .get_mut(..bytes.len())
                        .context("AVC sample exceeds MediaCodec input capacity")?;
                    dst.write_copy_of_slice(bytes);
                }
                self.codec
                    .queue_input_buffer(buffer, 0, bytes.len(), pts, flags)?;
                return Ok(());
            }
            match self.poll(Duration::ZERO, output)? {
                Poll::Progress => progress = Instant::now(),
                Poll::Waiting => ensure!(
                    progress.elapsed() < STALL,
                    "MediaCodec stalled waiting for input"
                ),
                Poll::End => bail!("unexpected MediaCodec end of stream"),
            }
        }
        Ok(())
    }
}

impl FrameDecoder for Decoder {
    const NAME: &'static str = "Android NDK MediaCodec";

    fn new(info: &StreamInfo) -> Result<Self> {
        let mut last = None;
        for color in [SEMIPLANAR, PLANAR] {
            match Self::open(info, None, color) {
                Ok(decoder) => return Ok(decoder),
                Err(error) => last = Some(error),
            }
        }
        tracing::warn!("default Android AVC decoder failed: {:#}", last.unwrap());
        Self::software(info)
    }

    fn hardware(&self) -> bool {
        self.retry_software
    }

    fn software(info: &StreamInfo) -> Result<Self> {
        let mut last = None;
        for name in ["c2.android.avc.decoder", "OMX.google.h264.decoder"] {
            for color in [PLANAR, SEMIPLANAR] {
                match Self::open(info, Some(name), color) {
                    Ok(decoder) => return Ok(decoder),
                    Err(error) => last = Some(error),
                }
            }
        }
        Err(last.unwrap()).context("no usable Android software AVC decoder")
    }

    fn decode(&mut self, packet: &Packet, output: &mut Output) -> Result<()> {
        let ticks = i128::from(packet.presentation_time) - i128::from(self.origin);
        let pts = (ticks * 1_000_000 / i128::from(self.timescale))
            .try_into()
            .context("invalid MP4 timestamp")?;
        self.queue(packet.annex_b, pts, 0, output)?;
        while !output.closed {
            match self.poll(Duration::ZERO, output)? {
                Poll::Waiting => break,
                Poll::Progress => {}
                Poll::End => bail!("unexpected MediaCodec end of stream"),
            }
        }
        Ok(())
    }

    fn finish(&mut self, output: &mut Output) -> Result<()> {
        self.queue(&[], 0, EOS, output)?;
        let mut progress = Instant::now();
        while !output.closed {
            match self.poll(POLL, output)? {
                Poll::End => break,
                Poll::Progress => progress = Instant::now(),
                Poll::Waiting => ensure!(
                    progress.elapsed() < STALL,
                    "MediaCodec stalled draining end of stream"
                ),
            }
        }
        Ok(())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        if let Err(error) = self.codec.stop() {
            tracing::debug!("stopping MediaCodec: {error}");
        }
    }
}
