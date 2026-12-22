//! X11 backends (Linux only): the window list, full-screen capture from the
//! root window, Private-mode capture from the target's own window pixmaps
//! (Composite), XTest input for drive mode and the XInput2 monitor.
//!
//! Never run on real Linux by its author: built and cross-checked from macOS
//! (`cargo check --target x86_64-unknown-linux-gnu`); the Xvfb end-to-end test
//! (`clients/linux/scripts/e2e.sh`) exercises it on a Linux runner.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Sender;
use std::time::Instant;

use freefall_client_core::backend::{Capture, Frame, Input};
use freefall_client_core::plan::{Held, PlannedEvent};
use freefall_client_core::privacy::{CapturePlan, ProcessProbe, TargetBinding, WindowInfo};
use freefall_client_core::protocol::{DisplayInfo, Mode};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::composite::{self, ConnectionExt as _};
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xfixes::{self, ConnectionExt as _};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    self, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, ImageFormat, ImageOrder, MapState, Window,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::input::{self, Op};
use crate::keysyms;
use crate::monitor;
use crate::pixels::{self, Canvas, PixelFormat, RawFrame};
use crate::proc::ProcProbe;
use crate::target::Candidate;
use crate::windows::{self, Owned, PaintTracker, X11Window};

fn e<E: std::fmt::Display>(err: E) -> String {
    format!("x11: {err}")
}

struct Atoms {
    client_list_stacking: u32,
    client_list: u32,
    wm_pid: u32,
    wm_state: u32,
    wm_state_hidden: u32,
}

/// One X connection with what every backend needs from it.
pub struct X11 {
    conn: RustConnection,
    screen: usize,
    root: Window,
    atoms: Atoms,
    require_local_pids: bool,
    shm: RefCell<shm::Shm>,
}

mod shm;

impl X11 {
    pub fn connect() -> Result<X11, String> {
        let (conn, screen) = RustConnection::connect(None).map_err(e)?;
        let root = conn.setup().roots[screen].root;
        let atom = |name: &[u8]| -> Result<u32, String> {
            Ok(conn.intern_atom(false, name).map_err(e)?.reply().map_err(e)?.atom)
        };
        let atoms = Atoms {
            client_list_stacking: atom(b"_NET_CLIENT_LIST_STACKING")?,
            client_list: atom(b"_NET_CLIENT_LIST")?,
            wm_pid: atom(b"_NET_WM_PID")?,
            wm_state: atom(b"_NET_WM_STATE")?,
            wm_state_hidden: atom(b"_NET_WM_STATE_HIDDEN")?,
        };
        Ok(X11 {
            conn,
            screen,
            root,
            atoms,
            require_local_pids: false,
            shm: RefCell::default(),
        })
    }

    /// 先用自己的连接确认服务器能返回本机进程 ID，之后每次枚举都核对窗口。
    pub(crate) fn require_local_pids(&mut self) -> Result<(), String> {
        use x11rb::protocol::res::ConnectionExt as _;
        let version = self.conn.res_query_version(1, 2).ok().and_then(|c| c.reply().ok());
        if !version.is_some_and(|v| (v.server_major, v.server_minor) >= (1, 2))
            || self.local_pid(self.conn.setup().resource_id_base) != Some(std::process::id())
        {
            return Err("Private viewing without AT-SPI needs XRes 1.2 with local process IDs".into());
        }
        self.require_local_pids = true;
        Ok(())
    }

    fn local_pid(&self, client: u32) -> Option<u32> {
        use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
        let mask = ClientIdMask::LOCAL_CLIENT_PID;
        let reply = self
            .conn
            .res_query_client_ids(&[ClientIdSpec { client, mask }])
            .ok()?
            .reply()
            .ok()?;
        let [id] = reply.ids.as_slice() else { return None };
        let [pid] = id.value.as_slice() else { return None };
        (id.spec.mask == mask && *pid != 0).then_some(*pid)
    }

