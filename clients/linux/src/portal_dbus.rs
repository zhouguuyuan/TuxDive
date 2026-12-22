//! Wayland backends over xdg-desktop-portal (Linux only): ScreenCast capture
//! (frames from PipeWire), RemoteDesktop input for drive mode, and the
//! GlobalShortcuts stop shortcut.
//!
//! Never run on real Linux by its author: cross-checked from macOS. Needs a
//! portal backend (GNOME, KDE, wlroots, Hyprland) and, for frames, the
//! `pipewire` feature.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use freefall_client_core::backend::{Capture, Frame, Input};
use freefall_client_core::plan::{Held, PlannedEvent};
use freefall_client_core::privacy::{CapturePlan, TargetBinding, WindowInfo};
use freefall_client_core::protocol::{DisplayInfo, Mode};
use zbus::blocking::Connection;
use zbus::proxy::CacheProperties;
use zbus::zvariant::{ObjectPath, OwnedFd, OwnedObjectPath, OwnedValue, Value};

use crate::input::{self, Op};
use crate::keysyms;
use crate::monitor;
use crate::pixels;
use crate::portal::{self, DESTINATION, OBJECT, Stream};

fn e<E: std::fmt::Display>(err: E) -> String {
    format!("portal: {err}")
}

type Options<'a> = HashMap<&'a str, Value<'a>>;

/// One portal session on the session bus (closed when dropped).
pub struct Portal {
    conn: Connection,
    tokens: u32,
}

/// A portal method call itself (not the user's answer) must not hang.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a Response may take: the user may be looking at a picker.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);

impl Portal {
    pub fn connect() -> Result<Portal, String> {
        let conn = zbus::blocking::connection::Builder::session()
            .map_err(e)?
            .method_timeout(CALL_TIMEOUT)
            .build()
            .map_err(e)?;
        Ok(Portal { conn, tokens: 0 })
    }

    fn token(&mut self) -> String {
        self.tokens += 1;
        format!("freefall_{}_{}", std::process::id(), self.tokens)
    }

    /// Call a portal method that answers through a Request object, and wait
    /// for its Response (the user may be looking at a dialog).
    fn request<B>(
        &self,
        iface: &str,
        method: &str,
        token: &str,
        body: &B,
    ) -> Result<HashMap<String, OwnedValue>, String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        let unique = self
            .conn
            .unique_name()
            .ok_or("no unique name on the session bus")?
            .to_string();
        let path = portal::request_path(&unique, token);
        let proxy = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy>::new(&self.conn)
            .destination(DESTINATION)
            .map_err(e)?
            .path(path)
            .map_err(e)?
            .interface("org.freedesktop.portal.Request")
            .map_err(e)?
            .cache_properties(CacheProperties::No)
            .build()
            .map_err(e)?;
        // Subscribe before the call so the Response can not be missed; wait
        // for it on a helper thread so a portal that never answers times out.
        let mut responses = proxy.receive_signal("Response").map_err(e)?;
        let (answer, answered) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("freefall-portal-response".into())
            .spawn(move || {
                let _ = answer.send(responses.next());
            })
            .map_err(|err| format!("portal thread: {err}"))?;
        self.conn
            .call_method(Some(DESTINATION), OBJECT, Some(iface), method, body)
            .map_err(e)?;
        let msg = match answered.recv_timeout(RESPONSE_TIMEOUT) {
            Ok(Some(msg)) => msg,
            Ok(None) => return Err("the portal went away".into()),
            Err(_) => {
                return Err(format!(
                    "the portal did not answer {method} within {} s",
                    RESPONSE_TIMEOUT.as_secs()
                ));
            }
        };
        let (code, results): (u32, HashMap<String, OwnedValue>) = msg.body().deserialize().map_err(e)?;
        portal::response(code)?;
        Ok(results)
    }

    fn session_handle(results: &HashMap<String, OwnedValue>) -> Result<OwnedObjectPath, String> {
        let v = results.get("session_handle").ok_or("no session handle")?;
        let s: String = match &**v {
            Value::Str(s) => s.to_string(),
            Value::ObjectPath(p) => p.to_string(),
            _ => return Err("bad session handle".into()),
        };
        OwnedObjectPath::try_from(s).map_err(e)
    }

    fn create_session(&mut self, iface: &str) -> Result<OwnedObjectPath, String> {
        let token = self.token();
        let session_token = self.token();
        let mut o = Options::new();
        o.insert("handle_token", Value::from(token.as_str()));
        o.insert("session_handle_token", Value::from(session_token.as_str()));
        let r = self.request(iface, "CreateSession", &token, &(o,))?;
        Self::session_handle(&r)
    }

    /// Start a screencast (and, for drive mode, remote input in the same
    /// session). Shows the compositor's picker.
    pub fn start(mut self, private: bool, remote: bool) -> Result<PortalSession, String> {
        const SC: &str = "org.freedesktop.portal.ScreenCast";
        const RD: &str = "org.freedesktop.portal.RemoteDesktop";
        let session = self.create_session(if remote { RD } else { SC })?;
        let handle = ObjectPath::from(&session);
        if remote {
            let token = self.token();
            let mut o = Options::new();
            o.insert("handle_token", Value::from(token.as_str()));
            o.insert("types", Value::from(portal::DEVICE_KEYBOARD | portal::DEVICE_POINTER));
            self.request(RD, "SelectDevices", &token, &(&handle, o))?;
        }
        let token = self.token();
        let mut o = Options::new();
        o.insert("handle_token", Value::from(token.as_str()));
        o.insert("types", Value::from(portal::source_type(private)));
        o.insert("multiple", Value::from(false));
        o.insert("cursor_mode", Value::from(portal::CURSOR_EMBEDDED));
        if self.request(SC, "SelectSources", &token, &(&handle, o)).is_err() {
            // Some backends do not offer an embedded cursor: ask without it.
            let token = self.token();
            let mut o = Options::new();
            o.insert("handle_token", Value::from(token.as_str()));
            o.insert("types", Value::from(portal::source_type(private)));
            o.insert("multiple", Value::from(false));
            self.request(SC, "SelectSources", &token, &(&handle, o))?;
        }
        let token = self.token();
        let mut o = Options::new();
        o.insert("handle_token", Value::from(token.as_str()));
        let results = self.request(if remote { RD } else { SC }, "Start", &token, &(&handle, "", o))?;
        let streams = results.get("streams").map(|v| parse_streams(v)).unwrap_or_default();
        let stream = streams.into_iter().next().ok_or("the portal started no stream")?;
        if private && stream.source_type.is_some_and(|t| t != portal::SOURCE_WINDOW) {
            return Err("Private mode needs a window, and a whole screen was picked".into());
        }
        let fd: OwnedFd = self
            .conn
            .call_method(
                Some(DESTINATION),
                OBJECT,
                Some(SC),
                "OpenPipeWireRemote",
                &(&handle, Options::new()),
            )
            .map_err(e)?
            .body()
            .deserialize()
            .map_err(e)?;
        Ok(PortalSession {
            conn: self.conn,
            handle: session,
            stream,
            fd: Some(fd),
        })
    }
}

