use freefall_client_core::backend::Frame;
use freefall_client_core::privacy::TargetBinding;

use super::{self as pixels, Canvas, PixelFormat};

/// X11 ZPixmap 或 PipeWire 的原始像素行。
#[derive(Debug, Clone)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub format: PixelFormat,
    pub data: Vec<u8>,
}

impl RawFrame {
    pub(crate) fn full_rect(&self) -> [i64; 4] {
        [0, 0, i64::from(self.width), i64::from(self.height)]
    }

    pub(crate) fn encode(&self, rect: [i64; 4], max_w: u32, owner: Option<TargetBinding>) -> Result<Frame, String> {
        use jpeg_encoder::ColorType;

        let [x, y, w, h] = rect;
        let inside =
            x >= 0 && y >= 0 && w > 0 && h > 0 && x <= i64::from(self.width) - w && y <= i64::from(self.height) - h;
        let scale = pixels::scale_factor(w as u32, max_w);
        // 原尺寸编码器要求连续行；缩小时直接从裁剪区域取样，越界补黑仍走画布。
        let direct = inside && (scale == 1 && self.stride == w as usize * 4 || (2..=4).contains(&scale));
        let colors = match (direct, self.format) {
            (true, PixelFormat::BGRX) => Some((ColorType::Bgra, ColorType::Bgr)),
            (true, PixelFormat::RGBX) => Some((ColorType::Rgba, ColorType::Rgb)),
            _ => None,
        };
        if let Some((packed, averaged)) = colors {
            // 即使只读取局部，也必须验证完整帧；最后一行允许缺少行尾填充。
            self.check_packed()?;
            let data = &self.data[y as usize * self.stride + x as usize * 4..];
            let (width, height) = (w as u32 / scale as u32, h as u32 / scale as u32);
            let jpeg = if scale == 1 {
                pixels::encode_jpeg(
                    &data[..self.stride * h as usize],
                    width,
                    height,
                    packed,
                    pixels::JPEG_QUALITY,
                )?
            } else {
                let scaled = pixels::scale::reduce::<4>(data, w as usize, h as usize, self.stride, scale);
                pixels::encode_jpeg(&scaled, width, height, averaged, pixels::JPEG_QUALITY)?
            };
            return Ok(Frame {
                jpeg,
                width,
                height,
                owner,
            });
        }
        let canvas = self.canvas(rect)?.fit_width(max_w);
        Ok(Frame {
            jpeg: canvas.jpeg(pixels::JPEG_QUALITY)?,
            width: canvas.width,
            height: canvas.height,
            owner,
        })
    }

    pub(crate) fn paste(&self, canvas: &mut Canvas, offset: [i64; 2], clip: [i64; 4]) -> Result<usize, String> {
        if !matches!(self.format, PixelFormat::BGRX | PixelFormat::RGBX) {
            let rgb = pixels::to_rgb(&self.data, self.width, self.height, self.stride, self.format)?;
            return Ok(canvas.paste(&rgb, self.width, self.height, offset[0], offset[1], clip));
        }
        self.check_packed()?;
        Ok(canvas.paste_rows([self.width, self.height], offset, clip, |x, y, dst| {
            let start = y * self.stride + x * 4;
            let row = &self.data[start..start + dst.len() / 3 * 4];
            let mut i = 0;
            pixels::packed_row(row, self.format, |rgb| {
                dst[i..i + rgb.len()].copy_from_slice(rgb);
                i += rgb.len();
            });
        }))
    }

    pub(crate) fn check_packed(&self) -> Result<(), String> {
        pixels::check_rows(
            self.data.len(),
            self.width as usize * 4,
            self.height as usize,
            self.stride,
        )
    }

    pub(crate) fn canvas(&self, rect: [i64; 4]) -> Result<Canvas, String> {
        if rect == self.full_rect() {
            return Ok(Canvas {
                width: self.width,
                height: self.height,
                rgb: pixels::to_rgb(&self.data, self.width, self.height, self.stride, self.format)?,
            });
        }
        let [x, y, w, h] = rect;
        let mut canvas = Canvas::black(w.max(1) as u32, h.max(1) as u32);
        self.paste(&mut canvas, [-x, -y], [0, 0, w, h])?;
        Ok(canvas)
    }
}