    fn prop32(&self, w: Window, prop: u32, kind: impl Into<u32>, max: u32) -> Vec<u32> {
        self.conn
            .get_property(false, w, prop, kind.into(), 0, max)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().map(|v| v.collect()))
            .unwrap_or_default()
    }

    /// Top-level ancestor (child of the root) of `w`.
    fn frame_of(&self, mut w: Window) -> Option<Window> {
        for _ in 0..32 {
            let tree = self.conn.query_tree(w).ok()?.reply().ok()?;
            if tree.parent == self.root || tree.parent == x11rb::NONE {
                return Some(w);
            }
            w = tree.parent;
        }
        None
    }

    fn describe(&self, id: Window) -> Option<X11Window> {
        let attrs = self.conn.get_window_attributes(id).ok()?.reply().ok()?;
        let geo = self.conn.get_geometry(id).ok()?.reply().ok()?;
        let at = self
            .conn
            .translate_coordinates(id, self.root, 0, 0)
            .ok()?
            .reply()
            .ok()?;
        let frame = self.frame_of(id)?;
        let offset = if frame == id {
            [0, 0]
        } else {
            let o = self.conn.translate_coordinates(id, frame, 0, 0).ok()?.reply().ok()?;
            [o.dst_x as i32, o.dst_y as i32]
        };
        let pid = self
            .prop32(id, self.atoms.wm_pid, AtomEnum::CARDINAL, 1)
            .first()
            .copied();
        let pid = if self.require_local_pids {
            let actual = self.local_pid(id)?;
            if pid.is_some_and(|declared| declared != actual) {
                return None;
            }
            Some(actual)
        } else {
            pid
        };
        let hidden = self
            .prop32(id, self.atoms.wm_state, AtomEnum::ATOM, 64)
            .contains(&self.atoms.wm_state_hidden);
        Some(X11Window {
            id,
            frame,
            pid,
            rect: [at.dst_x as i32, at.dst_y as i32, geo.width as i32, geo.height as i32],
            offset,
            viewable: attrs.map_state == MapState::VIEWABLE,
            hidden,
        })
    }

    /// Managed windows bottom to top (`_NET_CLIENT_LIST_STACKING`, else
    /// `_NET_CLIENT_LIST`), plus override-redirect top-levels (menus,
    /// tooltips) that carry a pid. Without a window manager: the root's
    /// mapped children that carry a pid.
    pub fn list(&self) -> Vec<X11Window> {
        let mut ids = self.prop32(self.root, self.atoms.client_list_stacking, AtomEnum::WINDOW, 4096);
        if ids.is_empty() {
            ids = self.prop32(self.root, self.atoms.client_list, AtomEnum::WINDOW, 4096);
        }
        let managed = !ids.is_empty();
        let children = self
            .conn
            .query_tree(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|t| t.children)
            .unwrap_or_default();
        let mut seen: HashSet<Window> = ids.iter().copied().collect();
        for c in children {
            if seen.contains(&c) {
                continue;
            }
            let extra = if managed {
                self.conn
                    .get_window_attributes(c)
                    .ok()
                    .and_then(|a| a.reply().ok())
                    .is_some_and(|a| a.override_redirect)
            } else {
                true
            };
            if extra {
                ids.push(c);
                seen.insert(c);
            }
        }
        ids.into_iter()
            .filter_map(|id| self.describe(id))
            .filter(|w| w.pid.is_some())
            .collect()
    }

    /// Monitors from RandR, primary first; the whole screen without RandR.
    pub fn monitors(&self) -> Vec<[f64; 4]> {
        let mut out: Vec<(bool, [f64; 4])> = self
            .conn
            .randr_get_monitors(self.root, true)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| {
                r.monitors
                    .iter()
                    .map(|m| (m.primary, [m.x as f64, m.y as f64, m.width as f64, m.height as f64]))
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by_key(|(primary, _)| !*primary);
        if out.is_empty() {
            let s = &self.conn.setup().roots[self.screen];
            out.push((true, [0.0, 0.0, s.width_in_pixels as f64, s.height_in_pixels as f64]));
        }
        out.into_iter().map(|(_, r)| r).collect()
    }

    fn format(&self, depth: u8, visual: u32) -> Result<PixelFormat, String> {
        let setup = self.conn.setup();
        let pf = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == depth)
            .ok_or("no pixmap format for the depth")?;
        let v = setup
            .roots
            .iter()
            .flat_map(|s| s.allowed_depths.iter())
            .flat_map(|d| d.visuals.iter())
            .find(|v| v.visual_id == visual)
            .ok_or("unknown visual")?;
        Ok(PixelFormat {
            bits_per_pixel: pf.bits_per_pixel,
            red_mask: v.red_mask,
            green_mask: v.green_mask,
            blue_mask: v.blue_mask,
            lsb_first: setup.image_byte_order == ImageOrder::LSB_FIRST,
        })
    }

    fn scanline_pad(&self, depth: u8) -> u8 {
        self.conn
            .setup()
            .pixmap_formats
            .iter()
            .find(|f| f.depth == depth)
            .map(|f| f.scanline_pad)
            .unwrap_or(32)
    }

    /// 保留原始行布局，整屏无需先展开为 RGB。
    fn image(&self, drawable: u32, visual: u32, x: i16, y: i16, w: u16, h: u16) -> Result<RawFrame, String> {
        let shared = self.shm.borrow_mut().image(&self.conn, drawable, [x, y], [w, h]);
        // A failed shared read (also a real BadMatch) repeats as GetImage, which reports it.
        let pooled = shared.is_some();
        let (depth, reply_visual, mut data) = match shared {
            Some(image) => image,
            None => {
                let r = self
                    .conn
                    .get_image(ImageFormat::Z_PIXMAP, drawable, x, y, w, h, !0)
                    .map_err(e)?
                    .reply()
                    .map_err(e)?;
                (r.depth, r.visual, r.data)
            }
        };
        let visual = if reply_visual != x11rb::NONE {
            reply_visual
        } else {
            visual
        };
        let f = self.format(depth, visual)?;
        let stride = pixels::x11_stride(w as u32, f.bits_per_pixel, self.scanline_pad(depth));
        // The server leaves row padding of a reused segment untouched; GetImage sends zeros.
        let row = (usize::from(w) * usize::from(f.bits_per_pixel)).div_ceil(8);
        if pooled && stride > row {
            data.chunks_mut(stride).for_each(|r| {
                let start = row.min(r.len());
                r[start..].fill(0);
            });
        }
        Ok(RawFrame {
            width: w.into(),
            height: h.into(),
            stride,
            format: f,
            data,
        })
    }

    fn keyboard_map(&self) -> Result<(u8, u8, Vec<u32>), String> {
        let s = self.conn.setup();
        let (min, max) = (s.min_keycode, s.max_keycode);
        let r = self
            .conn
            .get_keyboard_mapping(min, max - min + 1)
            .map_err(e)?
            .reply()
            .map_err(e)?;
        Ok((min, r.keysyms_per_keycode, r.keysyms))
    }

    /// Keycodes whose first two columns hold `keysym`, with whether Shift is needed.
    fn keycodes_for(&self, keysym: u32) -> Result<Vec<(u8, bool)>, String> {
        let (min, per, syms) = self.keyboard_map()?;
        let per = per.max(1) as usize;
        let mut out = Vec::new();
        for (i, chunk) in syms.chunks(per).enumerate() {
            if chunk.first() == Some(&keysym) {
                out.push((min + i as u8, false));
            } else if chunk.get(1) == Some(&keysym) {
                out.push((min + i as u8, true));
            }
        }
        Ok(out)
    }

    /// The pointer position in root coordinates.
    pub fn pointer(&self) -> Result<(i16, i16), String> {
        let p = self.conn.query_pointer(self.root).map_err(e)?.reply().map_err(e)?;
        Ok((p.root_x, p.root_y))
    }

    /// Candidates for `--private`: every process that owns a window, by
    /// /proc name, executable and WM_CLASS.
    pub fn candidates(&self, probe: &dyn ProcessProbe) -> Vec<Candidate> {
        self.candidates_for(probe, None)
    }

    pub(crate) fn candidates_for(&self, probe: &dyn ProcessProbe, pid_filter: Option<u32>) -> Vec<Candidate> {
        let mut out = Vec::new();
        for w in self.list() {
            let Some(pid) = w.pid else { continue };
            if pid_filter.is_some_and(|wanted| wanted != pid) {
                continue;
            }
            let Some(start_time) = probe.start_time(pid) else {
                continue;
            };
            if pid_filter.is_some() {
                out.push(Candidate {
                    binding: TargetBinding { pid, start_time },
                    names: Vec::new(),
                });
                continue;
            }
            let mut names = crate::proc::names(pid);
            let class = self
                .conn
                .get_property(false, w.id, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| r.value)
                .unwrap_or_default();
            names.extend(
                class
                    .split(|b| *b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8_lossy(s).into_owned()),
            );
            out.push(Candidate {
                binding: TargetBinding { pid, start_time },
                names,
            });
        }
        out
    }
}

