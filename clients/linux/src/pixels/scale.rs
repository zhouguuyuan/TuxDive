//! 在源行上直接做整数盒式缩放。保留前三个通道的顺序，不读取行尾填充。

pub(crate) fn reduce<const C: usize>(data: &[u8], width: usize, height: usize, stride: usize, k: usize) -> Vec<u8> {
    #[cfg(target_arch = "x86_64")]
    if C == 4 && k == 2 && width >= 4 && std::is_x86_feature_detected!("ssse3") {
        // SAFETY: 已确认当前 CPU 支持 SSSE3。
        return unsafe { half_ssse3(data, width, height, stride) };
    }
    match k {
        2 => blocks::<C, 2>(data, width, height, stride),
        3 => blocks::<C, 3>(data, width, height, stride),
        4 => blocks::<C, 4>(data, width, height, stride),
        _ => unreachable!("unsupported box size"),
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn half_ssse3(data: &[u8], width: usize, height: usize, stride: usize) -> Vec<u8> {
    use std::arch::x86_64::*;

    // 重排成相邻像素的同色通道对，然后按行两两求和。每项最多 510，不会饱和。
    let order = _mm_setr_epi8(0, 4, 1, 5, 2, 6, 8, 12, 9, 13, 10, 14, -1, -1, -1, -1);
    let ones = _mm_set1_epi8(1);
    let mut out = Vec::with_capacity((width / 2) * (height / 2) * 3);
    for y in 0..height / 2 {
        let row = |i| data[i * stride..i * stride + width * 4].chunks_exact(16);
        let (mut upper, mut lower) = (row(2 * y), row(2 * y + 1));
        for (top, bottom) in upper.by_ref().zip(lower.by_ref()) {
            // SAFETY: 两个输入块均为完整的 16 字节，允许非对齐加载。
            let (a, b) = unsafe {
                (
                    _mm_loadu_si128(top.as_ptr().cast()),
                    _mm_loadu_si128(bottom.as_ptr().cast()),
                )
            };
            let pair = |p| _mm_maddubs_epi16(_mm_shuffle_epi8(p, order), ones);
            let mean = _mm_srli_epi16::<2>(_mm_add_epi16(pair(a), pair(b)));
            let packed = _mm_cvtsi128_si64(_mm_packus_epi16(mean, mean)).to_le_bytes();
            out.extend_from_slice(&packed[..6]);
        }
        // 行尾可能还够一个完整的 2×2 块，不能向下一行越界加载。
        let (a, b) = (upper.remainder(), lower.remainder());
        if a.len() >= 8 {
            for c in 0..3 {
                let sum = u16::from(a[c]) + u16::from(a[c + 4]) + u16::from(b[c]) + u16::from(b[c + 4]);
                out.push((sum / 4) as u8);
            }
        }
    }
    out
}

#[test]
fn packed_blocks_match_scalar_for_all_tails() {
    for width in 2..=41 {
        let stride = width * 4 + 7;
        let data: Vec<u8> = (0..stride * 9 - 7).map(|i| (i * 83 + i / 7) as u8).collect();
        let canvas = super::Canvas {
            width: width as u32,
            height: 9,
            rgb: super::to_rgb(&data, width as u32, 9, stride, super::PixelFormat::RGBX).unwrap(),
        };
        for k in 2..=4 {
            let expected = canvas.fit_width_scalar(k).rgb;
            assert_eq!(reduce::<4>(&data, width, 9, stride, k), expected, "width={width} k={k}");
        }
    }
}

fn blocks<const C: usize, const K: usize>(data: &[u8], width: usize, height: usize, stride: usize) -> Vec<u8> {
    let (w, h) = (width / K, height / K);
    let mut out = vec![0; w * h * 3];
    if out.is_empty() {
        return out;
    }
    // 按完整输出行分工，小帧与已有的 SSSE3 快路径不启动线程。
    let stripes = (width * height / 2_000_000).min(4).min(h);
    if stripes >= 2 {
        let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(stripes));
        if workers > 1
            && std::thread::scope(|scope| {
                let rows = h.div_ceil(workers);
                let mut parts = out.chunks_mut(rows * w * 3);
                let first = parts.next().unwrap();
                for (i, part) in parts.enumerate() {
                    let input = &data[(i + 1) * rows * K * stride..];
                    if std::thread::Builder::new()
                        .spawn_scoped(scope, move || {
                            block_rows::<C, K>(input, w, stride, part);
                        })
                        .is_err()
                    {
                        // 线程配额不足：作用域退出、已启动的线程结束后，再串行完成整帧。
                        return false;
                    }
                }
                block_rows::<C, K>(data, w, stride, first);
                true
            })
        {
            return out;
        }
    }
    block_rows::<C, K>(data, w, stride, &mut out);
    out
}

/// 只写输出中的一段连续行。调用方提供的 data 从对应的源行开始，
/// 因而局部变化无需重新计算前面或后面的缩放结果。
pub(crate) fn reduce_range<const C: usize>(data: &[u8], width: usize, stride: usize, k: usize, out: &mut [u8]) {
    let w = width / k;
    match k {
        2 => block_rows::<C, 2>(data, w, stride, out),
        3 => block_rows::<C, 3>(data, w, stride, out),
        4 => block_rows::<C, 4>(data, w, stride, out),
        _ => unreachable!("unsupported box size"),
    }
}

fn block_rows<const C: usize, const K: usize>(data: &[u8], w: usize, stride: usize, out: &mut [u8]) {
    for (y, dest) in out.chunks_exact_mut(w * 3).enumerate() {
        let rows = std::array::from_fn::<_, K, _>(|i| {
            let offset = (y * K + i) * stride;
            &data[offset..offset + w * K * C]
        });
        for (x, pixel) in dest.chunks_exact_mut(3).enumerate() {
            // 最大值 4×4×255，累加后只除一次，避免逐行取整造成色差。
            let mut sums = [0u16; 3];
            for row in rows {
                let block = &row[x * K * C..(x + 1) * K * C];
                for px in block.chunks_exact(C) {
                    for c in 0..3 {
                        sums[c] += u16::from(px[c]);
                    }
                }
            }
            pixel.copy_from_slice(&sums.map(|s| (s / (K * K) as u16) as u8));
        }
    }
}

#[test]
fn stripes_preserve_odd_edges_and_last_unpadded_row() {
    let (width, height) = (2081, 1927);
    let stride = width * 4 + 11;
    let data: Vec<_> = (0..stride * height - 11).map(|i| (i * 17 + i / 23) as u8).collect();
    let mut expected = vec![0; (width / 3) * (height / 3) * 3];
    block_rows::<4, 3>(&data, width / 3, stride, &mut expected);
    assert_eq!(reduce::<4>(&data, width, height, stride, 3), expected);
}

#[test]
#[ignore = "手动 release 基准：同倍率串行与分行缩放"]
fn stripe_cost() {
    fn compare<const C: usize, const K: usize>() {
        let (width, height) = (3840, 2160);
        let stride = width * C;
        let data: Vec<_> = (0..stride * height).map(|i| (i * 17 + i / 23) as u8).collect();
        super::compare_cost(
            &format!("4K channels={C} factor={K}"),
            ["serial", "striped"],
            |striped| {
                if striped {
                    blocks::<C, K>(&data, width, height, stride)
                } else {
                    let mut out = vec![0; (width / K) * (height / K) * 3];
                    block_rows::<C, K>(&data, width / K, stride, &mut out);
                    out
                }
            },
        );
    }
    compare::<3, 2>();
    compare::<3, 3>();
    compare::<4, 3>();
    compare::<4, 4>();
}
