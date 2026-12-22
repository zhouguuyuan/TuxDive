//! MIT-SHM: the X server writes the ZPixmap straight into a memfd this process
//! maps, instead of streaming the whole image through the socket. Reads the
//! same drawable, rectangle and layout as GetImage; any failure keeps GetImage.
use std::ffi::c_void;
use std::os::fd::{FromRawFd, OwnedFd};
use std::ptr::NonNull;

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xproto::ImageFormat;
use x11rb::rust_connection::RustConnection;

unsafe extern "C" {
    fn memfd_create(name: *const std::ffi::c_char, flags: u32) -> i32;
    fn ftruncate(fd: i32, length: i64) -> i32;
    fn mmap(addr: *mut c_void, length: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void;
    fn munmap(addr: *mut c_void, length: usize) -> i32;
}

struct Segment {
    id: shm::Seg,
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: the mapping is private to this Segment, which moves with its connection.
unsafe impl Send for Segment {}

impl Drop for Segment {
    fn drop(&mut self) {
        // SAFETY: ptr/len come from the successful mmap in `Segment::new`.
        unsafe { munmap(self.ptr.as_ptr().cast(), self.len) };
    }
}

impl Segment {
    fn new(conn: &RustConnection, len: usize) -> Option<Self> {
        const MFD_CLOEXEC: u32 = 1;
        const PROT_READ_WRITE: i32 = 3;
        const MAP_SHARED: i32 = 1;
        // SAFETY: C string literal; a valid fd is owned immediately.
        let raw = unsafe { memfd_create(c"tuxdive-x11".as_ptr(), MFD_CLOEXEC) };
        if raw < 0 {
            return None;
        }
        // SAFETY: raw is a fresh descriptor nobody else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: plain syscalls on our own descriptor; the result is checked.
        let ptr = unsafe {
            if ftruncate(raw, i64::try_from(len).ok()?) != 0 {
                return None;
            }
            mmap(std::ptr::null_mut(), len, PROT_READ_WRITE, MAP_SHARED, raw, 0)
        };
        if ptr as isize == -1 {
            return None;
        }
        let segment = Segment {
            id: conn.generate_id().ok()?,
            ptr: NonNull::new(ptr.cast())?,
            len,
        };
        // The mapping outlives the descriptor, which goes to the server.
        conn.shm_attach_fd(segment.id, fd, false).ok()?.check().ok()?;
        Some(segment)
    }
}

#[derive(Default)]
pub(super) struct Shm {
    usable: Option<bool>,
    segment: Option<Segment>,
}

impl Shm {
    fn usable(&mut self, conn: &RustConnection) -> bool {
        *self.usable.get_or_insert_with(|| {
            conn.extension_information(shm::X11_EXTENSION_NAME)
                .ok()
                .flatten()
                .is_some()
                && conn
                    .shm_query_version()
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .is_some_and(|v| (v.major_version, v.minor_version) >= (1, 2))
        })
    }

    /// `(depth, visual, bytes)` as GetImage returns them, or None to use GetImage.
    pub fn image(
        &mut self,
        conn: &RustConnection,
        drawable: u32,
        [x, y]: [i16; 2],
        [w, h]: [u16; 2],
    ) -> Option<(u8, u32, Vec<u8>)> {
        if !self.usable(conn) {
            return None;
        }
        // Upper bound: 32 bits per pixel, rows padded to 32 bits.
        let need = usize::from(w) * 4 * usize::from(h);
        if self.segment.as_ref().is_none_or(|s| s.len < need) {
            if let Some(old) = self.segment.take() {
                let _ = conn.shm_detach(old.id);
            }
            // Grow in whole MiB so small size changes do not reattach.
            self.segment = Segment::new(conn, need.max(1).next_multiple_of(1 << 20));
            if self.segment.is_none() {
                // Remote displays or servers that cannot map our memfd.
                self.usable = Some(false);
                return None;
            }
        }
        let s = self.segment.as_ref()?;
        let format = u8::from(ImageFormat::Z_PIXMAP);
        let r = conn
            .shm_get_image(drawable, x, y, w, h, !0, format, s.id, 0)
            .ok()?
            .reply()
            .ok()?;
        let size = usize::try_from(r.size).ok()?;
        if size > s.len {
            return None;
        }
        let mut data = Vec::with_capacity(size);
        // SAFETY: the reply means the server finished writing these bytes and
        // does not touch the segment again until our next request.
        unsafe {
            std::ptr::copy_nonoverlapping(s.ptr.as_ptr(), data.as_mut_ptr(), size);
            data.set_len(size);
        }
        Some((r.depth, r.visual, data))
    }
}

#[cfg(test)]
mod tests {
    use super::super::X11;
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::*;
    use x11rb::wrapper::ConnectionExt as _;

    fn pair() -> (X11, X11) {
        assert_eq!(
            std::env::var("FREEFALL_LINUX_E2E").as_deref(),
            Ok("1"),
            "isolated X server only"
        );
        let shared = X11::connect().unwrap();
        let plain = X11::connect().unwrap();
        plain.shm.borrow_mut().usable = Some(false);
        (shared, plain)
    }

    #[test]
    #[ignore = "requires an isolated Xvfb server (24- or 16-bit)"]
    fn shared_reads_match_get_image() {
        let (shared, plain) = pair();
        let c = &shared.conn;
        let id = c.generate_id().unwrap();
        let aux = CreateWindowAux::new().override_redirect(1);
        c.create_window(
            0,
            id,
            shared.root,
            37,
            21,
            333,
            77,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &aux,
        )
        .unwrap();
        c.map_window(id).unwrap();
        let gc = c.generate_id().unwrap();
        c.create_gc(gc, id, &CreateGCAux::new()).unwrap();
        for (i, color) in [0x00ff_2010, 0x0010_ff20, 0x0020_10ff, 0x00ab_cdef]
            .into_iter()
            .enumerate()
        {
            c.change_gc(gc, &ChangeGCAux::new().foreground(color)).unwrap();
            let r = Rectangle {
                x: i as i16 * 83,
                y: i as i16 * 7,
                width: 91,
                height: 63,
            };
            c.poly_fill_rectangle(id, gc, &[r]).unwrap().check().unwrap();
        }
        c.sync().unwrap();
        let visual = c.setup().roots[shared.screen].root_visual;
        // Odd widths, both screen edges, a window drawable, and the same size twice.
        for (drawable, at, size) in [
            (shared.root, [0, 0], [1280, 800]),
            (shared.root, [37, 21], [333, 77]),
            (shared.root, [1, 1], [3, 1]),
            (id, [0, 0], [333, 77]),
            (id, [5, 3], [101, 9]),
            (shared.root, [0, 0], [1280, 800]),
        ] {
            let a = shared.image(drawable, visual, at[0], at[1], size[0], size[1]).unwrap();
            let b = plain.image(drawable, visual, at[0], at[1], size[0], size[1]).unwrap();
            assert_eq!(
                (a.width, a.height, a.stride, a.format),
                (b.width, b.height, b.stride, b.format)
            );
            assert_eq!(a.data, b.data, "{at:?} {size:?}");
            assert_eq!(a.data.len(), a.stride * size[1] as usize);
        }
        assert!(shared.shm.borrow().segment.is_some(), "MIT-SHM was not used");
        // Outside a window: both report the server's error, never other pixels.
        assert!(shared.image(id, visual, 300, 0, 100, 10).is_err());
        assert!(plain.image(id, visual, 300, 0, 100, 10).is_err());
        assert!(shared.image(shared.root, visual, 0, 0, 64, 64).is_ok());
    }

    #[test]
    #[ignore = "release: an isolated Xvfb at least 3840x2160"]
    fn shared_read_cost() {
        let (shared, plain) = pair();
        let visual = shared.conn.setup().roots[shared.screen].root_visual;
        for (label, w, h) in [("1080p", 1920, 1080), ("4K", 3840, 2160)] {
            crate::pixels::compare_cost(&format!("X11 root {label}"), ["GetImage", "MIT-SHM"], |shm| {
                let x = if shm { &shared } else { &plain };
                x.image(x.root, visual, 0, 0, w, h).unwrap().data
            });
        }
    }
}
