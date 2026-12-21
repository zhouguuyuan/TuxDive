//! Frames of a portal ScreenCast stream from PipeWire (Linux, `pipewire`
//! feature). The PipeWire loop runs on its own thread and keeps the newest
//! frame; capture takes a copy when it needs one.
//!
//! Packed 24/32-bit RGB is offered twice: first without a modifier, which
//! compositors answer with shared-memory buffers, then the same with the
//! linear DMA-BUF modifier, for compositors such as niri that only share
//! DMA-BUFs and require a modifier (public #1495). A linear DMA-BUF is mapped
//! read-only and copied; tiled layouts are never offered, since the CPU
//! cannot read them as rows of pixels. If no format matches, the stream's
//! error stops capture at once.
//!
//! Building this feature requires libpipewire-0.3 and clang.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::param::video::VideoFormat;
use pw::spa::pod::Pod;

use crate::pixels::PixelFormat;
use crate::pixels::damage::Damage;
use crate::portal::{FIRST_FRAME_TIMEOUT, Link, RemoteNode, Stream, link_target, stream_failed, wait_for_first_frame};
use crate::portal_dbus::{FrameSource, PublishedFrame};

// 读者在锁内只复制引用；像素仍在归还 PipeWire 缓冲区之前独立持有。
type Latest = Arc<Mutex<Option<Arc<PublishedFrame>>>>;

// Spelled out: the `pw::keys` constants for these sit behind newer
// pipewire-rs version features than this crate enables.
const OBJECT_SERIAL: &str = "object.serial";
const TARGET_OBJECT: &str = "target.object";
/// WirePlumber links a stream whose target is missing to the default
/// source (a camera, for video) unless told not to.
const DONT_FALLBACK: &str = "node.dont-fallback";
const DONT_RECONNECT: &str = "node.dont-reconnect";
/// `DRM_FORMAT_MOD_LINEAR`: rows of pixels, the only DMA-BUF layout read here.
const MOD_LINEAR: i64 = 0;
/// `SPA_VIDEO_FLAG_MODIFIER`: the negotiated format carries a modifier.
/// Spelled out: libspa's constant sits behind a version feature.
const VIDEO_FLAG_MODIFIER: u32 = 1 << 2;

pub struct PipeWireFrames {
    latest: Latest,
    stop: pw::channel::Sender<()>,
}

impl FrameSource for PipeWireFrames {
    fn latest(&self) -> Option<Arc<PublishedFrame>> {
        self.latest.lock().ok()?.clone()
    }
}