fn parse_streams(v: &Value) -> Vec<Stream> {
    let v = if let Value::Value(inner) = v { &**inner } else { v };
    let Value::Array(items) = v else { return Vec::new() };
    let mut out = Vec::new();
    for item in items.iter() {
        let item = if let Value::Value(inner) = item { &**inner } else { item };
        let Value::Structure(s) = item else { continue };
        let (Some(Value::U32(node)), Some(Value::Dict(props))) = (s.fields().first(), s.fields().get(1)) else {
            continue;
        };
        let mut stream = Stream {
            node: *node,
            ..Default::default()
        };
        for (k, val) in props.iter() {
            let val = if let Value::Value(inner) = val { &**inner } else { val };
            let pair = |v: &Value| match v {
                Value::Structure(p) => match p.fields() {
                    [Value::I32(a), Value::I32(b)] => Some([*a, *b]),
                    _ => None,
                },
                _ => None,
            };
            match (k, val) {
                (Value::Str(k), v) if k.as_str() == "position" => stream.position = pair(v),
                (Value::Str(k), v) if k.as_str() == "size" => stream.size = pair(v),
                (Value::Str(k), Value::U32(t)) if k.as_str() == "source_type" => stream.source_type = Some(*t),
                (Value::Str(k), Value::U64(n)) if k.as_str() == "pipewire-serial" => stream.serial = Some(*n),
                _ => {}
            }
        }
        out.push(stream);
    }
    out
}

/// BindShortcuts results: `shortcuts` is `a(sa{sv})`; each id with its
/// `trigger_description` (empty when the compositor gives none).
fn parse_shortcuts(v: &Value) -> Vec<(String, String)> {
    let v = if let Value::Value(inner) = v { &**inner } else { v };
    let Value::Array(items) = v else { return Vec::new() };
    let mut out = Vec::new();
    for item in items.iter() {
        let item = if let Value::Value(inner) = item { &**inner } else { item };
        let Value::Structure(s) = item else { continue };
        let (Some(Value::Str(id)), Some(Value::Dict(props))) = (s.fields().first(), s.fields().get(1)) else {
            continue;
        };
        let mut trigger = String::new();
        for (k, val) in props.iter() {
            let val = if let Value::Value(inner) = val { &**inner } else { val };
            if let (Value::Str(k), Value::Str(t)) = (k, val)
                && k.as_str() == "trigger_description"
            {
                trigger = t.to_string();
            }
        }
        out.push((id.to_string(), trigger));
    }
    out
}

/// A started screencast (and remote desktop) session.
pub struct PortalSession {
    conn: Connection,
    handle: OwnedObjectPath,
    pub stream: Stream,
    /// The PipeWire remote; taken by the frame source.
    pub fd: Option<OwnedFd>,
}

impl PortalSession {
    fn notify<B>(&self, method: &str, body: &B) -> Result<(), String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        self.conn
            .call_method(
                Some(DESTINATION),
                OBJECT,
                Some("org.freedesktop.portal.RemoteDesktop"),
                method,
                body,
            )
            .map(|_| ())
            .map_err(e)
    }
}

impl Drop for PortalSession {
    fn drop(&mut self) {
        let _ = self.conn.call_method(
            Some(DESTINATION),
            &self.handle,
            Some("org.freedesktop.portal.Session"),
            "Close",
            &(),
        );
    }
}

// ------------------------------------------------------------------ frames

pub use crate::pixels::RawFrame;
use crate::pixels::damage::Changes;
#[cfg(any(feature = "pipewire", test))]
use crate::pixels::damage::Damage;

// 原有紧密排列两倍缩放路径，仅供同一二进制中的对照基准使用。
#[cfg(test)]
fn half_size(data: &[u8], stride: usize) -> Vec<u8> {
    let rows = data.chunks_exact(2 * stride);
    let mut out = Vec::with_capacity(rows.len() * (stride / 8) * 3);
    for pair in rows {
        let (top, bottom) = pair.split_at(stride);
        for (a, b) in top.chunks_exact(8).zip(bottom.chunks_exact(8)) {
            let mean = |i: usize| (u16::from(a[i]) + u16::from(a[i + 4]) + u16::from(b[i]) + u16::from(b[i + 4])) / 4;
            out.extend_from_slice(&[mean(0) as u8, mean(1) as u8, mean(2) as u8]);
        }
    }
    out
}

/// 每次发布有独立的外层 Arc。只有相邻帧的布局和全部有效字节相同时才共享内容。
pub struct PublishedFrame {
    pixels: Arc<FramePixels>,
}

struct FramePixels {
    raw: RawFrame,
    encoded: OnceLock<Arc<EncodedFrame>>,
    // 只引用上次成功的编码结果，不持有原图，也不形成发布历史链。
    update: Option<(Arc<EncodedFrame>, Changes)>,
}

struct EncodedFrame {
    rect: [i64; 4],
    max_w: u32,
    frame: Frame,
    scaled: Option<Vec<u8>>,
}

impl EncodedFrame {
    fn matches(&self, rect: [i64; 4], max_w: u32, owner: Option<TargetBinding>) -> bool {
        self.rect == rect && self.max_w == max_w && self.frame.owner == owner
    }
}

impl PublishedFrame {
    pub fn new(raw: RawFrame) -> Self {
        Self::with_update(raw, None)
    }

    fn with_update(raw: RawFrame, update: Option<(Arc<EncodedFrame>, Changes)>) -> Self {
        Self {
            pixels: Arc::new(FramePixels {
                raw,
                encoded: OnceLock::new(),
                update,
            }),
        }
    }

    #[cfg(any(feature = "pipewire", test))]
    fn changes(
        &self,
        size: [u32; 2],
        stride: usize,
        format: pixels::PixelFormat,
        data: &[u8],
        damage: Option<Damage>,
    ) -> Option<(Arc<EncodedFrame>, Changes)> {
        let encoded = self.pixels.encoded.get()?;
        let raw = self.raw();
        if ([raw.width, raw.height], raw.stride, raw.format, raw.data.len()) != (size, stride, format, data.len()) {
            return None;
        }
        if let Some(area) = damage
            && let Some(changed) = area.verify(raw, data)
        {
            let update = if changed {
                Changes::Rect(area)
            } else {
                Changes::Rows(Vec::new())
            };
            return Some((Arc::clone(encoded), update));
        }
        let limit = if encoded.scaled.is_some() {
            encoded.rect[3] as usize / 8
        } else {
            0
        };
        let dirty: Vec<_> = raw
            .data
            .chunks(stride)
            .zip(data.chunks(stride))
            .enumerate()
            .filter_map(|(row, (old, new))| (old != new).then_some(row))
            .take(limit + 1)
            .collect();
        (dirty.len() <= limit).then(|| (Arc::clone(encoded), Changes::Rows(dirty)))
    }