// ------------------------------------------------------------------ capture

mod incremental;

pub struct X11Capture {
    x: X11,
    parts: Option<xfixes::Region>,
    cache: RefCell<Option<incremental::Cache>>,
    probe: ProcProbe,
    /// Private mode: the only app instance frames may be built from.
    target: Option<TargetBinding>,
    /// Frames this capture redirected (Automatic) with their Damage object;
    /// unredirected and destroyed on drop.
    redirected: RefCell<HashMap<Window, u32>>,
    /// Which redirected frames hold only their app's own pixels.
    paint: RefCell<PaintTracker>,
    private_ok: bool,
    page: std::cell::OnceCell<Option<crate::cdp::DesktopPage>>,
    page_dirty: std::cell::Cell<bool>,
    canvas_boxes: Vec<[u32; 5]>,
}

impl X11Capture {
    pub fn new(x: X11, target: Option<TargetBinding>) -> Result<X11Capture, String> {
        let has = |name: &'static str| x.conn.extension_information(name).ok().flatten().is_some();
        let private_ok = has(composite::X11_EXTENSION_NAME)
            && has(damage::X11_EXTENSION_NAME)
            && x.conn
                .composite_query_version(0, 4)
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some()
            && x.conn
                .damage_query_version(1, 1)
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some();
        if target.is_some() && !private_ok {
            return Err("Private mode needs the X Composite and Damage extensions, which this X server lacks".into());
        }
        let parts = target.and_then(|_| {
            let version = x.conn.xfixes_query_version(2, 0).ok()?.reply().ok()?;
            if version.major_version < 2 {
                return None;
            }
            let region = x.conn.generate_id().ok()?;
            x.conn.xfixes_create_region(region, &[]).ok()?.check().ok()?;
            Some(region)
        });
        Ok(X11Capture {
            x,
            parts,
            cache: RefCell::new(None),
            probe: ProcProbe,
            target,
            redirected: RefCell::new(HashMap::new()),
            paint: RefCell::new(PaintTracker::default()),
            private_ok,
            page: std::cell::OnceCell::new(),
            page_dirty: std::cell::Cell::new(false),
            canvas_boxes: Vec::new(),
        })
    }

