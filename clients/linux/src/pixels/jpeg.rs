//! 只向量化行转换。编码器的全局 simd 特性还会更换 DCT，不能保证 JPEG 字节一致。
use jpeg_encoder::{ColorType, Encoder, ImageBuffer, JpegColorType, rgb_to_ycbcr};

#[cfg(target_os = "linux")]
mod turbo;

struct Rows<'a> {
    data: &'a [u8],
    width: u16,
    height: u16,
    stride: usize,
    color: ColorType,
}

pub(crate) fn encode(
    data: &[u8],
    width: u32,
    height: u32,
    stride: Option<usize>,
    color: ColorType,
    quality: u8,
) -> Result<Vec<u8>, String> {
    let rows = Rows::new(data, width, height, stride, color)?;
    #[cfg(target_os = "linux")]
    if quality == super::JPEG_QUALITY {
        if let Some(jpeg) = turbo::try_encode(&rows, quality) {
            return Ok(jpeg);
        }
    }
    encode_rust(rows, quality)
}

impl<'a> Rows<'a> {
    fn new(data: &'a [u8], width: u32, height: u32, stride: Option<usize>, color: ColorType) -> Result<Self, String> {
        let (Ok(width), Ok(height)) = (u16::try_from(width), u16::try_from(height)) else {
            return Err("frame too large for JPEG".into());
        };
        let channels = match color {
            ColorType::Rgb | ColorType::Bgr => 3,
            ColorType::Rgba | ColorType::Bgra => 4,
            _ => return Err("unsupported JPEG input layout".into()),
        };
        let row = usize::from(width) * channels;
        let stride = stride.unwrap_or(row);
        super::check_rows(data.len(), row, usize::from(height), stride)?;
        Ok(Self {
            data,
            width,
            height,
            stride,
            color,
        })
    }
}

fn encode_rust(rows: Rows<'_>, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    Encoder::new(&mut out, quality)
        .encode_image(rows)
        .map_err(|e| format!("jpeg: {e}"))?;
    Ok(out)
}

// 一次扩展三个平面，避免逐像素 push 的容量检查，让编译器向量化原库的整数公式。
#[inline(always)]
fn convert<const C: usize, const R: usize>(row: &[u8], planes: &mut [Vec<u8>; 4]) {
    let [y, cb, cr, _] = planes;
    let start = y.len();
    let end = start + row.len() / C;
    y.resize(end, 0);
    cb.resize(end, 0);
    cr.resize(end, 0);
    let dst = y[start..].iter_mut().zip(&mut cb[start..]).zip(&mut cr[start..]);
    for (((y, cb), cr), p) in dst.zip(row.chunks_exact(C)) {
        (*y, *cb, *cr) = rgb_to_ycbcr(p[R], p[1], p[2 - R]);
    }
}

impl Rows<'_> {
    #[inline(always)]
    fn fill(&self, y: u16, planes: &mut [Vec<u8>; 4]) {
        let row = &self.data[usize::from(y) * self.stride..];
        let w = usize::from(self.width);
        match self.color {
            ColorType::Rgb => convert::<3, 0>(&row[..w * 3], planes),
            ColorType::Bgr => convert::<3, 2>(&row[..w * 3], planes),
            ColorType::Rgba => convert::<4, 0>(&row[..w * 4], planes),
            ColorType::Bgra => convert::<4, 2>(&row[..w * 4], planes),
            _ => unreachable!(),
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn fill_avx2(&self, y: u16, planes: &mut [Vec<u8>; 4]) {
        self.fill(y, planes);
    }
}

impl ImageBuffer for Rows<'_> {
    fn get_jpeg_color_type(&self) -> JpegColorType {
        JpegColorType::Ycbcr
    }

    fn width(&self) -> u16 {
        self.width
    }

    fn height(&self) -> u16 {
        self.height
    }

    fn fill_buffers(&self, y: u16, planes: &mut [Vec<u8>; 4]) {
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: 已在本机检测 AVX2，无需在构建时限定 CPU。
            return unsafe { self.fill_avx2(y, planes) };
        }
        self.fill(y, planes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixels::{JPEG_QUALITY, compare_cost};
    use ColorType::{Bgr, Bgra, Rgb, Rgba};

    fn original(data: &[u8], w: u16, h: u16, color: ColorType) -> Vec<u8> {
        let mut out = Vec::new();
        Encoder::new(&mut out, JPEG_QUALITY).encode(data, w, h, color).unwrap();
        out
    }

    #[test]
    fn jpeg_matches_original_across_layouts_and_block_edges() {
        let mut seed = 1234567u32;
        for (w, h) in (1..=65u16).map(|w| (w, 1 + w % 23)).chain([(319, 181)]) {
            let bgra: Vec<u8> = (0..usize::from(w) * usize::from(h) * 4)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed >> 24) as u8
                })
                .collect();
            let rgb: Vec<_> = bgra.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
            let expected = original(&rgb, w, h, Rgb);
            for (color, channels, red) in [(Rgb, 3, 2), (Rgba, 4, 2), (Bgr, 3, 0), (Bgra, 4, 0)] {
                let mut data = Vec::new();
                for p in bgra.chunks_exact(4) {
                    data.extend_from_slice(&[p[red], p[1], p[2 - red], p[3]][..channels]);
                }
                let rows = Rows::new(&data, w.into(), h.into(), None, color).unwrap();
                let got = encode_rust(rows, JPEG_QUALITY).unwrap();
                assert!(got == expected, "{w}x{h} {color:?}");
            }
        }
    }

    #[test]
    fn strided_rows_exclude_neighbors_and_allow_missing_final_padding() {
        let data: Vec<_> = (0..97 * 4 * 2 - 7).map(|i| (i * 73) as u8).collect();
        let stride = 97 * 4;
        let crop = &data[5..];
        let mut packed = crop[..94 * 4].to_vec();
        packed.extend_from_slice(&crop[stride..]);
        let render =
            |data: &[u8], stride| Rows::new(data, 94, 2, Some(stride), Bgra).and_then(|r| encode_rust(r, JPEG_QUALITY));
        assert_eq!(render(crop, stride).unwrap(), original(&packed, 94, 2, Bgra));
        assert!(render(&crop[..crop.len() - 1], stride).is_err());
        assert!(render(crop, 94 * 4 - 1).is_err());
        assert!(render(crop, usize::MAX).is_err());
    }

    #[test]
    #[ignore = "手动 release 基准：直接比较原编码器与行输入，使用合成像素"]
    fn jpeg_rows_cost() {
        for (w, h, color, channels, flat) in [
            (960, 540, Bgr, 3, false),
            (1280, 720, Rgb, 3, false),
            (1920, 1080, Bgra, 4, false),
            (1920, 1080, Rgba, 4, true),
        ] {
            let data: Vec<_> = (0..w * h * channels)
                .map(|i| {
                    if flat {
                        ((i / w / channels / 32 + i % w / 50) * 20) as u8
                    } else {
                        (i * 73 + (i >> 5) * 17 + (i >> 13)) as u8
                    }
                })
                .collect();
            compare_cost(
                &format!("{w}x{h} {color:?} flat={flat}"),
                ["original", "rows"],
                |rows| {
                    if rows {
                        encode_rust(Rows::new(&data, w, h, None, color).unwrap(), JPEG_QUALITY).unwrap()
                    } else {
                        original(&data, w as u16, h as u16, color)
                    }
                },
            );
        }
    }
}