    /// PipeWire 主循环是唯一写者。锁外比较，只有独占旧原图时才在锁内替换少量变化行。
    #[cfg(any(feature = "pipewire", test))]
    pub(crate) fn publish_buffer(
        latest: &std::sync::Mutex<Option<Arc<Self>>>,
        [width, height]: [u32; 2],
        stride: usize,
        format: pixels::PixelFormat,
        data: std::borrow::Cow<'_, [u8]>,
        damage: Option<Damage>,
        ready: &Sender<Result<(), String>>,
    ) {
        let previous = latest.lock().ok().and_then(|slot| slot.clone());
        let update = previous
            .as_ref()
            .and_then(|last| last.changes([width, height], stride, format, &data, damage));
        if let (Some(last), Some((_, dirty))) = (previous, &update) {
            if matches!(dirty, Changes::Rows(rows) if rows.is_empty()) {
                let same = Self {
                    pixels: Arc::clone(&last.pixels),
                };
                return crate::portal::publish_frame(latest, Arc::new(same), ready);
            }
            // 旧发布的弱引用必须失效；任何仍在读取的发布或共享像素都不能被改写。
            if let std::borrow::Cow::Borrowed(bytes) = &data
                && let Ok(mut slot) = latest.lock()
                && slot.as_ref().is_some_and(|f| Arc::ptr_eq(f, &last))
                && Arc::strong_count(&last.pixels) == 1
            {
                drop(last);
                match Arc::try_unwrap(slot.take().unwrap()) {
                    Ok(mut old) => {
                        if let Some(pixels) = Arc::get_mut(&mut old.pixels) {
                            let copy = |range: std::ops::Range<usize>| {
                                pixels.raw.data[range.clone()].copy_from_slice(&bytes[range]);
                            };
                            match dirty {
                                Changes::Rows(rows) => rows
                                    .iter()
                                    .map(|&row| {
                                        let start = row * stride;
                                        start..(start + stride).min(bytes.len())
                                    })
                                    .for_each(copy),
                                Changes::Rect(area) => area
                                    .spans(stride, usize::from(format.bits_per_pixel / 8))
                                    .for_each(copy),
                            }
                            pixels.encoded.take();
                            pixels.update = update;
                            *slot = Some(Arc::new(old));
                            return;
                        }
                        *slot = Some(Arc::new(old));
                    }
                    Err(busy) => *slot = Some(busy),
                }
            }
        }
        // DMA-BUF 已经同步复制，直接移交所有权；共享内存的大范围重绘在锁外复制。
        let raw = RawFrame {
            width,
            height,
            stride,
            format,
            data: data.into_owned(),
        };
        crate::portal::publish_frame(latest, Arc::new(Self::with_update(raw, update)), ready);
    }

    #[cfg(test)]
    fn from_buffer(
        previous: Option<&Self>,
        size: [u32; 2],
        stride: usize,
        format: pixels::PixelFormat,
        data: std::borrow::Cow<'_, [u8]>,
    ) -> Self {
        let latest = std::sync::Mutex::new(previous.map(|p| {
            Arc::new(Self {
                pixels: Arc::clone(&p.pixels),
            })
        }));
        Self::publish_buffer(&latest, size, stride, format, data, None, &std::sync::mpsc::channel().0);
        Arc::try_unwrap(latest.into_inner().unwrap().unwrap()).ok().unwrap()
    }

    pub fn raw(&self) -> &RawFrame {
        &self.pixels.raw
    }

    fn encode(&self, rect: [i64; 4], max_w: u32, owner: Option<TargetBinding>) -> Result<Frame, String> {
        if let Some(cached) = self.pixels.encoded.get() {
            if cached.matches(rect, max_w, owner) {
                return Ok(cached.frame.clone());
            }
            return self.raw().encode(rect, max_w, owner);
        }
        let previous = self.pixels.update.as_ref().and_then(|(old, rows)| {
            old.matches(rect, max_w, owner)
                .then_some((old.scaled.as_deref()?, rows))
        });
        let (frame, scaled) = self.raw().encode_with_rows(rect, max_w, owner, previous)?;
        let _ = self.pixels.encoded.set(Arc::new(EncodedFrame {
            rect,
            max_w,
            frame: frame.clone(),
            scaled,
        }));
        Ok(frame)
    }
}

pub trait FrameSource {
    /// 同一次发布共享同一个 Arc，新发布使用新的分配，即使画面内容相同。
    fn latest(&self) -> Option<Arc<PublishedFrame>>;

    fn advanced_since(&self, last: &Weak<PublishedFrame>) -> Option<bool> {
        let current = self.latest()?;
        Some(!last.ptr_eq(&Arc::downgrade(&current)))
    }
}

/// Capture over a portal stream.
pub struct PortalCapture {
    session: Rc<PortalSession>,
    frames: Box<dyn FrameSource>,
    /// 只保留上一帧的分配标识，不延长其像素数据的寿命。
    last: Weak<PublishedFrame>,
    /// Private mode: the app instance the user picked the window for.
    target: Option<TargetBinding>,
}

impl PortalCapture {
    pub fn new(session: Rc<PortalSession>, frames: Box<dyn FrameSource>, target: Option<TargetBinding>) -> Self {
        PortalCapture {
            session,
            frames,
            last: Weak::new(),
            target,
        }
    }

    fn frame_size(&self) -> Option<[u32; 2]> {
        self.frames.latest().map(|f| [f.raw().width, f.raw().height])
    }

    fn bounds(&self, size: Option<[u32; 2]>) -> Option<[f64; 4]> {
        let b = self.session.stream.bounds(size)?;
        // A window stream is its own display: origin at 0,0.
        Some(if self.target.is_some() {
            [0.0, 0.0, b[2], b[3]]
        } else {
            b
        })
    }
}

impl Capture for PortalCapture {
    fn frame_advanced(&self) -> Option<bool> {
        self.frames.advanced_since(&self.last)
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        let size = self.frame_size();
        let Some(b) = self.bounds(size) else { return Vec::new() };
        let scale = size.map(|f| f[0] as f64 / b[2]).unwrap_or(1.0);
        vec![DisplayInfo {
            id: 1,
            width_pt: b[2],
            height_pt: b[3],
            scale,
            origin: [b[0], b[1]],
        }]
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        (display == 1).then(|| self.bounds(self.frame_size())).flatten()
    }

    fn windows(&self) -> Vec<WindowInfo> {
        match self.target {
            Some(t) => portal::private_window(&self.session.stream, t, self.frame_size()),
            None => Vec::new(),
        }
    }

    fn grab(&mut self, _display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let f = self.frames.latest().ok_or("no frame from the compositor yet")?;
        // 合成器可能同时发布另一尺寸的帧，换算必须使用手里这帧的尺寸。
        let size = [f.raw().width, f.raw().height];
        let bounds = self.bounds(Some(size)).ok_or("unknown stream size")?;
        // The plan's region in buffer pixels (HiDPI buffers are larger than points).
        let region = [
            plan.region[0] - bounds[0],
            plan.region[1] - bounds[1],
            plan.region[2],
            plan.region[3],
        ];
        let r = pixels::to_canvas(region, [0.0, 0.0, bounds[2], bounds[3]], size);
        let owner = match (plan.keep.is_some(), self.target) {
            (false, _) => None,
            // The compositor streams only the picked window.
            (true, Some(t)) if self.session.stream.source_type == Some(portal::SOURCE_WINDOW) => Some(t),
            (true, _) => return Err("Private mode without a window stream".into()),
        };
        let frame = f.encode(r, pixels::frame_width(), owner)?;
        self.last = Arc::downgrade(&f);
        Ok(frame)
    }
}

// ------------------------------------------------------------------ drive-mode input

/// RemoteDesktop portal input for drive mode (the user allowed it in the
/// compositor's dialog).
pub struct RemoteInput {
    session: Rc<PortalSession>,
    held: Held,
}

