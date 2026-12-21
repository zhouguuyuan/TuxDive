//! Native damage is a hint, not proof that the rest of a frame is unchanged.
use std::ops::Range;

/// Half-open source pixel bounds. Disjoint hints can safely share one envelope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Damage {
    pub left: usize,
    pub top: usize,
    pub right: usize,
    pub bottom: usize,
}

impl Damage {
    pub fn new(x: i32, y: i32, w: u32, h: u32) -> Option<Self> {
        let (left, top) = (usize::try_from(x).ok()?, usize::try_from(y).ok()?);
        Some(Self {
            left,
            top,
            right: left.checked_add(w as usize)?,
            bottom: top.checked_add(h as usize)?,
        })
    }

    pub fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    pub fn spans(self, stride: usize, channels: usize) -> impl Iterator<Item = Range<usize>> {
        (self.top..self.bottom).map(move |y| y * stride + self.left * channels..y * stride + self.right * channels)
    }

    /// Some(false) is an exact repeat. None requires the normal full comparison
    /// or rendering path. Include padding and the possibly unpadded final row.
    pub fn verify(self, old: &super::RawFrame, data: &[u8]) -> Option<bool> {
        let (w, h) = (old.width as usize, old.height as usize);
        let channels = usize::from(old.format.bits_per_pixel / 8);
        super::check_rows(data.len(), w.checked_mul(channels)?, h, old.stride).ok()?;
        if self.right > w
            || self.bottom > h
            || self.left >= self.right
            || self.top >= self.bottom
            || (self.right - self.left) * (self.bottom - self.top) > w * h / 8
            || old.data.len() != data.len()
        {
            return None;
        }
        let mut end = 0;
        let mut changed = false;
        for range in self.spans(old.stride, usize::from(old.format.bits_per_pixel / 8)) {
            if old.data[end..range.start] != data[end..range.start] {
                return None;
            }
            end = range.end;
            changed = changed || old.data[range.clone()] != data[range];
        }
        (old.data[end..] == data[end..]).then_some(changed)
    }

    /// Round out to all affected complete box-filter cells in the crop.
    pub fn blocks(self, [x, y, w, h]: [usize; 4], k: usize) -> Option<Self> {
        let left = self.left.saturating_sub(x) / k;
        let top = self.top.saturating_sub(y) / k;
        let right = self.right.saturating_sub(x).div_ceil(k).min(w / k);
        let bottom = self.bottom.saturating_sub(y).div_ceil(k).min(h / k);
        (left < right && top < bottom).then_some(Self {
            left,
            top,
            right,
            bottom,
        })
    }
}

// 只有 PipeWire 发布者向共用的原始帧编码器传递变化记录。
#[cfg_attr(not(any(feature = "pipewire", test)), expect(dead_code))]
pub(crate) enum Changes {
    Rows(Vec<usize>),
    Rect(Damage),
}