impl Drop for PipeWireFrames {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

// 协商和读取共用一张有序表。前置填充字节以反向字节序读取；210LE 使用实际的 10 位掩码。
const XRGB: PixelFormat = PixelFormat {
    lsb_first: false,
    ..PixelFormat::BGRX
};
const XBGR: PixelFormat = PixelFormat {
    lsb_first: false,
    ..PixelFormat::RGBX
};
const XRGB10: PixelFormat = PixelFormat {
    red_mask: 0x3ff0_0000,
    green_mask: 0x000f_fc00,
    blue_mask: 0x0000_03ff,
    ..PixelFormat::BGRX
};
const XBGR10: PixelFormat = PixelFormat {
    red_mask: XRGB10.blue_mask,
    blue_mask: XRGB10.red_mask,
    ..XRGB10
};
const FORMATS: &[(VideoFormat, PixelFormat)] = &[
    (VideoFormat::BGRx, PixelFormat::BGRX),
    (VideoFormat::BGRA, PixelFormat::BGRX),
    (VideoFormat::RGBx, PixelFormat::RGBX),
    (VideoFormat::RGBA, PixelFormat::RGBX),
    (VideoFormat::RGB, PixelFormat::RGB),
    (VideoFormat::BGR, PixelFormat::BGR),
    (VideoFormat::xRGB, XRGB),
    (VideoFormat::ARGB, XRGB),
    (VideoFormat::xBGR, XBGR),
    (VideoFormat::ABGR, XBGR),
    (VideoFormat::xRGB_210LE, XRGB10),
    (VideoFormat::ARGB_210LE, XRGB10),
    (VideoFormat::xBGR_210LE, XBGR10),
    (VideoFormat::ABGR_210LE, XBGR10),
];

fn layout(f: VideoFormat) -> Option<PixelFormat> {
    FORMATS.iter().find(|(id, _)| *id == f).map(|&(_, layout)| layout)
}

// SPA 步长为有符号数。反向存储不能按正序猜测，末行则不要求尾部填充。
fn frame_layout([w, h]: [u32; 2], format: PixelFormat, stride: i32) -> Option<(usize, usize)> {
    let row = (w as usize).checked_mul(usize::from(format.bits_per_pixel / 8))?;
    let stride = if stride == 0 {
        row
    } else {
        usize::try_from(stride).ok()?
    };
    if row == 0 || stride < row {
        return None;
    }
    let needed = stride.checked_mul(h.checked_sub(1)? as usize)?.checked_add(row)?;
    Some((stride, needed))
}

/// Copies `len` bytes at `offset` out of a DMA-BUF, mapped read-only and
/// bracketed by `DMA_BUF_IOCTL_SYNC` so the GPU's writes are visible.
/// `PW_STREAM_FLAG_MAP_BUFFERS` maps no DMA-BUF, so `Data::data` is `None`
/// for them. `max` is the buffer's size as PipeWire gives it (0: unknown).
/// From public #1496 by pdl-clay.
fn read_dmabuf(fd: i32, offset: usize, len: usize, max: usize) -> Option<Vec<u8>> {
    const PROT_READ: i32 = 1;
    const MAP_SHARED: i32 = 1;
    const MAP_FAILED: *mut std::ffi::c_void = !0usize as *mut std::ffi::c_void;
    const DMA_BUF_IOCTL_SYNC: std::ffi::c_ulong = 0x4008_6200;
    const DMA_BUF_SYNC_READ: u64 = 1 << 0;
    const DMA_BUF_SYNC_END: u64 = 1 << 2;

    #[repr(C)]
    struct DmaBufSync {
        flags: u64,
    }

    unsafe extern "C" {
        fn mmap(
            addr: *mut std::ffi::c_void,
            length: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: i64,
        ) -> *mut std::ffi::c_void;
        fn munmap(addr: *mut std::ffi::c_void, length: usize) -> i32;
        fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
    }

    let map_len = offset.checked_add(len)?;
    if fd < 0 || len == 0 || (max > 0 && map_len > max) {
        return None;
    }
    // SAFETY: fd is the buffer's descriptor, valid while process() runs.
    // The mapping is read-only, at most the buffer's size (the kernel
    // refuses a longer DMA-BUF mapping), and unmapped before returning.
    unsafe {
        let ptr = mmap(std::ptr::null_mut(), map_len, PROT_READ, MAP_SHARED, fd, 0);
        if ptr == MAP_FAILED {
            return None;
        }
        let mut sync = DmaBufSync {
            flags: DMA_BUF_SYNC_READ,
        };
        let _ = ioctl(fd, DMA_BUF_IOCTL_SYNC, &mut sync);
        let bytes = std::slice::from_raw_parts((ptr as *const u8).add(offset), len).to_vec();
        sync.flags = DMA_BUF_SYNC_READ | DMA_BUF_SYNC_END;
        let _ = ioctl(fd, DMA_BUF_IOCTL_SYNC, &mut sync);
        munmap(ptr, map_len);
        Some(bytes)
    }
}

/// One `EnumFormat` pod: packed 24/32-bit RGB at any size, and with `linear` the
/// linear DMA-BUF modifier, marked mandatory so only a compositor that
/// shares DMA-BUFs matches it.
fn format_pod(linear: bool) -> Result<Vec<u8>, String> {
    use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
    let mut properties = vec![
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            FormatProperties::VideoFormat,
            spa::pod::Value::Choice(spa::pod::ChoiceValue::Id(spa::utils::Choice(
                spa::utils::ChoiceFlags::empty(),
                spa::utils::ChoiceEnum::Enum {
                    default: spa::utils::Id(FORMATS[0].0.as_raw()),
                    alternatives: FORMATS.iter().map(|(id, _)| spa::utils::Id(id.as_raw())).collect(),
                },
            )))
        ),
        spa::pod::property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle {
                width: 1920,
                height: 1080
            },
            spa::utils::Rectangle { width: 1, height: 1 },
            spa::utils::Rectangle {
                width: 8192,
                height: 8192
            }
        ),
        spa::pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: 5, denom: 1 },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction { num: 30, denom: 1 }
        ),
    ];
    if linear {
        properties.push(spa::pod::Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: spa::pod::PropertyFlags::MANDATORY,
            value: spa::pod::Value::Long(MOD_LINEAR),
        });
    }
    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties,
    };
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &spa::pod::Value::Object(obj))
        .map(|v| v.0.into_inner())
        .map_err(|_| "pipewire: format pod".to_string())
}