impl RemoteInput {
    pub fn new(session: Rc<PortalSession>) -> Self {
        RemoteInput {
            session,
            held: Held::default(),
        }
    }

    fn run_op(&mut self, op: &Op) -> Result<(), String> {
        let s = &self.session;
        let handle = ObjectPath::from(&s.handle);
        let origin = s.stream.position.unwrap_or([0, 0]);
        match op {
            Op::Motion { x, y } => s.notify(
                "NotifyPointerMotionAbsolute",
                &(
                    &handle,
                    Options::new(),
                    s.stream.node,
                    x - origin[0] as f64,
                    y - origin[1] as f64,
                ),
            ),
            Op::Button { button, press } => s.notify(
                "NotifyPointerButton",
                &(&handle, Options::new(), keysyms::evdev_button(*button), *press as u32),
            ),
            Op::Scroll { x_button, count } => {
                let axis: u32 = if *x_button >= 6 { 1 } else { 0 };
                let steps = if *x_button == 4 || *x_button == 6 {
                    -(*count as i32)
                } else {
                    *count as i32
                };
                s.notify("NotifyPointerAxisDiscrete", &(&handle, Options::new(), axis, steps))
            }
            Op::Key { keysym, press } => s.notify(
                "NotifyKeyboardKeysym",
                &(&handle, Options::new(), *keysym as i32, *press as u32),
            ),
            Op::Sleep { ms } => {
                std::thread::sleep(std::time::Duration::from_millis(*ms));
                Ok(())
            }
        }
    }

    fn run_ops(&mut self, ops: &[Op]) -> Result<(), String> {
        for op in ops {
            self.run_op(op)?;
        }
        Ok(())
    }

    fn release_with(&mut self, back: bool) -> Result<Vec<String>, String> {
        if self.held.is_empty() {
            return Ok(Vec::new());
        }
        let names = self.held.names();
        let events = if back {
            self.held.let_go_events()
        } else {
            self.held.release_events()
        };
        for event in &events {
            let ops = input::ops(std::slice::from_ref(event))?;
            self.run_ops(&ops)?;
            self.held.apply(event);
        }
        self.held.clear();
        Ok(names)
    }
}

impl Input for RemoteInput {
    fn name(&self) -> &'static str {
        "portal-remote-desktop"
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        if mode != Mode::Drive {
            return input::ElementsOnly.post(events, mode, target);
        }
        let mut planned = Vec::with_capacity(events.len());
        for event in events {
            planned.push((event, input::ops(std::slice::from_ref(event))?));
        }
        for (event, ops) in planned {
            for (i, op) in ops.iter().enumerate() {
                if let Err(err) = self.run_op(op) {
                    // The failed portal call is not known to have reached
                    // the compositor; undo only completed operations.
                    let _ = self.run_ops(&input::inverse_ops(&ops[..i]));
                    let _ = self.let_go();
                    return Err(err);
                }
            }
            self.held.apply(event);
        }
        Ok("hid-events")
    }

    fn held(&self) -> Vec<String> {
        self.held.names()
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        self.release_with(false)
    }

    fn let_go(&mut self) -> Result<Vec<String>, String> {
        self.release_with(true)
    }
    fn open(&mut self, name: &str, mode: Mode) -> Result<freefall_client_core::backend::Opened, String> {
        if mode != Mode::Drive {
            return input::ElementsOnly.open(name, mode);
        }
        crate::launch::open(name, mode)
    }
}

// ------------------------------------------------------------------ stop shortcut