    fn sample_page(
        &mut self,
        w: &X11Window,
        target: TargetBinding,
        region: [f64; 4],
    ) -> Option<crate::cdp::PageSample> {
        // The consent gate precedes the first private grab, not backend construction.
        self.page.get_or_init(|| crate::cdp::DesktopPage::configured(target));
        let slot = self.page.get_mut()?;
        let page = slot.as_mut()?;
        // An interrupted check must leave the next sample cold, including X errors.
        if self.page_dirty.replace(true) {
            page.invalidate();
        }
        if self.x.local_pid(w.id) != Some(target.pid)
            || self.probe.start_time(target.pid) != Some(target.start_time)
            || self.x.conn.get_input_focus().ok()?.reply().ok()?.focus != w.id
            || self.x.describe(w.id).as_ref() != Some(w)
        {
            return None;
        }
        match page.sample(w, region) {
            Ok(sample) => {
                self.page_dirty.set(sample.is_none());
                sample
            }
            Err(_) => {
                *slot = None;
                eprintln!(
                    "Canvas connection lost. Continuing with normal observation; restart the session to reconnect."
                );
                None
            }
        }
    }

    fn owned(&self) -> Vec<Owned> {
        windows::owned(&self.x.list(), &self.probe)
    }

    /// Redirect each of the target's frames once, watch it for drawing
    /// (Damage) and for map and size changes (StructureNotify), and ask the
    /// app to repaint it all. Frames seen before keep their state.
    fn track_target(&self, owned: &[Owned], target: TargetBinding) -> Result<(), String> {
        for o in owned
            .iter()
            .filter(|o| o.owner == target && o.win.viewable && !o.win.hidden)
        {
            let w = &o.win;
            let client = [w.offset[0], w.offset[1], w.rect[2], w.rect[3]];
            if self.paint.borrow().tracked(w.frame) {
                self.paint.borrow_mut().update_client(w.frame, client);
                continue;
            }
            let c = &self.x.conn;
            // Read before the redirect: a resize in between leaves a stale
            // size, so the next ConfigureNotify resets (never the reverse).
            let geo = c.get_geometry(w.frame).map_err(e)?.reply().map_err(e)?;
            c.composite_redirect_window(w.frame, composite::Redirect::AUTOMATIC)
                .map_err(e)?
                .check()
                .map_err(e)?;
            c.change_window_attributes(
                w.frame,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
            )
            .map_err(e)?;
            // Created after the redirect: the server's seed copy is never
            // reported, only drawing that happens from now on.
            let damage = c.generate_id().map_err(e)?;
            c.damage_create(damage, w.frame, damage::ReportLevel::BOUNDING_BOX)
                .map_err(e)?;
            c.clear_area(true, w.id, 0, 0, 0, 0).map_err(e)?;
            self.redirected.borrow_mut().insert(w.frame, damage);
            self.paint
                .borrow_mut()
                .track(w.frame, client, [geo.width as i32, geo.height as i32]);
        }
        Ok(())
    }

