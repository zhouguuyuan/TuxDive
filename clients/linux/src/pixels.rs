//! Pixels: X11 ZPixmap (or PipeWire BGRx/RGBx) rows to RGB, a black canvas
//! that only the target's windows are pasted on (Private mode), downscaling
//! and JPEG. Pure, so it is tested on any OS.

#[cfg(target_os = "linux")]
pub(crate) mod damage;
#[cfg(target_os = "linux")]
mod raw;
#[cfg(target_os = "linux")]
pub use raw::RawFrame;
pub(crate) mod scale;

/// How one pixel is laid out in the source image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelFormat {
    /// 每个像素的存储位数，非色深。X11 的 15/16 位通常占 16 位，24 位也可能占 32 位。
    pub bits_per_pixel: u8,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
    /// Image byte order: true for LSBFirst (little endian).
    pub lsb_first: bool,
}

impl PixelFormat {
    pub const RGB: Self = Self {
        bits_per_pixel: 24,
        ..Self::RGBX
    };
    pub const BGR: Self = Self {
        bits_per_pixel: 24,
        ..Self::BGRX
    };

    /// The common X11 TrueColor layout on little-endian machines (BGRX bytes).
    pub const BGRX: PixelFormat = PixelFormat {
        bits_per_pixel: 32,
        red_mask: 0x00ff_0000,
        green_mask: 0x0000_ff00,
        blue_mask: 0x0000_00ff,
        lsb_first: true,
    };
    /// PipeWire `RGBx` / `RGBA` (bytes R, G, B, X).
    pub const RGBX: PixelFormat = PixelFormat {
        bits_per_pixel: 32,
        red_mask: 0x0000_00ff,
        green_mask: 0x0000_ff00,
        blue_mask: 0x00ff_0000,
        lsb_first: true,
    };
}

fn channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = (mask >> shift).count_ones();
    let v = (pixel & mask) >> shift;
    if bits >= 8 {
        (v >> (bits - 8)) as u8
    } else {
        ((v * 255) / ((1 << bits) - 1)) as u8
    }
}

/// 最后一行只需包含有效像素，不要求尾部填充。
pub(crate) fn check_rows(len: usize, row: usize, height: usize, stride: usize) -> Result<(), String> {
    let last = stride.checked_mul(height.saturating_sub(1)).ok_or("short image")?;
    if stride < row || len < row || last > len - row {
        return Err("short image".into());
    }
    Ok(())
}

/// Rows of `stride` bytes to tightly packed RGB.
pub fn to_rgb(data: &[u8], width: u32, height: u32, stride: usize, f: PixelFormat) -> Result<Vec<u8>, String> {
    let bytes = match f.bits_per_pixel {
        32 => 4,
        24 => 3,
        // X11 TrueColor 的 RGB565 / RGB555 共用掩码转换；不能把调色板索引当颜色。
        16 if [f.red_mask, f.green_mask, f.blue_mask]
            .iter()
            .all(|&m| m != 0 && m <= 0xffff)
            && f.red_mask & f.green_mask == 0
            && (f.red_mask | f.green_mask) & f.blue_mask == 0 =>
        {
            2
        }
        other => return Err(format!("unsupported pixel size or masks: {other} bits")),
    };
    let (w, h) = (width as usize, height as usize);
    check_rows(data.len(), w * bytes, h, stride)?;
    if matches!(f, PixelFormat::RGB | PixelFormat::BGR) {
        let mut out = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            let row = &data[y * stride..y * stride + w * 3];
            if f == PixelFormat::RGB {
                out.extend_from_slice(row);
            } else {
                for px in row.chunks_exact(3) {
                    out.extend_from_slice(&[px[2], px[1], px[0]]);
                }
            }
        }
        return Ok(out);
    }
    if matches!(f, PixelFormat::BGRX | PixelFormat::RGBX) {
        let mut out = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            packed_row(&data[y * stride..y * stride + w * 4], f, |rgb| {
                out.extend_from_slice(rgb)
            });
        }
        return Ok(out);
    }
    let mut out = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        let row = &data[y * stride..y * stride + w * bytes];
        for px in row.chunks_exact(bytes) {
            let mut v = 0u32;
            for (i, b) in px.iter().enumerate() {
                let shift = if f.lsb_first { 8 * i } else { 8 * (bytes - 1 - i) };
                v |= (*b as u32) << shift;
            }
            out.extend_from_slice(&[
                channel(v, f.red_mask),
                channel(v, f.green_mask),
                channel(v, f.blue_mask),
            ]);
        }
    }
    Ok(out)
}

