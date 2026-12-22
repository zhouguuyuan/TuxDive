//! 可选的系统 TurboJPEG 2.x ABI。只共享库和函数指针，每次压缩独占一个句柄。
use std::ffi::{c_int, c_ulong, c_void};
use std::sync::{LazyLock, Once};

use libloading::Library;

use super::{ColorType, Rows};

type Handle = *mut c_void;
type Compress = unsafe extern "C" fn(
    Handle,
    *const u8,
    c_int,
    c_int,
    c_int,
    c_int,
    *mut *mut u8,
    *mut c_ulong,
    c_int,
    c_int,
    c_int,
) -> c_int;

struct Turbo {
    _library: Library,
    init: unsafe extern "C" fn() -> Handle,
    compress: Compress,
    free: unsafe extern "C" fn(*mut u8),
    destroy: unsafe extern "C" fn(Handle) -> c_int,
}

impl Turbo {
    fn load() -> Result<Self, libloading::Error> {
        // SAFETY: 系统动态加载器解析固定 SONAME，签名对应 turbojpeg.h；库与符号同寿命。
        unsafe {
            let library = Library::new("libturbojpeg.so.0")?;
            Ok(Self {
                init: *library.get(b"tjInitCompress")?,
                compress: *library.get(b"tjCompress2")?,
                free: *library.get(b"tjFree")?,
                destroy: *library.get(b"tjDestroy")?,
                _library: library,
            })
        }
    }

    fn encode(&self, rows: &Rows<'_>, quality: u8) -> Option<Vec<u8>> {
        let pitch = c_int::try_from(rows.stride).ok()?;
        let (w, h) = (c_int::from(rows.width), c_int::from(rows.height));
        if w == 0 || h == 0 || pitch.checked_mul(h).is_none() {
            return None;
        }
        // TJPF_RGB/BGR/RGBX/BGRX，第四个字节不参与编码。
        let format = match rows.color {
            ColorType::Rgb => 0,
            ColorType::Bgr => 1,
            ColorType::Rgba => 2,
            ColorType::Bgra => 3,
            _ => return None,
        };
        const TJSAMP_420: c_int = 2;
        let mut buffer = std::ptr::null_mut();
        let mut len = 0;
        // SAFETY: 上层已校验从裁剪起点到末行最后一个像素的长度。源只在同步调用期间借用。
        // 输出由库分配，复制后用同一库释放；错误也可能返回已分配的缓冲区。
        unsafe {
            let handle = (self.init)();
            if handle.is_null() {
                return None;
            }
            let status = (self.compress)(
                handle,
                rows.data.as_ptr(),
                w,
                pitch,
                h,
                format,
                &mut buffer,
                &mut len,
                TJSAMP_420,
                quality.into(),
                0,
            );
            (self.destroy)(handle);
            if buffer.is_null() {
                return None;
            }
            let result = (status == 0 && len > 0 && len <= isize::MAX as c_ulong)
                .then(|| std::slice::from_raw_parts(buffer, len as usize).to_vec());
            (self.free)(buffer);
            result
        }
    }
}

pub(super) fn try_encode(rows: &Rows<'_>, quality: u8) -> Option<Vec<u8>> {
    static CODEC: LazyLock<Option<Turbo>> = LazyLock::new(|| {
        if std::env::var_os("TUXDIVE_JPEG").as_deref() != Some(std::ffi::OsStr::new("turbo")) {
            return None;
        }
        match Turbo::load() {
            Ok(codec) => Some(codec),
            Err(_) => {
                eprintln!(
                    "Cannot load libturbojpeg.so.0; using Rust JPEG. Install libturbojpeg0 or unset TUXDIVE_JPEG."
                );
                None
            }
        }
    });
    static WARNING: Once = Once::new();
    let result = CODEC.as_ref()?.encode(rows, quality);
    if result.is_none() {
        WARNING.call_once(|| eprintln!("TurboJPEG could not encode a frame; using Rust JPEG for that frame."));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixels::{JPEG_QUALITY, encode_jpeg};

    #[test]
    #[ignore = "需要 TUXDIVE_JPEG=turbo 和系统 libturbojpeg.so.0"]
    fn turbo_layouts_and_selection() {
        let codec = Turbo::load().unwrap();
        let (width, height) = (321, 173);
        let mut reference = None;
        for (color, c, red) in [
            (ColorType::Rgb, 3, 0),
            (ColorType::Bgr, 3, 2),
            (ColorType::Rgba, 4, 0),
            (ColorType::Bgra, 4, 2),
        ] {
            let stride = width as usize * c + 7;
            let mut data = vec![99; stride * height as usize - 7];
            for (y, row) in data.chunks_mut(stride).enumerate() {
                for (x, p) in row[..width as usize * c].chunks_exact_mut(c).enumerate() {
                    p[red] = (x * 31) as u8;
                    p[1] = (y * 13) as u8;
                    p[2 - red] = (x ^ y) as u8;
                }
            }
            let rows = Rows::new(&data, width, height, Some(stride), color).unwrap();
            let output = codec.encode(&rows, JPEG_QUALITY).unwrap();
            assert!(output.starts_with(&[255, 216]) && output.ends_with(&[255, 217]));
            assert!(output == *reference.get_or_insert_with(|| output.clone()));
            assert!(output == encode_jpeg(&data, width, height, Some(stride), color, JPEG_QUALITY).unwrap());
            assert!(output != super::super::encode_rust(rows, JPEG_QUALITY).unwrap());
        }
    }
}
