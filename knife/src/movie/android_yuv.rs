//! Android MediaCodec linear byte-buffer output, cropped to the displayed picture.
use anyhow::{Context, Result, bail, ensure};

use super::Nv12Frame;

pub(super) const PLANAR: i32 = 19;
pub(super) const SEMIPLANAR: i32 = 21;

#[derive(Clone, Copy, Debug)]
pub(super) struct Layout {
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    /// A zero slice height leaves the alignment unspecified.
    pub slice_height: usize,
    /// Inclusive MediaFormat crop rectangle.
    pub crop: [usize; 4],
    pub color: i32,
}

/// Return just the rows and bytes that are used by the crop. In particular, codecs may omit
/// padding after the last visible chroma row.
fn rows(
    data: &[u8],
    base: usize,
    stride: usize,
    crop: [usize; 4],
) -> Result<impl Iterator<Item = &[u8]>> {
    let [left, top, width, height] = crop;
    ensure!(
        left.checked_add(width).is_some_and(|right| right <= stride),
        "crop exceeds plane stride"
    );
    let start = top
        .checked_mul(stride)
        .and_then(|n| n.checked_add(left))
        .and_then(|n| base.checked_add(n))
        .context("plane offset overflow")?;
    let end = (height - 1)
        .checked_mul(stride)
        .and_then(|n| n.checked_add(width))
        .and_then(|n| start.checked_add(n))
        .context("plane size overflow")?;
    let visible = data.get(start..end).context("truncated MediaCodec frame")?;
    Ok(visible.chunks(stride).map(move |row| &row[..width]))
}

impl Layout {
    pub fn copy(
        &self,
        data: &[u8],
        visible: (u32, u32),
        spare: (Vec<u8>, Vec<u8>),
    ) -> Result<Nv12Frame> {
        let [left, top, right, bottom] = self.crop;
        ensure!(
            right < self.width && bottom < self.height && left <= right && top <= bottom,
            "invalid crop {self:?}"
        );
        let w = right - left + 1;
        let h = bottom - top + 1;
        ensure!(
            (w, h) == (visible.0 as usize, visible.1 as usize),
            "unexpected movie crop {self:?}"
        );
        ensure!(
            (w | h | left | top) & 1 == 0,
            "unaligned 4:2:0 crop {self:?}"
        );
        ensure!(
            self.stride >= self.width,
            "invalid MediaCodec stride {self:?}"
        );
        ensure!(
            matches!(self.color, PLANAR | SEMIPLANAR),
            "unsupported MediaCodec color format {:#x}",
            self.color
        );
        let slice = if self.slice_height == 0 {
            self.height
        } else {
            self.slice_height
        };
        ensure!(
            slice >= self.height,
            "invalid MediaCodec slice height {self:?}"
        );
        let uv_base = self
            .stride
            .checked_mul(slice)
            .context("luma plane size overflow")?;
        let c_stride = self.stride.div_ceil(2);
        let c_len = c_stride
            .checked_mul(slice.div_ceil(2))
            .context("chroma plane size overflow")?;
        if self.slice_height == 0 {
            // Without a declared slice-height only accept the unambiguous packed size. Extra
            // bytes could be vertical padding between planes. Software retry handles this case.
            let chroma = if self.color == PLANAR {
                c_len.checked_mul(2)
            } else {
                self.stride.checked_mul(slice.div_ceil(2))
            };
            ensure!(
                chroma.and_then(|n| uv_base.checked_add(n)) == Some(data.len()),
                "ambiguous zero slice-height {self:?}"
            );
        }
        let (mut y_plane, mut uv_plane) = spare;
        y_plane.clear();
        uv_plane.clear();
        let y_rows = rows(data, 0, self.stride, [left, top, w, h])?;
        y_plane.reserve(w.checked_mul(h).context("picture size overflow")?);
        for row in y_rows {
            y_plane.extend_from_slice(row);
        }
        uv_plane.reserve(y_plane.len() / 2);
        match self.color {
            SEMIPLANAR => {
                for row in rows(data, uv_base, self.stride, [left, top / 2, w, h / 2])? {
                    uv_plane.extend_from_slice(row);
                }
            }
            PLANAR => {
                let crop = [left / 2, top / 2, w / 2, h / 2];
                let u = rows(data, uv_base, c_stride, crop)?;
                let v = rows(
                    data,
                    uv_base
                        .checked_add(c_len)
                        .context("V plane offset overflow")?,
                    c_stride,
                    crop,
                )?;
                for (u, v) in u.zip(v) {
                    for (&cb, &cr) in u.iter().zip(v) {
                        uv_plane.extend_from_slice(&[cb, cr]);
                    }
                }
            }
            color => bail!("unsupported MediaCodec color format {color:#x}"),
        }
        Ok(Nv12Frame {
            y_plane,
            uv_plane,
            width: visible.0,
            height: visible.1,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_and_padding_match_in_both_layouts() {
        let layout = Layout {
            width: 6,
            height: 4,
            stride: 8,
            slice_height: 6,
            crop: [2, 2, 5, 3],
            color: SEMIPLANAR,
        };
        let mut bytes: Vec<_> = (0..48).collect();
        bytes.extend([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 11, 21, 12, 22]);
        let frame = layout.copy(&bytes, (4, 2), Default::default()).unwrap();
        assert_eq!(frame.y_plane, [18, 19, 20, 21, 26, 27, 28, 29]);
        assert_eq!(frame.uv_plane, [11, 21, 12, 22]);

        bytes.truncate(48);
        bytes.extend([0, 0, 0, 0, 0, 11, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 21, 22]);
        let layout = Layout {
            color: PLANAR,
            ..layout
        };
        let frame = layout
            .copy(&bytes, (4, 2), (frame.y_plane, frame.uv_plane))
            .unwrap();
        assert_eq!(frame.uv_plane, [11, 21, 12, 22]);
        bytes.pop();
        assert!(layout.copy(&bytes, (4, 2), Default::default()).is_err());
    }

    #[test]
    fn undeclared_slice_height_requires_packed_size() {
        let layout = Layout {
            width: 4,
            height: 2,
            stride: 4,
            slice_height: 0,
            crop: [0, 0, 3, 1],
            color: SEMIPLANAR,
        };
        assert!(layout.copy(&[0; 12], (4, 2), Default::default()).is_ok());
        assert!(layout.copy(&[0; 16], (4, 2), Default::default()).is_err());
    }
}