    /// Apply every pending Damage, map and configure event.
    fn pump(&self) -> Result<(), String> {
        self.x.conn.sync().map_err(e)?;
        let mut cache = self.cache.borrow_mut();
        let mut subtract = None;
        while let Some(event) = self.x.conn.poll_for_event().map_err(e)? {
            // This connection tracks Damage and structure for the target. Keep
            // the signal through windows() until the next page sample consumes it.
            self.page_dirty.set(true);
            let mut paint = self.paint.borrow_mut();
            if !matches!(event, Event::DamageNotify(_)) {
                *cache = None;
            }
            match event {
                Event::DamageNotify(d) => {
                    paint.on_damage(
                        d.drawable,
                        [
                            d.area.x as i32,
                            d.area.y as i32,
                            d.area.width as i32,
                            d.area.height as i32,
                        ],
                    );
                    // 仅缓存窗口需要取回累计区域。同一批事件只取一次，不改变上面的重绘判定。
                    if let Some(old) = cache.as_mut().filter(|c| c.drawable() == d.drawable) {
                        if let Some(parts) = self.parts {
                            subtract = Some((d.damage, parts));
                            continue;
                        }
                        old.record(d.area);
                    }
                    let _ = self.x.conn.damage_subtract(d.damage, x11rb::NONE, x11rb::NONE);
                }
                Event::MapNotify(m) => paint.on_map_change(m.window),
                Event::UnmapNotify(u) => paint.on_map_change(u.window),
                Event::ConfigureNotify(c) => paint.on_configure(c.window, c.width as i32, c.height as i32),
                Event::DestroyNotify(d) => {
                    paint.forget(d.window);
                    self.redirected.borrow_mut().remove(&d.window);
                }
                _ => {}
            }
        }
        if let Some((id, parts)) = subtract {
            let c = &self.x.conn;
            let clear = c.damage_subtract(id, x11rb::NONE, parts).map_err(e)?;
            let region = c.xfixes_fetch_region(parts).map_err(e)?.reply();
            match (clear.check(), region, cache.as_mut()) {
                (Ok(()), Ok(r), Some(old)) => old.record(r.extents),
                _ => *cache = None,
            }
        }
        self.x.conn.flush().map_err(e)
    }

    fn full(&self, plan: &CapturePlan) -> Result<RawFrame, String> {
        let [x, y, w, h] = plan.region.map(|v| v.round() as i64);
        let root_visual = self.x.conn.setup().roots[self.x.screen].root_visual;
        let w = u16::try_from(w).map_err(|_| "invalid X11 width")?;
        let h = u16::try_from(h).map_err(|_| "invalid X11 height")?;
        self.x.image(self.x.root, root_visual, x as i16, y as i16, w, h)
    }