// 同一个像素重排器既能追加到紧凑 RGB 缓冲区，也能写到黑底画布的授权区间。
fn packed_row(row: &[u8], format: PixelFormat, mut write: impl FnMut(&[u8])) {
    #[cfg(target_arch = "x86_64")]
    let row = if row.len() >= 16 && std::is_x86_feature_detected!("ssse3") {
        // SAFETY: 已在当前 CPU 上检查目标指令集。
        unsafe { packed_ssse3(row, format, &mut write) }
    } else {
        row
    };
    for p in row.chunks_exact(4) {
        if format == PixelFormat::BGRX {
            write(&[p[2], p[1], p[0]]);
        } else {
            write(&p[..3]);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn packed_ssse3<'a>(row: &'a [u8], format: PixelFormat, write: &mut impl FnMut(&[u8])) -> &'a [u8] {
    use std::arch::x86_64::{_mm_loadu_si128, _mm_setr_epi8, _mm_shuffle_epi8};

    let order = if format == PixelFormat::BGRX {
        _mm_setr_epi8(2, 1, 0, 6, 5, 4, 10, 9, 8, 14, 13, 12, -1, -1, -1, -1)
    } else {
        _mm_setr_epi8(0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, -1, -1, -1, -1)
    };
    let mut blocks = row.chunks_exact(16);
    for block in blocks.by_ref() {
        // SAFETY: 每块恰有 16 字节，允许非对齐读取；重排结果和字节数组等宽，所有位型有效。
        let rgb: [u8; 16] = unsafe {
            let packed = _mm_loadu_si128(block.as_ptr().cast());
            std::mem::transmute(_mm_shuffle_epi8(packed, order))
        };
        write(&rgb[..12]);
    }
    blocks.remainder()
}

/// X11 scanline length in bytes for a ZPixmap row.
pub fn x11_stride(width: u32, bits_per_pixel: u8, scanline_pad: u8) -> usize {
    let bits = width as usize * bits_per_pixel as usize;
    let pad = scanline_pad.max(8) as usize;
    bits.div_ceil(pad) * pad / 8
}

/// An RGB image. Private-mode frames start black: only the target's pixels
/// are pasted in, so nothing else can show.
#[derive(Debug, Clone, PartialEq)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

impl Canvas {
    pub fn black(width: u32, height: u32) -> Canvas {
        Canvas {
            width,
            height,
            rgb: vec![0; width as usize * height as usize * 3],
        }
    }

    /// Paste `src` (RGB, `sw` x `sh`) with its top-left at (`dx`, `dy`) in
    /// canvas pixels, writing only inside `clip` (`[x, y, w, h]`, canvas
    /// pixels). Returns the number of pixels written.
    pub fn paste(&mut self, src: &[u8], sw: u32, sh: u32, dx: i64, dy: i64, clip: [i64; 4]) -> usize {
        if src.len() < sw as usize * sh as usize * 3 {
            return 0;
        }
        self.paste_rows([sw, sh], [dx, dy], clip, |x, y, dst| {
            let s = (y * sw as usize + x) * 3;
            dst.copy_from_slice(&src[s..s + dst.len()]);
        })
    }

    fn paste_rows(
        &mut self,
        [sw, sh]: [u32; 2],
        [dx, dy]: [i64; 2],
        clip: [i64; 4],
        mut write: impl FnMut(usize, usize, &mut [u8]),
    ) -> usize {
        let x1 = dx.max(clip[0]).max(0);
        let y1 = dy.max(clip[1]).max(0);
        let x2 = (dx + sw as i64).min(clip[0] + clip[2]).min(self.width as i64);
        let y2 = (dy + sh as i64).min(clip[1] + clip[3]).min(self.height as i64);
        if x2 <= x1 || y2 <= y1 {
            return 0;
        }
        let n = (x2 - x1) as usize;
        for y in y1..y2 {
            let d = ((y as usize) * self.width as usize + x1 as usize) * 3;
            write((x1 - dx) as usize, (y - dy) as usize, &mut self.rgb[d..d + n * 3]);
        }
        n * (y2 - y1) as usize
    }

    /// Box-average down by an integer factor so the width is at most `max_w`.
    pub fn fit_width(self, max_w: u32) -> Canvas {
        let k = scale_factor(self.width, max_w);
        if k == 1 {
            return self;
        }
        if (2..=4).contains(&k) {
            let (w, h) = (self.width as usize / k, self.height as usize / k);
            let rgb = scale::reduce::<3>(
                &self.rgb,
                self.width as usize,
                self.height as usize,
                self.width as usize * 3,
                k,
            );
            return Canvas {
                width: w as u32,
                height: h as u32,
                rgb,
            };
        }
        self.fit_width_scalar(k)
    }

    /// 非常用倍率的原始算法，也是逐字节对照基线。
    pub(crate) fn fit_width_scalar(&self, k: usize) -> Canvas {
        let (w, h) = (self.width as usize / k, self.height as usize / k);
        let mut rgb = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let mut sum = [0u32; 3];
                for yy in 0..k {
                    let row = (y * k + yy) * self.width as usize;
                    for xx in 0..k {
                        let p = (row + x * k + xx) * 3;
                        for (s, v) in sum.iter_mut().zip(&self.rgb[p..p + 3]) {
                            *s += *v as u32;
                        }
                    }
                }
                let d = (y * w + x) * 3;
                for (out, s) in rgb[d..d + 3].iter_mut().zip(sum) {
                    *out = (s / (k * k) as u32) as u8;
                }
            }
        }
        Canvas {
            width: w as u32,
            height: h as u32,
            rgb,
        }
    }

    pub fn jpeg(&self, quality: u8) -> Result<Vec<u8>, String> {
        encode_jpeg(
            &self.rgb,
            self.width,
            self.height,
            jpeg_encoder::ColorType::Rgb,
            quality,
        )
    }
}