/// The formats offered, in order of preference: shared memory first, as
/// before #1495, so compositors that offer both keep giving it; then linear
/// DMA-BUF for those that require a modifier.
fn format_pods() -> Result<[Vec<u8>; 2], String> {
    Ok([format_pod(false)?, format_pod(true)?])
}

/// Whether a negotiated format names the linear modifier. A format with no
/// modifier reads as modifier 0 too, so the flag is checked first.
fn is_linear(info: spa::param::video::VideoInfoRaw) -> bool {
    info.flags().bits() & VIDEO_FLAG_MODIFIER != 0 && info.modifier() == MOD_LINEAR as u64
}

const MAX_REGIONS: usize = 16;
const REGION_BYTES: usize = size_of::<spa::sys::spa_meta_region>();

fn damage_pod() -> Option<Vec<u8>> {
    use spa::pod::{Property, Value};
    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamMeta.as_raw(),
        id: spa::param::ParamType::Meta.as_raw(),
        properties: vec![
            Property::new(
                spa::sys::SPA_PARAM_META_type,
                Value::Id(spa::utils::Id(spa::sys::SPA_META_VideoDamage)),
            ),
            Property::new(
                spa::sys::SPA_PARAM_META_size,
                Value::Int((MAX_REGIONS * REGION_BYTES) as i32),
            ),
        ],
    };
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        .ok()
        .map(|v| v.0.into_inner())
}

// SAFETY: caller holds a dequeued PipeWire buffer, including its SPA metadata.
unsafe fn damage_hint(buffer: &spa::sys::spa_buffer) -> Option<Damage> {
    if buffer.metas.is_null() || buffer.n_metas > 64 {
        return None;
    }
    // SAFETY: PipeWire owns the array for the lifetime of this dequeue.
    let metas = unsafe { std::slice::from_raw_parts(buffer.metas, buffer.n_metas as usize) };
    let meta = metas.iter().find(|m| m.type_ == spa::sys::SPA_META_VideoDamage)?;
    let len = meta.size as usize;
    if meta.data.is_null() || len % REGION_BYTES != 0 || len > REGION_BYTES * MAX_REGIONS {
        return None;
    }
    let mut area: Option<Damage> = None;
    for i in 0..len / REGION_BYTES {
        // SAFETY: read only whole entries in the advertised payload; never read past the terminator.
        let r = unsafe { meta.data.cast::<spa::sys::spa_meta_region>().add(i).read_unaligned() }.region;
        if r.size.width == 0 || r.size.height == 0 {
            break;
        }
        let rect = Damage::new(r.position.x, r.position.y, r.size.width, r.size.height)?;
        area = Some(area.map_or(rect, |a| a.union(rect)));
    }
    area
}