    /// 只返回在读取前后均通过重绘检查的目标窗口。
    fn private_layers(
        &mut self,
        target: TargetBinding,
        plan: &CapturePlan,
        display: [f64; 4],
    ) -> Result<Vec<incremental::Layer>, String> {
        if !self.private_ok {
            return Err("no Composite or Damage".into());
        }
        let keep = plan.keep.as_deref().ok_or("Private mode without a window list")?;
        let owned = self.owned();
        self.track_target(&owned, target)?;
        self.pump()?;
        let sources = windows::private_sources(&owned, target, keep, display)?;
        let size = [plan.region[2].round() as u32, plan.region[3].round() as u32];
        let mut reads = Vec::new();
        for w in &sources {
            // Not yet repainted since its pixmap was (re)made: its pixels may
            // be another window's. Leave it black.
            if !self.paint.borrow().painted(w.frame) {
                continue;
            }
            let before = if sources.len() == 1 && keep == [w.rect.map(f64::from)] {
                self.sample_page(w, target, plan.region)
            } else {
                None
            };
            let visual = self
                .x
                .conn
                .get_window_attributes(w.frame)
                .map_err(e)?
                .reply()
                .map_err(e)?
                .visual;
            let pixmap = self.x.conn.generate_id().map_err(e)?;
            self.x
                .conn
                .composite_name_window_pixmap(w.frame, pixmap)
                .map_err(e)?
                .check()
                .map_err(e)?;
            let (cw, ch) = (
                w.rect[2].clamp(1, u16::MAX as i32) as u16,
                w.rect[3].clamp(1, u16::MAX as i32) as u16,
            );
            let image = self
                .x
                .image(pixmap, visual, w.offset[0] as i16, w.offset[1] as i16, cw, ch);
            let _ = self.x.conn.free_pixmap(pixmap);
            let raw = image?;
            if let Some(first) = before
                && self.sample_page(w, target, plan.region).as_ref() == Some(&first)
            {
                self.canvas_boxes = first.boxes;
            }
            let clip = keep
                .iter()
                .map(|k| pixels::to_canvas(*k, plan.region, size))
                .find(|c| {
                    let r = pixels::to_canvas(w.rect.map(|v| v as f64), plan.region, size);
                    c[0] >= r[0] && c[1] >= r[1] && c[0] + c[2] <= r[0] + r[2] && c[1] + c[3] <= r[1] + r[3]
                })
                .ok_or("window outside the plan")?;
            let dx = (w.rect[0] as f64 - plan.region[0]).round() as i64;
            let dy = (w.rect[1] as f64 - plan.region[1]).round() as i64;
            reads.push((
                w.frame,
                incremental::Layer {
                    window: w.clone(),
                    raw,
                    offset: [dx, dy],
                    clip,
                },
            ));
        }
        // A resize or remap between the pump above and a read makes that read
        // a seed copy. Apply what arrived meanwhile; drop those windows.
        self.pump()?;
        Ok(self.paint.borrow().keep_painted(reads))
    }
}

impl X11Capture {
    /// The frame before scaling and JPEG, with the owner it reports.
    pub fn grab_canvas(&mut self, display: u32, plan: &CapturePlan) -> Result<(Canvas, Option<TargetBinding>), String> {
        self.cache.get_mut().take();
        let bounds = self.display_bounds(display).ok_or("unknown display")?;
        match (plan.keep.is_some(), self.target) {
            (false, _) => {
                let raw = self.full(plan)?;
                Ok((raw.canvas(raw.full_rect())?, None))
            }
            // Private mode: built only from the target's windows. Any failure
            // means no frame, never a fallback to the full screen.
            (true, Some(t)) => {
                let layers = self.private_layers(t, plan, bounds)?;
                let size = [plan.region[2].round() as u32, plan.region[3].round() as u32];
                Ok((incremental::compose(&layers, size)?, Some(t)))
            }
            (true, None) => Err("Private mode without a bound target".into()),
        }
    }
}

impl Drop for X11Capture {
    fn drop(&mut self) {
        if let Some(parts) = self.parts {
            let _ = self.x.conn.xfixes_destroy_region(parts);
        }
        for (w, damage) in self.redirected.borrow_mut().drain() {
            let _ = self.x.conn.damage_destroy(damage);
            let _ = self
                .x
                .conn
                .composite_unredirect_window(w, composite::Redirect::AUTOMATIC);
        }
        let _ = self.x.conn.flush();
    }
}

impl Capture for X11Capture {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.x
            .monitors()
            .iter()
            .enumerate()
            .map(|(i, m)| DisplayInfo {
                id: i as u32 + 1,
                width_pt: m[2],
                height_pt: m[3],
                scale: 1.0,
                origin: [m[0], m[1]],
            })
            .collect()
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        self.x.monitors().get(display.checked_sub(1)? as usize).copied()
    }

    fn windows(&self) -> Vec<WindowInfo> {
        let owned = self.owned();
        // A target window counts as on screen only once the app has drawn
        // over its whole pixmap after the redirect (Damage). Until then
        // Private mode sends no frame of it; on any X error, none at all.
        let tracked = self.target.is_some_and(|target| {
            self.private_ok && self.track_target(&owned, target).and_then(|_| self.pump()).is_ok()
        });
        let paint = self.paint.borrow();
        windows::private_infos(&owned, self.target, |frame| tracked && paint.painted(frame))
    }

    fn take_canvas_boxes(&mut self) -> Vec<[u32; 5]> {
        std::mem::take(&mut self.canvas_boxes)
    }

    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        self.canvas_boxes.clear();
        // 仅整屏可直接编码根窗口。Private 始终经 Damage 校验、裁剪和黑底合成。
        let bounds = self.display_bounds(display).ok_or("unknown display")?;
        if plan.keep.is_none() {
            self.cache.get_mut().take();
            let raw = self.full(plan)?;
            return raw.encode(raw.full_rect(), pixels::frame_width(), None);
        }
        let owner = self.target.ok_or("Private mode without a bound target")?;
        let layers = self.private_layers(owner, plan, bounds).inspect_err(|_| {
            self.cache.get_mut().take();
        })?;
        incremental::encode(self.cache.get_mut(), layers, plan, owner, pixels::frame_width())
    }
}