pub(crate) fn scale_factor(width: u32, max_w: u32) -> usize {
    if width <= max_w || max_w == 0 {
        1
    } else {
        width.div_ceil(max_w) as usize
    }
}

pub(crate) fn encode_jpeg(
    data: &[u8],
    width: u32,
    height: u32,
    color: jpeg_encoder::ColorType,
    quality: u8,
) -> Result<Vec<u8>, String> {
    let (Ok(w), Ok(h)) = (u16::try_from(width), u16::try_from(height)) else {
        return Err("frame too large for JPEG".into());
    };
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, quality)
        .encode(data, w, h, color)
        .map_err(|e| format!("jpeg: {e}"))?;
    Ok(out)
}

/// Global points `[x, y, w, h]` to canvas pixels for a canvas showing `region`.
pub fn to_canvas(rect: [f64; 4], region: [f64; 4], size: [u32; 2]) -> [i64; 4] {
    let sx = size[0] as f64 / region[2];
    let sy = size[1] as f64 / region[3];
    let x = ((rect[0] - region[0]) * sx).round() as i64;
    let y = ((rect[1] - region[1]) * sy).round() as i64;
    [x, y, (rect[2] * sx).round() as i64, (rect[3] * sy).round() as i64]
}

/// Frames wider than this are scaled down before encoding, unless
/// `--max-width` says otherwise (`set_frame_width`).
pub const MAX_FRAME_WIDTH: u32 = 1920;

/// The width cap this run uses: MAX_FRAME_WIDTH, or `--max-width N`. A slow
/// model on this computer answers much sooner with smaller screenshots
/// (public #1225). `Canvas::fit_width` scales by a whole factor, so 1280 on a
/// 1920-wide screen sends 960 px.
static FRAME_WIDTH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(MAX_FRAME_WIDTH);