// pipewire-rs 0.9's safe Buffer only exposes datas_mut, not SPA metadata.
// Keep the raw pointer scoped to one callback, with requeue on every return.
struct Dequeued<'a>(&'a pw::stream::Stream, std::ptr::NonNull<pw::sys::pw_buffer>);

impl<'a> Dequeued<'a> {
    fn take(stream: &'a pw::stream::Stream) -> Option<Self> {
        // SAFETY: null is handled; Drop returns this exact buffer to the same stream.
        std::ptr::NonNull::new(unsafe { stream.dequeue_raw_buffer() }).map(|p| Self(stream, p))
    }

    fn first(&mut self) -> Option<(&mut spa::buffer::Data, Option<Damage>)> {
        // SAFETY: this guard exclusively holds the buffer. Data is repr(transparent)
        // over spa_data. No pointer or borrow outlives the guard.
        unsafe {
            let b = self.1.as_ref().buffer.as_ref()?;
            if b.n_datas == 0 || b.datas.is_null() || (*b.datas).chunk.is_null() {
                return None;
            }
            let damage = damage_hint(b);
            Some((&mut *b.datas.cast::<spa::buffer::Data>(), damage))
        }
    }
}

impl Drop for Dequeued<'_> {
    fn drop(&mut self) {
        // SAFETY: only take() constructs this guard, and it cannot be copied.
        unsafe { self.0.queue_raw_buffer(self.1.as_ptr()) }
    }
}

struct Negotiated {
    format: Option<PixelFormat>,
    size: [u32; 2],
    /// The format carries the linear modifier, so a DMA-BUF buffer is rows
    /// of pixels. A DMA-BUF under any other format is not read.
    linear: bool,
}