/// Bind the stop shortcut through the GlobalShortcuts portal and report its
/// activations from a thread. Fails when the portal backend lacks it.
pub fn start_shortcut_monitor(tx: Sender<monitor::Signal>) -> Result<String, String> {
    const GS: &str = "org.freedesktop.portal.GlobalShortcuts";
    let mut p = Portal::connect()?;
    // An unsandboxed client must name an app id on the bus before it can bind
    // GlobalShortcuts; GNOME refuses with "An app id is required" (public
    // #906). Registering must be the connection's first portal call, and it
    // is best-effort: older portals have no Registry (monitor::bind_error).
    let app_id = monitor::app_id(std::env::var("FREEFALL_APP_ID").ok());
    let registered = p
        .conn
        .call_method(
            Some(DESTINATION),
            OBJECT,
            Some("org.freedesktop.host.portal.Registry"),
            "Register",
            &(app_id.as_str(), Options::new()),
        )
        .map(|_| ())
        .map_err(e);
    let session = p.create_session(GS)?;
    let token = p.token();
    let mut o = Options::new();
    o.insert("handle_token", Value::from(token.as_str()));
    let mut props: HashMap<&str, Value> = HashMap::new();
    props.insert("description", Value::from("Stop Freefall (everything it is doing)"));
    props.insert("preferred_trigger", Value::from(monitor::STOP_SHORTCUT_TRIGGER));
    let shortcuts = vec![(monitor::STOP_SHORTCUT_ID, props)];
    let results = p
        .request(
            GS,
            "BindShortcuts",
            &token,
            &(ObjectPath::from(&session), shortcuts, "", o),
        )
        .map_err(|err| monitor::bind_error(err, &app_id, &registered))?;
    // Only a shortcut the compositor bound to real keys can stop the agent.
    let bound = results.get("shortcuts").map(|v| parse_shortcuts(v)).unwrap_or_default();
    let trigger = monitor::bound_trigger(&bound).map_err(|err| monitor::bind_error(err, &app_id, &registered))?;
    let proxy = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy>::new(&p.conn)
        .destination(DESTINATION)
        .map_err(e)?
        .path(OBJECT)
        .map_err(e)?
        .interface(GS)
        .map_err(e)?
        .cache_properties(CacheProperties::No)
        .build()
        .map_err(e)?;
    let activated = proxy.receive_signal("Activated").map_err(e)?;
    std::thread::Builder::new()
        .name("freefall-stop-shortcut".into())
        .spawn(move || {
            let _keep = (p, session.clone());
            for msg in activated {
                let Ok((handle, id, _ts, _o)) = msg
                    .body()
                    .deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>()
                else {
                    continue;
                };
                if handle != session {
                    continue;
                }
                if let Some(ev) = monitor::shortcut_activated(&id)
                    && tx.send(ev).is_err()
                {
                    return;
                }
            }
        })
        .map_err(|err| format!("shortcut thread: {err}"))?;
    Ok(trigger)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixels::{Canvas, PixelFormat};

    #[test]
    fn distinguishes_repeated_reads_new_publications_and_closed_streams() {
        struct StreamSlot(Option<Arc<PublishedFrame>>);
        impl FrameSource for StreamSlot {
            fn latest(&self) -> Option<Arc<PublishedFrame>> {
                self.0.clone()
            }
        }
        let frame = || Arc::new(PublishedFrame::new(synthetic_frame(16, 16, PixelFormat::BGRX, 0)));
        let mut slot = StreamSlot(Some(frame()));
        let last = Arc::downgrade(&slot.latest().unwrap());
        slot.latest().unwrap().encode([0, 0, 16, 16], 16, None).unwrap();
        assert!(slot.latest().unwrap().pixels.encoded.get().is_some());
        assert_eq!(slot.advanced_since(&last), Some(false));
        let data = slot.0.as_ref().unwrap().raw().data.clone();
        let next = PublishedFrame::from_buffer(slot.0.as_deref(), [16, 16], 64, PixelFormat::BGRX, data.into());
        assert!(Arc::ptr_eq(&slot.0.as_ref().unwrap().pixels, &next.pixels));
        slot.0 = Some(Arc::new(next));
        assert!(last.upgrade().is_none());
        assert_eq!(slot.advanced_since(&last), Some(true));
        let last = Arc::downgrade(slot.0.as_ref().unwrap());
        let content = Arc::downgrade(&slot.0.as_ref().unwrap().pixels);
        assert!(slot.0.as_ref().unwrap().pixels.encoded.get().is_some());
        slot.0 = None;
        assert!(content.upgrade().is_none());
        assert_eq!(slot.advanced_since(&last), None);
        slot.0 = Some(frame());
        assert!(last.upgrade().is_none(), "不得保留旧像素或 JPEG");
        assert!(slot.latest().unwrap().pixels.encoded.get().is_none());
        assert_eq!(slot.advanced_since(&last), Some(true));
        slot.0 = None;
        assert_eq!(slot.advanced_since(&last), None);
    }

    #[test]
    fn full_and_cropped_portal_frames_preserve_rgb_padding_and_clip() {
        let frame = RawFrame {
            width: 2,
            height: 2,
            stride: 10,
            format: PixelFormat::BGRX,
            data: vec![3, 2, 1, 0, 6, 5, 4, 0, 99, 99, 9, 8, 7, 0, 12, 11, 10, 0],
        };
        assert_eq!(frame.canvas([0, 0, 2, 2]).unwrap().rgb, (1..=12).collect::<Vec<u8>>());
        assert_eq!(frame.canvas([1, 0, 1, 2]).unwrap().rgb, [4, 5, 6, 10, 11, 12]);
        assert_eq!(frame.canvas([-1, 1, 2, 1]).unwrap().rgb, [0, 0, 0, 7, 8, 9]);
    }

    fn synthetic_frame(width: u32, height: u32, format: PixelFormat, padding: usize) -> RawFrame {
        let stride = width as usize * usize::from(format.bits_per_pixel / 8) + padding;
        let data = (0..stride * height as usize - padding)
            .map(|i| (i * 73 + (i >> 5) * 17 + (i >> 13)) as u8)
            .collect();
        RawFrame {
            width,
            height,
            stride,
            format,
            data,
        }
    }

    #[test]
    fn strided_paste_only_writes_visible_authorized_pixels() {
        for format in [
            PixelFormat::BGRX,
            PixelFormat::RGBX,
            PixelFormat {
                bits_per_pixel: 24,
                ..PixelFormat::BGRX
            },
        ] {
            let mut f = synthetic_frame(19, 9, format, 7);
            let bpp = usize::from(format.bits_per_pixel / 8);
            f.data.truncate(8 * f.stride + 19 * bpp);
            for [dx, dy] in [[-5, -3], [1, 1], [15, 4], [23, 0]] {
                for width in 0..=22 {
                    let mut got = Canvas::black(22, 11);
                    got.rgb.fill(33);
                    let mut expected = got.clone();
                    let mut count = 0;
                    for y in 0..9 {
                        for x in 0..19 {
                            let (tx, ty) = (dx + x, dy + y);
                            if (2..(2 + width).min(22)).contains(&tx) && (1..11).contains(&ty) {
                                let i = y as usize * f.stride + x as usize * bpp;
                                let d = (ty * 22 + tx) as usize * 3;
                                let p = &f.data[i..i + 3];
                                expected.rgb[d..d + 3].copy_from_slice(p);
                                if format != PixelFormat::RGBX {
                                    expected.rgb[d..d + 3].reverse();
                                }
                                count += 1;
                            }
                        }
                    }
                    assert_eq!(f.paste(&mut got, [dx, dy], [2, 1, width, 10]).unwrap(), count);
                    assert_eq!(got, expected);
                }
            }
            f.data.pop();
            let mut canvas = Canvas::black(2, 2);
            assert!(f.paste(&mut canvas, [0, 0], [0, 0, 2, 2]).is_err());
            assert_eq!(canvas, Canvas::black(2, 2));
        }
    }

    #[test]
    #[ignore = "手动 release 基准：窗口合成，不包含 X11 读取和编码"]
    fn private_paste_cost() {
        for (w, h) in [(1920, 1080), (3840, 2160)] {
            let f = synthetic_frame(w, h, PixelFormat::BGRX, 4);
            for visible in [w, w / 4] {
                let clip = [8, 8, i64::from(visible), i64::from(h)];
                pixels::compare_cost(&format!("{w}x{h} visible={visible}"), ["rgb", "direct"], |direct| {
                    let mut dst = Canvas::black(visible + 16, h + 16);
                    if direct {
                        f.paste(&mut dst, [8, 8], clip).unwrap();
                    } else {
                        let rgb = pixels::to_rgb(&f.data, w, h, f.stride, f.format).unwrap();
                        dst.paste(&rgb, w, h, 8, 8, clip);
                    }
                    dst
                });
            }
        }
    }

    #[test]
    fn publication_reuse_requires_identical_layout_and_every_byte() {
        let mut raw = synthetic_frame(64, 32, PixelFormat::BGRX, 8);
        let publish = |last: Option<&PublishedFrame>, r: &RawFrame| {
            PublishedFrame::from_buffer(last, [r.width, r.height], r.stride, r.format, r.data.as_slice().into())
        };
        let first = publish(None, &raw);
        let rect = raw.full_rect();
        first.encode(rect, 64, None).unwrap();
        let same = publish(Some(&first), &raw);
        assert!(Arc::ptr_eq(&first.pixels, &same.pixels));
        let mut changed = raw.clone();
        // 即使只有靠近末尾的一个字节不同，也必须使缓存失效。
        changed.data[raw.stride * 26 + 17] ^= 255;
        for different in [
            RawFrame {
                width: 63,
                ..raw.clone()
            },
            RawFrame {
                height: 31,
                ..raw.clone()
            },
            RawFrame {
                stride: 256,
                ..raw.clone()
            },
            RawFrame {
                format: PixelFormat::RGBX,
                ..raw.clone()
            },
            changed,
        ] {
            let next = publish(Some(&same), &different);
            assert!(next.pixels.encoded.get().is_none());
            assert_eq!(next.raw().data, different.data);
            assert_eq!(
                next.encode(different.full_rect(), 64, None).unwrap().jpeg,
                different.encode(different.full_rect(), 64, None).unwrap().jpeg
            );
        }
        raw.data.fill(0);
        assert_ne!(raw.data, same.raw().data);
    }

    #[test]
    fn tall_damage_matches_fresh_pixels_and_jpeg_even_with_incomplete_hints() {
        let rect = [5, 3, 240, 85];
        let (ready, _rx) = std::sync::mpsc::channel();
        for format in [PixelFormat::BGRX, PixelFormat::RGBX, PixelFormat::RGB, PixelFormat::BGR] {
            for k in [2, 3, 4] {
                let mut raw = synthetic_frame(257, 97, format, 11);
                let slot = std::sync::Mutex::new(Some(Arc::new(PublishedFrame::new(raw.clone()))));
                let read = || slot.lock().unwrap().clone().unwrap();
                let publish = |r: &RawFrame, hint| {
                    PublishedFrame::publish_buffer(
                        &slot,
                        [r.width, r.height],
                        r.stride,
                        format,
                        r.data.as_slice().into(),
                        hint,
                        &ready,
                    )
                };
                let cap = 240 / k;
                read().encode(rect, cap, None).unwrap();
                for (x, width, busy) in [(0, 2, false), (4, 7, true), (119, 1, false), (243, 14, true)] {
                    let area = Damage::new(x, 0, width, raw.height).unwrap();
                    let old = read();
                    let ptr = old.raw().data.as_ptr();
                    let before = raw.data.clone();
                    let held = busy.then_some(old);
                    for span in area.spans(raw.stride, usize::from(format.bits_per_pixel / 8)) {
                        raw.data[span].iter_mut().for_each(|b| *b ^= 255);
                    }
                    publish(&raw, Some(area));
                    let next = read();
                    assert!(matches!(next.pixels.update, Some((_, Changes::Rect(r))) if r == area));
                    assert_eq!(next.raw().data.as_ptr() == ptr, !busy);
                    if let Some(held) = held {
                        assert_eq!(held.raw().data, before);
                    }
                    assert_eq!(next.raw().data, raw.data);
                    let got = next.encode(rect, cap, None).unwrap();
                    let (fresh, scaled) = raw.encode_with_rows(rect, cap, None, None).unwrap();
                    assert_eq!(got.jpeg, fresh.jpeg);
                    assert_eq!(next.pixels.encoded.get().unwrap().scaled, scaled);
                    publish(&raw, Some(area));
                    assert!(Arc::ptr_eq(&read().pixels, &next.pixels));
                }
                // 提示漏掉行尾填充和大段像素，或超出边界，不能复用旧数据。
                for hint in [Damage::new(4, 0, 1, 97), Damage::new(256, 0, 2, 97)] {
                    raw.data[raw.stride - 1] ^= 1;
                    for y in 1..97 {
                        raw.data[y * raw.stride + 90] ^= 255;
                    }
                    publish(&raw, hint);
                    assert!(read().pixels.update.is_none());
                    assert_eq!(read().raw().data, raw.data);
                    assert_eq!(
                        read().encode(rect, cap, None).unwrap().jpeg,
                        raw.encode(rect, cap, None).unwrap().jpeg
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "release: compare actual publication and encoding of alternating narrow edits"]
    fn rectangle_cost() {
        let (w, h, cap) = (1920, 1080, 1280);
        let a = synthetic_frame(w, h, PixelFormat::BGRX, 0);
        let mut b = a.clone();
        let area = Damage::new(901, 0, 12, h).unwrap();
        for span in area.spans(a.stride, 4) {
            b.data[span].fill(0);
        }
        let (ready, _rx) = std::sync::mpsc::channel();
        let mut paths = [false, true].map(|_| {
            let f = PublishedFrame::new(a.clone());
            f.encode(a.full_rect(), cap, None).unwrap();
            (std::sync::Mutex::new(Some(Arc::new(f))), false)
        });
        pixels::compare_cost("1080p 12px column", ["rows", "rectangle"], |reuse| {
            let (slot, toggle) = &mut paths[reuse as usize];
            *toggle = !*toggle;
            let raw = if *toggle { &b } else { &a };
            PublishedFrame::publish_buffer(
                slot,
                [w, h],
                a.stride,
                a.format,
                raw.data.as_slice().into(),
                reuse.then_some(area),
                &ready,
            );
            slot.get_mut()
                .unwrap()
                .as_ref()
                .unwrap()
                .encode(a.full_rect(), cap, None)
                .unwrap()
                .jpeg
        });
    }

    #[test]
    fn scaled_local_changes_reuse_unchanged_output_rows_without_changing_jpeg() {
        let rect = [5, 3, 240, 85];
        let owner = Some(TargetBinding { pid: 42, start_time: 7 });
        let other = Some(TargetBinding { pid: 42, start_time: 8 });
        for format in [PixelFormat::BGRX, PixelFormat::RGBX, PixelFormat::RGB, PixelFormat::BGR] {
            for k in [2, 3, 4] {
                let mut raw = synthetic_frame(257, 97, format, 11);
                let cap = 240 / k;
                let previous = PublishedFrame::new(raw.clone());
                assert_eq!(previous.encode(rect, cap, owner).unwrap().width, cap);
                let publish = |r: &RawFrame| {
                    PublishedFrame::from_buffer(
                        Some(&previous),
                        [r.width, r.height],
                        r.stride,
                        r.format,
                        r.data.as_slice().into(),
                    )
                };
                // 裁剪外、同一输出行、中央、最后一个完整块和被舍弃的尾行。
                for row in [0, 3, 4, 47, 86, 87, 96] {
                    let start = row * raw.stride + 37 * usize::from(format.bits_per_pixel / 8);
                    raw.data[start..start + 48].fill(0);
                }
                for (crop, width, binding) in [
                    (rect, cap, owner),
                    ([7, 4, 240, 85], cap, owner),
                    (rect, 100, owner),
                    (rect, cap, other),
                ] {
                    let next = publish(&raw);
                    assert!(next.pixels.update.is_some());
                    let got = next.encode(crop, width, binding).unwrap();
                    let expected = raw.encode(crop, width, binding).unwrap();
                    assert_eq!(got.owner, binding);
                    assert_eq!(got.jpeg, expected.jpeg, "{format:?} k={k} crop={crop:?}");
                }
                let sparse = publish(&raw);
                raw.data[..raw.stride * 12].fill(0);
                let dense = publish(&raw);
                assert!(dense.pixels.update.is_none());
                assert_eq!(
                    dense.encode(rect, cap, owner).unwrap().jpeg,
                    raw.encode(rect, cap, owner).unwrap().jpeg
                );
                let old = Arc::downgrade(&previous.pixels);
                drop(previous);
                assert!(old.upgrade().is_none());
                assert!(sparse.encode(rect, cap, owner).is_ok());
            }
        }
    }

    #[test]
    #[ignore = "手动 release 基准：局部缩放缓存与完整缩放的同路径对照"]
    fn local_change_cost() {
        for (label, w, h, cap) in [("1080p", 1920, 1080, 1280), ("4K", 3840, 2160, 1280)] {
            let old = synthetic_frame(w, h, PixelFormat::BGRX, 0);
            let previous = PublishedFrame::new(old.clone());
            let rect = old.full_rect();
            previous.encode(rect, cap, None).unwrap();
            for (change, row) in [("first", 0), ("middle", h / 2), ("last", h - 1)] {
                let mut new = old.clone();
                new.data[row as usize * new.stride + 17 * 4] ^= 255;
                pixels::compare_cost(&format!("{label} {change}"), ["full scale", "changed rows"], |reuse| {
                    let f = PublishedFrame::from_buffer(
                        Some(&previous),
                        [w, h],
                        new.stride,
                        new.format,
                        new.data.as_slice().into(),
                    );
                    if reuse {
                        f.encode(rect, cap, None).unwrap().jpeg
                    } else {
                        f.raw().encode(rect, cap, None).unwrap().jpeg
                    }
                });
            }
        }
    }

    #[test]
    fn sparse_publication_reuses_only_exclusive_bytes_and_always_advances() {
        let (ready, rx) = std::sync::mpsc::channel();
        for format in [PixelFormat::BGRX, PixelFormat::RGB] {
            let mut raw = synthetic_frame(133, 75, format, 7);
            let rect = raw.full_rect();
            let slot = std::sync::Mutex::new(None);
            let publish = |r: &RawFrame| {
                PublishedFrame::publish_buffer(
                    &slot,
                    [r.width, r.height],
                    r.stride,
                    r.format,
                    r.data.as_slice().into(),
                    None,
                    &ready,
                )
            };
            let read = || slot.lock().unwrap().clone().unwrap();
            publish(&raw);
            assert_eq!(rx.try_recv(), Ok(Ok(())));
            for busy in [false, true, false] {
                let first = read();
                let before = first.encode(rect, 65, None).unwrap();
                let id = Arc::downgrade(&first);
                let ptr = first.raw().data.as_ptr();
                let held = busy.then_some(first);
                raw.data[31 * raw.stride..31 * raw.stride + 64]
                    .iter_mut()
                    .for_each(|b| *b ^= 255);
                *raw.data.last_mut().unwrap() ^= 255;
                publish(&raw);
                let next = read();
                assert!(!id.ptr_eq(&Arc::downgrade(&next)));
                assert_eq!(id.upgrade().is_some(), busy);
                assert_eq!(next.raw().data.as_ptr() == ptr, !busy);
                assert_eq!(next.raw().data, raw.data);
                assert_eq!(
                    next.encode(rect, 65, None).unwrap().jpeg,
                    raw.encode(rect, 65, None).unwrap().jpeg
                );
                if let Some(reader) = held {
                    assert_ne!(reader.raw().data, raw.data);
                    assert_eq!(reader.encode(rect, 65, None).unwrap().jpeg, before.jpeg);
                }
            }
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    #[ignore = "手动 release 基准：相邻 PipeWire 发布和编码，不接触桌面"]
    fn publication_cost() {
        for (w, h) in [(1920, 1080), (3840, 2160)] {
            let base = synthetic_frame(w, h, PixelFormat::BGRX, 0);
            let rect = base.full_rect();
            let end = base.data.len() - 2;
            let (ready, _rx) = std::sync::mpsc::channel();
            for (change, pos) in [
                ("same", None),
                ("first", Some(0)),
                ("last", Some(end)),
                ("near-end", Some(end - base.stride)),
                ("cursor", Some(base.data.len() / 2)),
                ("redraw", Some(0)),
            ] {
                let mut changed = base.clone();
                if change == "redraw" {
                    for byte in &mut changed.data {
                        *byte ^= 255;
                    }
                } else if change == "cursor" {
                    for row in changed.data.chunks_mut(base.stride).skip(h as usize / 2).take(32) {
                        row[..32 * 4].fill(255);
                    }
                } else if let Some(i) = pos {
                    changed.data[i] ^= 255;
                }
                // 两条路径各自轮换相同的两帧；上一帧仍在发布槽，但没有外部读者。
                let slots = [false, true].map(|_| {
                    let f = Arc::new(PublishedFrame::new(base.clone()));
                    f.encode(rect, 1280, None).unwrap();
                    std::sync::Mutex::new(Some(f))
                });
                let mut flip = [false; 2];
                pixels::compare_cost(&format!("{w}x{h} {change}"), ["copy", "compare"], |reuse| {
                    let i = usize::from(reuse);
                    flip[i] = !flip[i];
                    let raw = if flip[i] { &changed } else { &base };
                    let slot = &slots[i];
                    if reuse {
                        PublishedFrame::publish_buffer(
                            slot,
                            [w, h],
                            raw.stride,
                            raw.format,
                            raw.data.as_slice().into(),
                            None,
                            &ready,
                        );
                    } else {
                        crate::portal::publish_frame(slot, Arc::new(PublishedFrame::new(raw.clone())), &ready);
                    }
                    let f = slot.lock().unwrap().clone().unwrap();
                    f.encode(rect, 1280, None).unwrap().jpeg
                });
            }
        }
    }

    #[test]
    fn jpeg_reuse_requires_the_same_region_width_and_owner() {
        let f = PublishedFrame::new(synthetic_frame(64, 32, PixelFormat::BGRX, 0));
        let rect = f.raw().full_rect();
        let owner = Some(TargetBinding { pid: 42, start_time: 7 });
        let other = Some(TargetBinding { pid: 42, start_time: 8 });
        let mut first = f.encode(rect, 64, owner).unwrap();
        first.jpeg.clear();
        for (region, cap, binding) in [
            (rect, 64, owner),
            ([1, 0, 64, 32], 64, owner),
            (rect, 32, owner),
            (rect, 64, other),
            (rect, 64, None),
            (rect, 64, owner),
        ] {
            let expected = f.raw().encode(region, cap, binding).unwrap();
            let got = f.encode(region, cap, binding).unwrap();
            assert_eq!(
                (got.width, got.height, got.owner),
                (expected.width, expected.height, binding)
            );
            assert_eq!(got.jpeg, expected.jpeg);
        }
        let mut short = synthetic_frame(64, 32, PixelFormat::BGRX, 0);
        short.data.pop();
        let broken = PublishedFrame::new(short);
        assert!(broken.encode(rect, 64, owner).is_err());
        assert!(broken.pixels.encoded.get().is_none());
    }

    #[test]
    fn portal_jpeg_matches_canvas_for_packed_and_fallback_paths() {
        let owner = Some(TargetBinding { pid: 42, start_time: 7 });
        for format in [PixelFormat::BGRX, PixelFormat::RGBX, PixelFormat::RGB, PixelFormat::BGR] {
            for padding in [0, 7] {
                let mut f = synthetic_frame(39, 23, format, padding);
                for rect in [
                    f.full_rect(),
                    [1, 0, 38, 23],
                    [3, 3, 36, 20],
                    [0, 1, 39, 20],
                    [1, 2, 33, 21],
                    [-1, 1, 39, 23],
                    [3, 2, 39, 22],
                ] {
                    for cap in [0, 39, 20, 13, 10, 8] {
                        let canvas = f.canvas(rect).unwrap();
                        let expected = canvas.fit_width_scalar(pixels::scale_factor(canvas.width, cap));
                        let got = f.encode(rect, cap, owner).unwrap();
                        assert_eq!(got.owner, owner);
                        assert_eq!((got.width, got.height), (expected.width, expected.height));
                        assert_eq!(got.jpeg, expected.jpeg(pixels::JPEG_QUALITY).unwrap());
                    }
                }
                f.data.pop();
                for cap in [39, 20, 13, 10] {
                    for rect in [f.full_rect(), [1, 1, 36, 16]] {
                        assert_eq!(f.encode(rect, cap, None).unwrap_err(), "short image");
                    }
                }
                f.stride = usize::MAX;
                assert_eq!(f.encode(f.full_rect(), 13, None).unwrap_err(), "short image");
            }
        }
    }

    use crate::pixels::compare_cost;

    #[test]
    #[ignore = "手动 release 基准：Portal 辅助程序与 X11 共用的 RGB 转换"]
    fn packed_rgb_cost() {
        for (name, format) in [("BGRx", PixelFormat::BGRX), ("RGBx", PixelFormat::RGBX)] {
            for (w, padding) in [(1920, 0), (1919, 4)] {
                let f = synthetic_frame(w, 1080, format, padding);
                compare_cost(&format!("{name} {w}x1080"), ["extend", "rows"], |rows| {
                    if rows {
                        return pixels::to_rgb(&f.data, f.width, f.height, f.stride, f.format).unwrap();
                    }
                    let mut out = Vec::with_capacity(w as usize * 1080 * 3);
                    for row in f.data.chunks(f.stride) {
                        let pixels = row[..w as usize * 4].chunks_exact(4);
                        if format == PixelFormat::BGRX {
                            out.extend(pixels.flat_map(|p| [p[2], p[1], p[0]]));
                        } else {
                            out.extend(pixels.flat_map(|p| [p[0], p[1], p[2]]));
                        }
                    }
                    out
                });
            }
        }
    }

    #[test]
    #[ignore = "手动 release 基准：同一帧重读和新帧首次编码，不连接桌面"]
    fn portal_repeat_cost() {
        for cap in [1280, 1920] {
            let mut f = PublishedFrame::new(synthetic_frame(1920, 1080, PixelFormat::BGRX, 0));
            let rect = f.raw().full_rect();
            let jpeg = f.encode(rect, cap, None).unwrap().jpeg;
            println!("1920x1080 cap={cap} cached_bytes={}", jpeg.len());
            for (path, cold) in [("repeat", false), ("first", true)] {
                compare_cost(&format!("cap={cap}"), ["uncached", path], |cached| {
                    if !cached {
                        return f.raw().encode(rect, cap, None).unwrap().jpeg;
                    }
                    if cold {
                        Arc::get_mut(&mut f.pixels).unwrap().encoded.take();
                    }
                    f.encode(rect, cap, None).unwrap().jpeg
                });
            }
        }
    }

    #[test]
    #[ignore = "手动 release 基准：对比改动前的紧凑两倍路径或带画布的缩放路径"]
    fn portal_scale_cost() {
        for (w, h, cap, padding, inset) in [
            (1920, 1080, 1280, 0, 0),
            (2560, 1440, 1280, 0, 0),
            (1920, 1080, 1280, 16, 1),
            (3840, 2160, 1280, 0, 0),
            (3840, 2160, 960, 0, 0),
        ] {
            let f = synthetic_frame(w, h, PixelFormat::BGRX, padding);
            let rect = [inset, inset, i64::from(w) - inset, i64::from(h) - inset];
            let k = pixels::scale_factor(rect[2] as u32, cap);
            let label = format!("{w}x{h} cap={cap} padding={padding} inset={inset}");
            compare_cost(&label, ["previous", "direct"], |direct| {
                if direct {
                    f.encode(rect, cap, None).unwrap().jpeg
                } else if k == 2 && padding == 0 && rect == f.full_rect() {
                    let half = half_size(&f.data, f.stride);
                    pixels::encode_jpeg(
                        &half,
                        w / 2,
                        h / 2,
                        None,
                        jpeg_encoder::ColorType::Bgr,
                        pixels::JPEG_QUALITY,
                    )
                    .unwrap()
                } else {
                    f.canvas(rect)
                        .unwrap()
                        .fit_width_scalar(k)
                        .jpeg(pixels::JPEG_QUALITY)
                        .unwrap()
                }
            });
        }
    }

    #[test]
    #[ignore = "手动 release 基准：从合成 PipeWire 帧到 JPEG，不请求真实桌面"]
    fn portal_jpeg_cost() {
        for (w, h, cap) in [
            (1280, 720, 1280),
            (1920, 1080, 1920),
            (1920, 1080, 1280),
            (2560, 1440, 1280),
        ] {
            let f = synthetic_frame(w, h, PixelFormat::BGRX, 0);
            let rect = f.full_rect();
            compare_cost(&format!("{w}x{h} cap={cap}"), ["canvas", "direct"], |direct| {
                if direct {
                    f.encode(rect, cap, None).unwrap().jpeg
                } else {
                    f.canvas(rect)
                        .unwrap()
                        .fit_width(cap)
                        .jpeg(pixels::JPEG_QUALITY)
                        .unwrap()
                }
            });
        }
    }

    #[test]
    #[ignore = "手动 release 基准：原尺寸带填充的裁剪，不请求真实桌面"]
    fn jpeg_crop_cost() {
        let frame = synthetic_frame(1920, 1080, PixelFormat::BGRX, 16);
        let rect = [17, 9, 1280, 720];
        compare_cost("1280x720 crop", ["canvas", "rows"], |direct| {
            if direct {
                frame.encode(rect, 0, None).unwrap().jpeg
            } else {
                let canvas = frame.canvas(rect).unwrap();
                let mut jpeg = Vec::new();
                jpeg_encoder::Encoder::new(&mut jpeg, pixels::JPEG_QUALITY)
                    .encode(&canvas.rgb, 1280, 720, jpeg_encoder::ColorType::Rgb)
                    .unwrap();
                jpeg
            }
        });
    }

    #[test]
    #[ignore = "手动 release 基准：合成 Private 帧，不请求真实桌面"]
    fn portal_frame_cost() {
        use std::hint::black_box;

        for (w, h) in [(1280, 720), (1920, 1080)] {
            let frame = Arc::new(RawFrame {
                width: w,
                height: h,
                stride: w as usize * 4,
                format: PixelFormat::BGRX,
                data: (0..w * h * 4).map(|i| i as u8).collect(),
            });
            let rect = [0, 0, i64::from(w), i64::from(h)];
            let render = |shared: bool| {
                if shared {
                    // display_bounds、windows、grab；grab 不再单独读取一次尺寸。
                    black_box(frame.clone());
                    black_box(frame.clone());
                    return black_box(frame.clone()).canvas(rect).unwrap();
                }
                black_box((*frame).clone());
                black_box((*frame).clone());
                let f = black_box((*frame).clone());
                black_box((*frame).clone());
                let rgb = pixels::to_rgb(&f.data, w, h, f.stride, f.format).unwrap();
                let mut canvas = Canvas::black(w, h);
                canvas.paste(&rgb, w, h, 0, 0, rect);
                canvas
            };
            compare_cost(&format!("{w}x{h}"), ["copy", "shared"], render);
        }
    }

    fn streams(props: HashMap<&'static str, Value<'static>>) -> Vec<Stream> {
        parse_streams(&Value::Value(Box::new(Value::from(vec![(99u32, props)]))))
    }

    #[test]
    fn a_stream_keeps_its_pipewire_serial() {
        let props = HashMap::from([
            ("source_type", Value::from(portal::SOURCE_MONITOR)),
            ("pipewire-serial", Value::from(4242u64)),
        ]);
        let want = Stream {
            node: 99,
            source_type: Some(portal::SOURCE_MONITOR),
            serial: Some(4242),
            ..Default::default()
        };
        assert_eq!(streams(props), vec![want]);
    }

    #[test]
    fn a_stream_without_a_serial_still_parses() {
        let props = HashMap::from([("size", Value::from((1920i32, 1080i32)))]);
        let want = Stream {
            node: 99,
            size: Some([1920, 1080]),
            ..Default::default()
        };
        assert_eq!(streams(props), vec![want]);
    }
}