// ------------------------------------------------------------------ drive-mode input

/// XTest input for drive mode only: it moves the user's pointer and goes to
/// the focused window. Refuses while the user holds a modifier.
pub struct XTestInput {
    x: X11,
    held: Held,
}

impl XTestInput {
    pub fn new(x: X11) -> Result<XTestInput, String> {
        x.conn
            .extension_information(x11rb::protocol::xtest::X11_EXTENSION_NAME)
            .map_err(e)?
            .ok_or("the X server lacks XTest")?;
        Ok(XTestInput {
            x,
            held: Held::default(),
        })
    }

    fn user_holds_modifier(&self) -> Result<bool, String> {
        let keys = self.x.conn.query_keymap().map_err(e)?.reply().map_err(e)?.keys;
        // A modifier the agent itself holds is not the user holding it.
        let mut ours = HashSet::new();
        for key in self.held.keys() {
            if let Ok(sym) = keysyms::keysym(key) {
                for (code, _) in self.x.keycodes_for(sym)? {
                    ours.insert(code);
                }
            }
        }
        for sym in keysyms::MODIFIERS {
            for (code, _) in self.x.keycodes_for(sym)? {
                if !ours.contains(&code) && keys[(code / 8) as usize] & (1 << (code % 8)) != 0 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<(), String> {
        self.x
            .conn
            .xtest_fake_input(kind, detail, 0, self.x.root, x, y, 0)
            .map_err(e)?;
        Ok(())
    }

    fn key(&self, keysym: u32, press: bool) -> Result<(), String> {
        let kind = if press {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        if let Some((code, shift)) = self.x.keycodes_for(keysym)?.into_iter().min_by_key(|(_, s)| *s) {
            let shift_code = if shift {
                self.x.keycodes_for(0xffe1)?.first().map(|(c, _)| *c)
            } else {
                None
            };
            if press && let Some(s) = shift_code {
                self.fake(xproto::KEY_PRESS_EVENT, s, 0, 0)?;
            }
            self.fake(kind, code, 0, 0)?;
            if !press && let Some(s) = shift_code {
                self.fake(xproto::KEY_RELEASE_EVENT, s, 0, 0)?;
            }
            return Ok(());
        }
        // Not on the keyboard: borrow an unused keycode for this keysym, as
        // xdotool does, and give it back after the release.
        let (min, per, syms) = self.x.keyboard_map()?;
        let per_n = per.max(1) as usize;
        let spare = syms
            .chunks(per_n)
            .enumerate()
            .rev()
            .find(|(_, c)| c.iter().all(|s| *s == 0))
            .map(|(i, _)| min + i as u8)
            .ok_or("bad_command: no free keycode for this character")?;
        let set = |sym: u32| -> Result<(), String> {
            self.x
                .conn
                .change_keyboard_mapping(1, spare, per, &vec![sym; per_n])
                .map_err(e)?
                .check()
                .map_err(e)
        };
        if press {
            set(keysym)?;
            self.x.conn.sync().map_err(e)?;
            self.fake(kind, spare, 0, 0)?;
        } else {
            self.fake(kind, spare, 0, 0)?;
            self.x.conn.sync().map_err(e)?;
            set(0)?;
        }
        Ok(())
    }
}

impl XTestInput {
    fn run_op(&mut self, op: &Op) -> Result<(), String> {
        match op {
            Op::Motion { x, y } => {
                self.fake(xproto::MOTION_NOTIFY_EVENT, 0, x.floor() as i16, y.floor() as i16)?;
            }
            Op::Button { button, press } => {
                let kind = if *press {
                    xproto::BUTTON_PRESS_EVENT
                } else {
                    xproto::BUTTON_RELEASE_EVENT
                };
                self.fake(kind, keysyms::x_button(*button), 0, 0)?;
            }
            Op::Scroll { x_button, count } => {
                for _ in 0..*count {
                    self.fake(xproto::BUTTON_PRESS_EVENT, *x_button, 0, 0)?;
                    if let Err(err) = self.fake(xproto::BUTTON_RELEASE_EVENT, *x_button, 0, 0) {
                        let _ = self.fake(xproto::BUTTON_RELEASE_EVENT, *x_button, 0, 0);
                        return Err(err);
                    }
                }
            }
            Op::Key { keysym, press } => self.key(*keysym, *press)?,
            Op::Sleep { ms } => {
                self.x.conn.flush().map_err(e)?;
                std::thread::sleep(std::time::Duration::from_millis(*ms));
            }
        }
        Ok(())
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
        self.x.conn.sync().map_err(e)?;
        self.held.clear();
        Ok(names)
    }
}

impl Input for XTestInput {
    fn name(&self) -> &'static str {
        "xtest"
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
        if self.user_holds_modifier()? {
            return Err("bad_command: the user holds a modifier key".into());
        }
        // Validate the whole batch before anything reaches the X server.
        let mut planned = Vec::with_capacity(events.len());
        for event in events {
            planned.push((event, input::ops(std::slice::from_ref(event))?));
        }
        for (event, ops) in planned {
            for (i, op) in ops.iter().enumerate() {
                if let Err(err) = self.run_op(op) {
                    // Release the presses this event already made, then
                    // everything held from earlier events.
                    // The failed operation is not known to have reached X;
                    // only undo operations that completed before it.
                    let _ = self.run_ops(&input::inverse_ops(&ops[..i]));
                    let _ = self.let_go();
                    return Err(err);
                }
            }
            self.held.apply(event);
        }
        self.x.conn.sync().map_err(e)?;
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

// ------------------------------------------------------------------ monitor

/// Start the XInput2 raw-event monitor on its own connection and thread.
pub fn start_monitor(tx: Sender<monitor::Signal>) -> Result<(), String> {
    let x = X11::connect()?;
    let v = x.conn.xinput_xi_query_version(2, 2).map_err(e)?.reply().map_err(e)?;
    if (v.major_version, v.minor_version) < (2, 0) {
        return Err("the X server lacks XInput 2".into());
    }
    let escape: Vec<u32> = x
        .keycodes_for(keysyms::ESCAPE)?
        .into_iter()
        .map(|(c, _)| c as u32)
        .collect();
    let devices = x
        .conn
        .xinput_xi_query_device(0u16)
        .map_err(e)?
        .reply()
        .map_err(e)?
        .infos;
    let xtest: Vec<u16> = devices
        .iter()
        .filter(|d| monitor::is_xtest_device(&String::from_utf8_lossy(&d.name)))
        .map(|d| d.deviceid)
        .collect();
    let mask = xinput::XIEventMask::RAW_KEY_PRESS
        | xinput::XIEventMask::RAW_KEY_RELEASE
        | xinput::XIEventMask::RAW_BUTTON_PRESS
        | xinput::XIEventMask::RAW_BUTTON_RELEASE
        | xinput::XIEventMask::RAW_MOTION;
    // Raw events are selected on the root for all master devices (id 1).
    x.conn
        .xinput_xi_select_events(
            x.root,
            &[xinput::EventMask {
                deviceid: 1,
                mask: vec![mask],
            }],
        )
        .map_err(e)?
        .check()
        .map_err(e)?;
    std::thread::Builder::new()
        .name("freefall-xi2-monitor".into())
        .spawn(move || {
            let start = Instant::now();
            loop {
                let Ok(event) = x.conn.wait_for_event() else { return };
                let t = start.elapsed().as_secs_f64();
                let raw = match event {
                    Event::XinputRawKeyPress(r) | Event::XinputRawKeyRelease(r) => {
                        Some((r.event_type, r.detail, r.sourceid))
                    }
                    Event::XinputRawButtonPress(r) | Event::XinputRawButtonRelease(r) | Event::XinputRawMotion(r) => {
                        Some((r.event_type, r.detail, r.sourceid))
                    }
                    _ => None,
                };
                if let Some((kind, detail, source)) = raw
                    && let Some(u) = monitor::from_raw(kind, detail, source, &escape, &xtest, t)
                    && tx.send(monitor::Signal::User(u)).is_err()
                {
                    return; // the session ended
                }
            }
        })
        .map_err(|err| format!("monitor thread: {err}"))?;
    Ok(())
}