impl PipeWireFrames {
    pub fn start(fd: zbus::zvariant::OwnedFd, portal_stream: &Stream) -> Result<PipeWireFrames, String> {
        let portal_stream = portal_stream.clone();
        let fd: std::os::fd::OwnedFd = fd.into();
        let latest: Latest = Arc::new(Mutex::new(None));
        let (stop, stop_rx) = pw::channel::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::channel();
        let shared = latest.clone();
        std::thread::Builder::new()
            .name("freefall-pipewire".into())
            .spawn(move || {
                let fail = |tx: &mpsc::Sender<Result<(), String>>, e: pw::Error| {
                    let _ = tx.send(Err(format!("pipewire: {e}")));
                };
                pw::init();
                let mainloop = match pw::main_loop::MainLoopRc::new(None) {
                    Ok(m) => m,
                    Err(e) => return fail(&ready_tx, e),
                };
                let context = match pw::context::ContextRc::new(&mainloop, None) {
                    Ok(c) => c,
                    Err(e) => return fail(&ready_tx, e),
                };
                let core = match context.connect_fd_rc(fd, None) {
                    Ok(c) => c,
                    Err(e) => return fail(&ready_tx, e),
                };
                // Stop works from here on, the registry roundtrip included.
                let quit = mainloop.clone();
                let _stop = stop_rx.attach(mainloop.loop_(), move |_| quit.quit());
                let link = match remote_nodes(&mainloop, &core) {
                    Ok(Some(remote)) => link_target(&portal_stream, &remote),
                    Ok(None) => return,
                    Err(e) => Err(format!("pipewire: {e}")),
                };
                let link = match link {
                    Ok(l) => l,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let mut props = properties! {
                    *pw::keys::MEDIA_TYPE => "Video",
                    *pw::keys::MEDIA_CATEGORY => "Capture",
                    *pw::keys::MEDIA_ROLE => "Screen",
                    DONT_FALLBACK => "true",
                    DONT_RECONNECT => "true",
                };
                let target = match link {
                    Link::Serial(serial) => {
                        props.insert(TARGET_OBJECT, serial.to_string());
                        None
                    }
                    Link::Node(node) => Some(node),
                };
                let stream = match pw::stream::StreamBox::new(&core, "freefall-capture", props) {
                    Ok(s) => s,
                    Err(e) => return fail(&ready_tx, e),
                };
                let first_frame = ready_tx.clone();
                let failed = ready_tx.clone();
                let state_frame = shared.clone();
                let format_frame = shared.clone();
                let final_frame = shared.clone();
                let listener = stream
                    .add_local_listener_with_user_data(Negotiated {
                        format: None,
                        size: [0, 0],
                        linear: false,
                    })
                    .state_changed(move |_, _, _, new| {
                        // A paused or revoked share must not keep serving the last image.
                        if !matches!(&new, pw::stream::StreamState::Streaming) {
                            if let Ok(mut slot) = state_frame.lock() {
                                *slot = None;
                            }
                        }
                        // Format negotiation failing ("no more input formats",
                        // public #1495) ends here; no frame would ever come.
                        if let pw::stream::StreamState::Error(e) = new {
                            let _ = failed.send(Err(stream_failed(&e)));
                        }
                    })
                    .param_changed(move |stream, n, id, param| {
                        if id != spa::param::ParamType::Format.as_raw() {
                            return;
                        }
                        // 格式被撤回或重新协商失败时，不能继续按旧布局读缓冲区或发布旧画面。
                        n.format = None;
                        if let Ok(mut slot) = format_frame.lock() {
                            *slot = None;
                        }
                        let Some(param) = param else { return };
                        let mut info = spa::param::video::VideoInfoRaw::default();
                        if info.parse(param).is_ok() {
                            n.format = layout(info.format());
                            n.size = [info.size().width, info.size().height];
                            n.linear = is_linear(info);
                            // Optional metadata only; unsupported producers keep exact row comparison.
                            if let Some(bytes) = damage_pod()
                                && let Some(pod) = Pod::from_bytes(&bytes)
                            {
                                let _ = stream.update_params(&mut [pod]);
                            }
                        }
                    })
                    .process(move |stream, n| {
                        let Some(format) = n.format else { return };
                        let Some(mut buffer) = Dequeued::take(stream) else {
                            return;
                        };
                        let Some((d, damage)) = buffer.first() else { return };
                        let (offset, size, stride) = {
                            let c = d.chunk();
                            (c.offset() as usize, c.size() as usize, c.stride())
                        };
                        let [w, h] = n.size;
                        let Some((stride, needed)) = frame_layout([w, h], format, stride) else {
                            return;
                        };
                        let data = if let Some(bytes) = d.data() {
                            if size < needed || bytes.len().saturating_sub(offset) < needed {
                                return;
                            }
                            // 最后一行之后的缓冲区空间不属于图像。
                            std::borrow::Cow::Borrowed(&bytes[offset..offset + needed])
                        } else if n.linear && d.type_() == spa::buffer::DataType::DmaBuf {
                            let max = d.as_raw().maxsize as usize;
                            let Some(bytes) = read_dmabuf(d.fd(), offset, needed, max) else {
                                return;
                            };
                            std::borrow::Cow::Owned(bytes)
                        } else {
                            return;
                        };
                        PublishedFrame::publish_buffer(&shared, n.size, stride, format, data, damage, &first_frame);
                    })
                    .register();
                let _listener = match listener {
                    Ok(l) => l,
                    Err(e) => return fail(&ready_tx, e),
                };
                let pods = match format_pods() {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let (Some(plain), Some(linear)) = (Pod::from_bytes(&pods[0]), Pod::from_bytes(&pods[1])) else {
                    let _ = ready_tx.send(Err("pipewire: format pod".into()));
                    return;
                };
                let mut params = [plain, linear];
                if let Err(e) = stream.connect(
                    spa::utils::Direction::Input,
                    target,
                    pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
                    &mut params,
                ) {
                    return fail(&ready_tx, e);
                }
                mainloop.run();
                if let Ok(mut slot) = final_frame.lock() {
                    *slot = None;
                }
            })
            .map_err(|e| format!("pipewire thread: {e}"))?;
        // Construct before waiting so Drop also stops the loop on timeout.
        let frames = PipeWireFrames { latest, stop };
        wait_for_first_frame(&ready_rx, FIRST_FRAME_TIMEOUT)?;
        Ok(frames)
    }
}

/// The nodes the portal's PipeWire remote lists, after one core roundtrip.
/// `None` when the loop was stopped first.
fn remote_nodes(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
) -> Result<Option<Vec<RemoteNode>>, pw::Error> {
    let registry = core.get_registry_rc()?;
    let nodes = Rc::new(RefCell::new(Vec::new()));
    let seen = nodes.clone();
    let _registry_listener = registry
        .add_listener_local()
        .global(move |g| {
            if g.type_ == pw::types::ObjectType::Node {
                let serial = g.props.and_then(|p| p.get(OBJECT_SERIAL)).and_then(|s| s.parse().ok());
                seen.borrow_mut().push(RemoteNode { id: g.id, serial });
            }
        })
        .register();
    let done = Rc::new(RefCell::new(false));
    let pending = core.sync(0)?;
    let (flag, quit) = (done.clone(), mainloop.clone());
    let _core_listener = core
        .add_listener_local()
        .done(move |id, seq| {
            if id == pw::core::PW_ID_CORE && seq == pending {
                *flag.borrow_mut() = true;
                quit.quit();
            }
        })
        .register();
    mainloop.run();
    if !*done.borrow() {
        return Ok(None);
    }
    Ok(Some(nodes.take()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use spa::param::format::FormatProperties;
    use spa::pod::deserialize::PodDeserializer;
    use spa::pod::{Property, PropertyFlags, Value};

    #[test]
    fn damage_request_and_bounded_region_array() {
        use spa::sys::*;
        let bytes = damage_pod().unwrap();
        let (_, Value::Object(obj)) = PodDeserializer::deserialize_from::<Value>(&bytes).unwrap() else {
            panic!("not a metadata object")
        };
        assert_eq!(obj.type_, spa::utils::SpaTypes::ObjectParamMeta.as_raw());
        assert_eq!(obj.id, spa::param::ParamType::Meta.as_raw());
        assert_eq!(obj.properties[0].key, SPA_PARAM_META_type);
        assert_eq!(obj.properties[0].value, Value::Id(spa::utils::Id(SPA_META_VideoDamage)));
        assert_eq!(obj.properties[1].key, SPA_PARAM_META_size);
        assert_eq!(obj.properties[1].value, Value::Int((16 * REGION_BYTES) as i32));

        let region = |x, y, width, height| spa_meta_region {
            region: spa_region {
                position: spa_point { x, y },
                size: spa_rectangle { width, height },
            },
        };
        let parse = |regions: &mut [spa_meta_region], size: usize| {
            assert!(size <= size_of_val(regions));
            let mut meta = spa_meta {
                type_: SPA_META_VideoDamage,
                size: size as u32,
                data: regions.as_mut_ptr().cast(),
            };
            let b = spa_buffer {
                n_metas: 1,
                metas: &mut meta,
                n_datas: 0,
                datas: std::ptr::null_mut(),
            };
            // SAFETY: 两个数组在本次调用中均有效，size 不超过实际分配。
            unsafe { damage_hint(&b) }
        };
        let mut entries = [region(4, 8, 3, 5); 17];
        entries[1] = region(2, 11, 2, 4);
        let expected = Damage::new(2, 8, 5, 7);
        assert_eq!(parse(&mut entries, 16 * REGION_BYTES), expected);
        assert_eq!(parse(&mut entries, 17 * REGION_BYTES), None);
        assert_eq!(parse(&mut entries, REGION_BYTES + 1), None);
        assert_eq!(parse(&mut entries, 0), None);
        entries[3] = region(-1, 0, 4, 1);
        assert_eq!(parse(&mut entries, 4 * REGION_BYTES), None);
        entries[2] = region(1, 2, 0, 8);
        assert_eq!(parse(&mut entries, 4 * REGION_BYTES), expected);
        entries[0] = region(0, 0, 1, 0);
        assert_eq!(parse(&mut entries, 4 * REGION_BYTES), None);
    }

    fn properties(bytes: &[u8]) -> (u32, Vec<Property>) {
        let (_, value) = PodDeserializer::deserialize_from::<Value>(bytes).expect("pod parses");
        let Value::Object(obj) = value else {
            panic!("not an object: {value:?}")
        };
        assert_eq!(obj.type_, spa::utils::SpaTypes::ObjectParamFormat.as_raw());
        (obj.id, obj.properties)
    }

    fn find(props: &[Property], key: FormatProperties) -> Option<&Property> {
        props.iter().find(|p| p.key == key.as_raw())
    }

    #[test]
    fn every_offered_layout_preserves_rgb_and_validates_rows() {
        use crate::pixels::to_rgb;
        use VideoFormat as F;
        for &(id, format) in FORMATS {
            let pixel = match id {
                F::BGRx | F::BGRA => vec![3, 97, 250, 0],
                F::RGBx | F::RGBA => vec![250, 97, 3, 0],
                F::BGR => vec![3, 97, 250],
                F::RGB => vec![250, 97, 3],
                F::xRGB | F::ARGB => vec![0, 250, 97, 3],
                F::xBGR | F::ABGR => vec![0, 3, 97, 250],
                F::xRGB_210LE | F::ARGB_210LE => {
                    ((3u32 << 30) | (1001 << 20) | (390 << 10) | 15).to_le_bytes().to_vec()
                }
                F::xBGR_210LE | F::ABGR_210LE => {
                    ((2u32 << 30) | (15 << 20) | (390 << 10) | 1001).to_le_bytes().to_vec()
                }
                _ => panic!("missing sample for {id:?}"),
            };
            let len = pixel.len();
            assert_eq!(frame_layout([1, 2], format, 0), Some((len, 2 * len)));
            assert_eq!(frame_layout([1, 2], format, 8), Some((8, 8 + len)));
            assert_eq!(frame_layout([1, 2], format, -8), None);
            assert_eq!(frame_layout([1, 2], format, 2), None);
            let mut bytes = pixel.clone();
            bytes.resize(8, 42);
            bytes.extend(pixel);
            assert_eq!(
                to_rgb(&bytes, 1, 2, 8, format).unwrap(),
                [250, 97, 3, 250, 97, 3],
                "{id:?}"
            );
            bytes.pop();
            assert!(to_rgb(&bytes, 1, 2, 8, format).is_err());
        }
        assert_eq!(layout(F::NV12), None);
    }

    #[test]
    fn the_plain_format_is_offered_first_and_linear_dma_buf_second() {
        // public #1495: niri marks Video:modifier mandatory, so an offer
        // without one never links. Both offers keep the same RGB layouts.
        let [plain, linear] = format_pods().unwrap();
        for bytes in [&plain, &linear] {
            let (id, props) = properties(bytes);
            assert_eq!(id, spa::param::ParamType::EnumFormat.as_raw());
            let Some(Property {
                value: Value::Choice(spa::pod::ChoiceValue::Id(choice)),
                ..
            }) = find(&props, FormatProperties::VideoFormat)
            else {
                panic!("no VideoFormat choice: {props:?}")
            };
            let spa::utils::ChoiceEnum::Enum { alternatives, .. } = &choice.1 else {
                panic!("VideoFormat is not an enum: {choice:?}")
            };
            let formats: Vec<_> = alternatives.iter().map(|id| VideoFormat::from_raw(id.0)).collect();
            assert_eq!(formats, FORMATS.iter().map(|p| p.0).collect::<Vec<_>>());
            assert_eq!(formats[0], VideoFormat::BGRx);
            for f in formats {
                assert!(layout(f).is_some(), "{f:?} offered but not readable");
            }
        }
        let (_, plain) = properties(&plain);
        assert!(find(&plain, FormatProperties::VideoModifier).is_none());

        let (_, linear) = properties(&linear);
        let modifier = find(&linear, FormatProperties::VideoModifier).expect("modifier offered");
        // Linear only: a tiled or implicit layout would be read as garbage.
        assert_eq!(modifier.value, Value::Long(MOD_LINEAR));
        assert!(modifier.flags.contains(PropertyFlags::MANDATORY));
    }

    fn negotiated(modifier: Option<i64>) -> spa::param::video::VideoInfoRaw {
        use spa::param::format::{MediaSubtype, MediaType};
        let mut properties = vec![
            spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
            spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
            spa::pod::property!(FormatProperties::VideoFormat, Id, VideoFormat::BGRx),
            spa::pod::property!(
                FormatProperties::VideoSize,
                Rectangle,
                spa::utils::Rectangle {
                    width: 640,
                    height: 480
                }
            ),
        ];
        if let Some(m) = modifier {
            properties.push(Property::new(FormatProperties::VideoModifier.as_raw(), Value::Long(m)));
        }
        let obj = spa::pod::Object {
            type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
            id: spa::param::ParamType::Format.as_raw(),
            properties,
        };
        let bytes =
            spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
                .unwrap()
                .0
                .into_inner();
        let mut info = spa::param::video::VideoInfoRaw::default();
        info.parse(Pod::from_bytes(&bytes).unwrap()).unwrap();
        assert_eq!(info.size().width, 640);
        info
    }

    #[test]
    fn only_a_linear_modifier_lets_a_dma_buf_be_read() {
        assert!(is_linear(negotiated(Some(MOD_LINEAR))));
        // No modifier (shared memory, or an implicit DMA-BUF layout).
        assert!(!is_linear(negotiated(None)));
        // DRM_FORMAT_MOD_INVALID and a tiled modifier (I915_FORMAT_MOD_X_TILED).
        assert!(!is_linear(negotiated(Some(0x00ff_ffff_ffff_ffff))));
        assert!(!is_linear(negotiated(Some(0x0100_0000_0000_0001))));
    }

    #[test]
    fn a_mapped_buffer_copies_only_the_asked_bytes() {
        // A plain file maps like a DMA-BUF; the sync ioctl fails on it and
        // is ignored, as on a buffer that needs no sync.
        use std::io::Write;
        use std::os::fd::AsRawFd;
        let path = std::env::temp_dir().join(format!("freefall-dmabuf-{}", std::process::id()));
        let mut file = std::fs::File::create(&path).unwrap();
        let bytes: Vec<u8> = (0..=255).cycle().take(8192).collect();
        file.write_all(&bytes).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let fd = file.as_raw_fd();
        assert_eq!(read_dmabuf(fd, 10, 20, 8192).unwrap(), bytes[10..30]);
        assert_eq!(read_dmabuf(fd, 4096, 4096, 0).unwrap(), bytes[4096..]);
        // Past the buffer's size, empty, or no descriptor: nothing is mapped.
        assert_eq!(read_dmabuf(fd, 4096, 4097, 8192), None);
        assert_eq!(read_dmabuf(fd, 0, 0, 8192), None);
        assert_eq!(read_dmabuf(-1, 0, 4, 8192), None);
        assert_eq!(read_dmabuf(fd, usize::MAX, 2, 0), None);
        let _ = std::fs::remove_file(&path);
    }
}
