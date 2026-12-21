//! Private 只复用单一、完整客户端的输出。每次都先读取并再次验证授权 pixmap。
use super::{Canvas, CapturePlan, Frame, PixelFormat, RawFrame, TargetBinding, X11Window, pixels};
use crate::pixels::damage::Damage;

#[cfg(test)]
mod tests;

#[cfg_attr(test, derive(Clone))]
pub(super) struct Layer {
    pub window: X11Window,
    pub raw: RawFrame,
    pub offset: [i64; 2],
    pub clip: [i64; 4],
}

pub(super) fn compose(layers: &[Layer], [width, height]: [u32; 2]) -> Result<Canvas, String> {
    let mut canvas = Canvas::black(width, height);
    let mut written = 0;
    for layer in layers {
        written += layer.raw.paste(&mut canvas, layer.offset, layer.clip)?;
    }
    if written == 0 {
        return Err("no target pixels".into());
    }
    Ok(canvas)
}

pub(super) struct Cache {
    layer: Layer,
    region: [f64; 4],
    max_w: u32,
    output: Canvas,
    frame: Frame,
    pending: Option<Damage>,
}

impl Cache {
    pub fn drawable(&self) -> u32 {
        self.layer.window.frame
    }

    // XFixes 使用外框坐标；原始图像从客户端原点开始。跨 windows() 和 grab() 合并。
    pub fn record(&mut self, rect: x11rb::protocol::xproto::Rectangle) {
        let [x, y] = self.layer.window.offset;
        if let Some(area) = Damage::new(
            i32::from(rect.x) - x,
            i32::from(rect.y) - y,
            rect.width.into(),
            rect.height.into(),
        ) {
            self.pending = Some(self.pending.map_or(area, |old| old.union(area)));
        }
    }

    fn matches(&self, layer: &Layer, region: [f64; 4], max_w: u32, owner: TargetBinding) -> bool {
        let (a, b) = (&self.layer.raw, &layer.raw);
        self.frame.owner == Some(owner)
            && self.region == region
            && self.max_w == max_w
            && self.layer.window == layer.window
            && self.layer.clip == layer.clip
            && self.layer.offset == layer.offset
            && (a.width, a.height, a.stride, a.format) == (b.width, b.height, b.stride, b.format)
    }

    fn update(&mut self, layer: &Layer, [w, h]: [u32; 2]) -> Result<bool, String> {
        let old = &self.layer.raw;
        let new = &layer.raw;
        let Some(area) = self.pending.take() else {
            return Ok(old.data == new.data);
        };
        match area.verify(old, &new.data) {
            None => return Ok(false),
            Some(false) => return Ok(true),
            Some(true) => {}
        }
        // 按整张黑底画布的网格向外对齐，补齐边界块需要的相邻像素和黑边。
        let [dx, dy] = layer.offset.map(|d| d as usize);
        let area = Damage {
            left: area.left + dx,
            right: area.right + dx,
            top: area.top + dy,
            bottom: area.bottom + dy,
        };
        let k = pixels::scale_factor(w, self.max_w);
        if let Some(b) = area.blocks([0, 0, w as usize, h as usize], k) {
            let width = b.right - b.left;
            let mut patch = Canvas::black((width * k) as u32, ((b.bottom - b.top) * k) as u32);
            let offset = [dx as i64 - (b.left * k) as i64, dy as i64 - (b.top * k) as i64];
            let clip = [0, 0, i64::from(patch.width), i64::from(patch.height)];
            new.paste(&mut patch, offset, clip)?;
            let patch = patch.fit_width(width as u32);
            for (range, row) in b
                .spans(self.output.width as usize * 3, 3)
                .zip(patch.rgb.chunks_exact(width * 3))
            {
                self.output.rgb[range].copy_from_slice(row);
            }
            self.frame.jpeg = self.output.jpeg(pixels::JPEG_QUALITY)?;
        }
        Ok(true)
    }
}

pub(super) fn encode(
    cache: &mut Option<Cache>,
    mut layers: Vec<Layer>,
    plan: &CapturePlan,
    owner: TargetBinding,
    max_w: u32,
) -> Result<Frame, String> {
    let size = [plan.region[2].round() as u32, plan.region[3].round() as u32];
    let mut previous = cache.take();
    let eligible = if let [layer] = layers.as_slice() {
        let [x, y] = layer.offset;
        let (w, h) = (i64::from(layer.raw.width), i64::from(layer.raw.height));
        plan.keep.as_deref() == Some(&[layer.window.rect.map(f64::from)][..])
            && layer.clip == [x, y, w, h]
            && x >= 0
            && y >= 0
            && x + w <= i64::from(size[0])
            && y + h <= i64::from(size[1])
            && matches!(layer.raw.format, PixelFormat::BGRX | PixelFormat::RGBX)
    } else {
        false
    };
    if eligible
        && let Some(old) = previous.as_mut()
        && old.matches(&layers[0], plan.region, max_w, owner)
        && old.update(&layers[0], size)?
    {
        old.layer = layers.pop().unwrap();
        let frame = old.frame.clone();
        *cache = previous;
        return Ok(frame);
    }
    drop(previous);
    let output = compose(&layers, size)?.fit_width(max_w);
    let frame = Frame {
        jpeg: output.jpeg(pixels::JPEG_QUALITY)?,
        width: output.width,
        height: output.height,
        owner: Some(owner),
    };
    if eligible {
        *cache = Some(Cache {
            layer: layers.pop().unwrap(),
            region: plan.region,
            max_w,
            output,
            frame: frame.clone(),
            pending: None,
        });
    }
    Ok(frame)
}