pub fn frame_width() -> u32 {
    FRAME_WIDTH.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_frame_width(width: u32) {
    FRAME_WIDTH.store(width, std::sync::atomic::Ordering::Relaxed);
}
pub const JPEG_QUALITY: u8 = 70;

#[cfg(test)]
pub(crate) fn compare_cost<T: PartialEq>(label: &str, paths: [&str; 2], mut render: impl FnMut(bool) -> T) {
    assert!(render(true) == render(false), "{label} 输出不一致");
    let mut samples = [Vec::new(), Vec::new()];
    for i in 0..21 {
        for slot in [i % 2, 1 - i % 2] {
            let start = std::time::Instant::now();
            std::hint::black_box(render(slot == 1));
            samples[slot].push(start.elapsed());
        }
    }
    for (path, mut times) in paths.into_iter().zip(samples) {
        times.sort_unstable();
        println!("{label} {path} median={:?} p95={:?}", times[10], times[19]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_layouts_ignore_alpha_and_padding_between_rows() {
        let data = [
            1, 2, 3, 91, 4, 5, 6, 92, 81, 82, 83, // two pixels and three padding bytes
            7, 8, 9, 93, 10, 11, 12, 94, // no padding after the last row
        ];
        for (format, expected) in [
            (PixelFormat::BGRX, [3, 2, 1, 6, 5, 4, 9, 8, 7, 12, 11, 10]),
            (PixelFormat::RGBX, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]),
        ] {
            assert_eq!(to_rgb(&data, 2, 2, 11, format).unwrap(), expected);
            assert_eq!(to_rgb(&data, 2, 1, 11, format).unwrap(), expected[..6]);
            assert!(to_rgb(&[], 0, 2, 0, format).unwrap().is_empty());
            assert!(to_rgb(&data[..18], 2, 2, 11, format).is_err());
            assert!(to_rgb(&data, 2, 2, 7, format).is_err());
        }
    }

    #[test]
    fn packed_rows_match_scalar_for_every_tail_and_unaligned_start() {
        for format in [PixelFormat::BGRX, PixelFormat::RGBX] {
            for w in 1..=35 {
                for pad in [0, 1, 7] {
                    let stride = 4 * w + pad;
                    let data: Vec<_> = (0..3 * stride - pad + 1).map(|i| (i * 73 + i / 7) as u8).collect();
                    let src = &data[1..];
                    let mut expected = Vec::new();
                    for row in src.chunks(stride) {
                        expected.extend(row[..w * 4].chunks_exact(4).flat_map(|p| match format {
                            PixelFormat::BGRX => [p[2], p[1], p[0]],
                            _ => [p[0], p[1], p[2]],
                        }));
                    }
                    assert_eq!(to_rgb(src, w as u32, 3, stride, format).unwrap(), expected);
                    assert!(to_rgb(&src[..src.len() - 1], w as u32, 3, stride, format).is_err());
                }
            }
        }
    }

    #[test]
    fn packed_bgr_keeps_its_three_byte_pixels() {
        let bgr = PixelFormat {
            bits_per_pixel: 24,
            ..PixelFormat::BGRX
        };
        assert_eq!(to_rgb(&[1, 2, 3, 4, 5, 6], 2, 1, 6, bgr).unwrap(), [3, 2, 1, 6, 5, 4]);
    }

    #[test]
    fn x11_true_color_16_handles_endianness_and_last_unpadded_pixel() {
        for (red, green) in [(0xf800, 0x07e0), (0x7c00, 0x03e0)] {
            for lsb_first in [true, false] {
                let format = PixelFormat {
                    bits_per_pixel: 16,
                    red_mask: red,
                    green_mask: green,
                    blue_mask: 31,
                    lsb_first,
                };
                let bytes: Vec<_> = [red, green, 31, 0xffff, red | green, 0, 31]
                    .into_iter()
                    .flat_map(|v| {
                        if lsb_first {
                            (v as u16).to_le_bytes()
                        } else {
                            (v as u16).to_be_bytes()
                        }
                    })
                    .collect();
                assert_eq!(
                    to_rgb(&bytes, 3, 2, 8, format).unwrap(),
                    [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0, 0, 0, 0, 0, 0, 255]
                );
                assert!(to_rgb(&bytes[..13], 3, 2, 8, format).is_err());
            }
        }
    }

    #[test]
    fn converts_x11_and_pipewire_layouts() {
        // Two BGRX pixels: red, then blue; 4 bytes of row padding.
        let data = [0, 0, 255, 0, 255, 0, 0, 0, 9, 9, 9, 9];
        assert_eq!(
            to_rgb(&data, 2, 1, 12, PixelFormat::BGRX).unwrap(),
            vec![255, 0, 0, 0, 0, 255]
        );
        let rgbx = [10, 20, 30, 0];
        assert_eq!(to_rgb(&rgbx, 1, 1, 4, PixelFormat::RGBX).unwrap(), vec![10, 20, 30]);
        let msb = PixelFormat {
            lsb_first: false,
            ..PixelFormat::BGRX
        };
        assert_eq!(to_rgb(&[0, 1, 2, 3], 1, 1, 4, msb).unwrap(), vec![1, 2, 3]);
        let rgb565 = PixelFormat {
            bits_per_pixel: 32,
            red_mask: 0xf800,
            green_mask: 0x07e0,
            blue_mask: 0x1f,
            lsb_first: true,
        };
        assert_eq!(
            to_rgb(&[0xff, 0xff, 0, 0], 1, 1, 4, rgb565).unwrap(),
            vec![255, 255, 255]
        );
        assert!(
            to_rgb(&data, 4, 1, 12, PixelFormat::BGRX).is_err(),
            "row longer than the stride"
        );
        assert!(to_rgb(&data, 3, 2, 12, PixelFormat::BGRX).is_err(), "short image");
        assert!(
            to_rgb(
                &data,
                1,
                1,
                4,
                PixelFormat {
                    bits_per_pixel: 16,
                    ..PixelFormat::BGRX
                }
            )
            .is_err()
        );
        assert_eq!(x11_stride(3, 32, 32), 12);
        assert_eq!(x11_stride(3, 24, 32), 12);
    }

    #[test]
    fn paste_writes_only_inside_the_clip() {
        let mut c = Canvas::black(4, 4);
        let white = vec![255u8; 3 * 3 * 3];
        // A 3x3 window at (1,1), but only its top-left 2x2 is the target's.
        assert_eq!(c.paste(&white, 3, 3, 1, 1, [1, 1, 2, 2]), 4);
        let lit: Vec<usize> = (0..16).filter(|i| c.rgb[i * 3] == 255).collect();
        assert_eq!(lit, vec![5, 6, 9, 10]);
        assert_eq!(c.paste(&white, 3, 3, 10, 10, [0, 0, 4, 4]), 0, "outside the canvas");
        assert_eq!(c.paste(&white[..5], 3, 3, 0, 0, [0, 0, 4, 4]), 0, "short source");
    }

    #[test]
    fn scaling_matches_scalar_on_odd_edges_and_empty_output() {
        for k in 2..=5 {
            for (width, height) in [(k * 3 - 1, k * 2 + 1), (k * 3 - 1, k - 1)] {
                let rgb: Vec<_> = (0..width * height * 3).map(|i| (i * 37 + i / 11) as u8).collect();
                let canvas = Canvas {
                    width: width as u32,
                    height: height as u32,
                    rgb,
                };
                let expected = canvas.fit_width_scalar(k);
                let actual = canvas.fit_width(3);
                assert_eq!(actual, expected, "factor={k}, size={width}x{height}");
            }
        }
    }

    #[test]
    #[ignore = "手动 release 基准：只测 RGB 画布缩放，不计克隆和编码"]
    fn canvas_scale_cost() {
        for (width, height, max_w) in [(1920, 1080, 960), (3840, 2160, 1280), (3840, 2160, 960)] {
            let rgb = (0..width * height * 3).map(|i| (i * 37 + i / 11) as u8).collect();
            let canvas = Canvas {
                width: width as u32,
                height: height as u32,
                rgb,
            };
            let k = scale_factor(canvas.width, max_w);
            compare_cost(&format!("{width}x{height} k={k}"), ["scalar", "blocks"], |fast| {
                if fast {
                    scale::reduce::<3>(&canvas.rgb, width, height, width * 3, k)
                } else {
                    canvas.fit_width_scalar(k).rgb
                }
            });
        }
    }

    #[test]
    fn downscales_and_encodes_jpeg() {
        let mut c = Canvas::black(8, 4);
        c.rgb.iter_mut().step_by(3).for_each(|r| *r = 200);
        let small = c.fit_width(4);
        assert_eq!((small.width, small.height, small.rgb[0]), (4, 2, 200));
        let jpeg = small.jpeg(JPEG_QUALITY).unwrap();
        assert_eq!(&jpeg[..2], &[0xff, 0xd8]);
        assert_eq!(
            to_canvas([110.0, 120.0, 50.0, 40.0], [100.0, 100.0, 200.0, 100.0], [400, 200]),
            [20, 40, 100, 80]
        );
    }
}
