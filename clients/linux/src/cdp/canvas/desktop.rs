//! Optional geometry hints for a single, already-authorized X11 Private window.
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};

use freefall_client_core::privacy::{ProcessProbe, TargetBinding};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Observer, map_canvas, verified, viewport};
use crate::atspi::{Changes, ObjRef, Source};
use crate::atspi_dbus::DbusSource;
use crate::pixels;
use crate::proc::ProcProbe;
use crate::windows::X11Window;

pub(crate) struct DesktopPage {
    observer: Observer,
    page: String,
    bus: DbusSource,
    app: ObjRef,
    discovery: Discovery,
}

// Only the discovery step can be reused. Never cache DOM text, pixels, a URL,
// the viewport, the box or an authorization decision.
struct Candidate {
    root: u64,
    node: u64,
    since: Instant,
}

struct Discovery {
    candidate: Option<Candidate>,
    subscribed: bool,
}

impl Discovery {
    fn start(obs: &mut Observer) -> Self {
        // Static pages need not emit an initial tree. Never wait for a paint.
        Self {
            subscribed: obs.call("LayerTree.enable", json!({})).is_ok(),
            candidate: None,
        }
    }

    fn events(&mut self, obs: &mut Observer) -> bool {
        // A repaint is not a tree replacement. Pixel work still uses the new JPEG.
        obs.paint_events.clear();
        let replaced = obs.layer_event.take().is_some();
        if replaced {
            self.candidate = None;
        }
        replaced
    }

    fn project(&mut self, obs: &mut Observer, page: &str, root: u64) -> Result<Option<Value>, String> {
        self.events(obs);
        if let Some(candidate) = self.candidate.take()
            && candidate.root == root
            && candidate.since.elapsed() < Duration::from_secs(2)
            && let Some(out) = reproject(obs, page, candidate.node)?
            && !self.events(obs)
        {
            self.candidate = Some(candidate);
            return Ok(Some(out));
        }

        let since = Instant::now();
        let dom = obs.call("DOMSnapshot.captureSnapshot", json!({"computedStyles":[]}))?;
        if dom["documents"][0]["nodes"]["backendNodeId"][0].as_u64() != Some(root) {
            return Ok(None);
        }
        let (mut out, _) = map_canvas(&dom, None, &[])?;
        if out["documents"][0]["frameId"] != page {
            return Ok(None);
        }
        viewport::project(obs, &mut out)?;
        // An iframe needs its whole owner chain; a single hit cannot verify it.
        if !self.events(obs)
            && self.subscribed
            && out["documents"].as_array().is_some_and(|docs| docs.len() == 1)
            && let Some([canvas]) = out["canvases"].as_array().map(Vec::as_slice)
            && canvas["viewportXYWH"].is_array()
            && let Some(node) = canvas["backendNodeId"].as_u64()
        {
            self.candidate = Some(Candidate { root, node, since });
        }
        Ok(Some(out))
    }
}

fn reproject(obs: &mut Observer, page: &str, node: u64) -> Result<Option<Value>, String> {
    let mut out = json!({"documents":[{}],"canvases":[{"backendNodeId":node,"documentIndex":0}]});
    viewport::project(obs, &mut out)?;
    let Ok([x, y, w, h]) = <[f64; 4]>::deserialize(&out["canvases"][0]["viewportXYWH"]) else {
        return Ok(None);
    };
    // A node can move, be replaced, become covered or move to another frame.
    // The hit only validates membership. Never substitute the hit node as a new canvas.
    let point = json!({"x":(x + w / 2.) as i32, "y":(y + h / 2.) as i32});
    let Ok(hit) = obs.call("DOM.getNodeForLocation", point) else {
        return Ok(None);
    };
    if hit["frameId"] != page || hit["backendNodeId"].as_u64() != Some(node) {
        return Ok(None);
    }
    Ok(Some(out))
}

#[derive(PartialEq)]
pub(crate) struct PageSample {
    document: ObjRef,
    root: u64,
    window: i64,
    content: [i32; 4],
    viewport: Value,
    pub(crate) boxes: Vec<[u32; 5]>,
}

impl DesktopPage {
    pub(crate) fn configured(target: TargetBinding) -> Option<Self> {
        let path = std::env::var_os("TUXDIVE_CANVAS_ENDPOINT_FILE")?;
        let open = || -> Option<Self> {
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if !meta.is_file()
                || meta.mode() & 0o077 != 0
                || meta.len() > 512
                || meta.uid() != std::fs::metadata("/proc/self").ok()?.uid()
            {
                return None;
            }
            let file = std::fs::File::open(path).ok()?;
            let actual = file.metadata().ok()?;
            if actual.dev() != meta.dev() || actual.ino() != meta.ino() {
                return None;
            }
            let mut url = String::new();
            file.take(513).read_to_string(&mut url).ok()?;
            if url.len() > 512 || ProcProbe.start_time(target.pid) != Some(target.start_time) {
                return None;
            }
            let mut bus = DbusSource::connect().ok()?;
            let mut apps = bus.app_pids().ok()?.into_iter().filter(|(_, pid)| *pid == target.pid);
            let (app, _) = apps.next()?;
            if apps.next().is_some() || !app.bus.starts_with(':') {
                return None;
            }
            let url = url.trim_end_matches(['\r', '\n']);
            let mut observer = verified(target.pid, url, Duration::from_millis(150)).ok()?;
            observer.call("Accessibility.enable", json!({})).ok()?;
            Some(Self {
                discovery: Discovery::start(&mut observer),
                observer,
                page: url.rsplit('/').next()?.to_owned(),
                bus,
                app,
            })
        };
        let session = open();
        if session.is_none() {
            eprintln!(
                "Canvas hints unavailable: check the private endpoint file, browser PID and accessibility bus. Continuing with normal observation."
            );
        }
        session
    }

    pub(crate) fn invalidate(&mut self) {
        self.discovery.candidate = None;
    }

    pub(crate) fn sample(&mut self, win: &X11Window, region: [f64; 4]) -> Result<Option<PageSample>, String> {
        let Some((document, content, url)) = self.bus.web_document(&self.app, win.rect) else {
            return Ok(None);
        };
        let ax = self.observer.call("Accessibility.getRootAXNode", json!({}))?;
        let Some(root) = focused_root(&ax["node"], &self.page, &url) else {
            return Ok(None);
        };
        let browser = self.observer.call("Browser.getWindowForTarget", json!({}))?;
        let Some(window) = same_window(&browser, win.rect, content) else {
            return Ok(None);
        };
        // Clear pending signals before reading. Events during the read belong to
        // the next sample. A missing or disconnected watch always reports Full.
        if self.bus.changes(&self.app.bus) != Changes::Clean {
            self.invalidate();
        }
        let Some(mut out) = self.discovery.project(&mut self.observer, &self.page, root)? else {
            return Ok(None);
        };
        let Some(boxes) = jpeg_boxes(&out, content, region, pixels::frame_width()) else {
            return Ok(None);
        };
        Ok(Some(PageSample {
            document,
            root,
            window,
            content,
            viewport: out["viewportCSS"].take(),
            boxes,
        }))
    }
}

fn focused_root(node: &Value, page: &str, url: &str) -> Option<u64> {
    if node["frameId"] != page || node["role"]["value"] != "RootWebArea" || node["ignored"] != false {
        return None;
    }
    let props = node["properties"].as_array()?;
    let prop = |key: &str| props.iter().find(|p| p["name"] == key).map(|p| &p["value"]["value"]);
    if prop("focused")?.as_bool()? && prop("url")?.as_str()? == url && !url.is_empty() {
        node["backendDOMNodeId"].as_u64()
    } else {
        None
    }
}

fn same_window(browser: &Value, rect: [i32; 4], content: [i32; 4]) -> Option<i64> {
    let b = &browser["bounds"];
    if !matches!(b["windowState"].as_str()?, "normal" | "maximized" | "fullscreen") {
        return None;
    }
    for (key, n) in ["left", "top", "width", "height"].into_iter().zip(rect) {
        if b[key].as_i64()? != i64::from(n) {
            return None;
        }
    }
    let [x, y, w, h] = rect.map(i64::from);
    let [l, t, cw, ch] = content.map(i64::from);
    if cw <= 0 || ch <= 0 || l < x || t < y || l + cw > x + w || t + ch > y + h {
        return None;
    }
    browser["windowId"].as_i64()
}

fn jpeg_boxes(out: &Value, content: [i32; 4], region: [f64; 4], max_w: u32) -> Option<Vec<[u32; 5]>> {
    let [x, y, w, h] = content.map(f64::from);
    let view = &out["viewportCSS"];
    let width = view["width"].as_f64()?;
    let height = view["height"].as_f64()?;
    let zoom = view["zoom"].as_f64()?;
    if width <= 0. || height <= 0. || zoom <= 0. || (width * zoom - w).abs() > 1. || (height * zoom - h).abs() > 1. {
        return None;
    }
    let [ox, oy, rw, rh] = region;
    let k = pixels::scale_factor(rw.round() as u32, max_w) as f64;
    let (dx, dy) = ((x - ox).round(), (y - oy).round());
    if dx < 0. || dy < 0. || dx + w > rw.round() || dy + h > rh.round() {
        return None;
    }
    let mut boxes = Vec::new();
    for c in out["canvases"].as_array()?.iter().take(16) {
        let Ok([a, b, cw, ch]) = <[f64; 4]>::deserialize(&c["viewportXYWH"]) else {
            continue;
        };
        let l = ((dx + a * w / width) / k).ceil();
        let t = ((dy + b * h / height) / k).ceil();
        let r = ((dx + (a + cw) * w / width) / k).floor();
        let bottom = ((dy + (b + ch) * h / height) / k).floor();
        if r - l >= 8.
            && bottom - t >= 8.
            && l >= 0.
            && t >= 0.
            && r <= (rw.round() / k).floor()
            && bottom <= (rh.round() / k).floor()
        {
            boxes.push([
                u32::try_from(c["backendNodeId"].as_u64()?).ok()?,
                l as u32,
                t as u32,
                (r - l) as u32,
                (bottom - t) as u32,
            ]);
        }
    }
    (!boxes.is_empty()).then_some(boxes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "run via scripts/check_linux_canvas.py --discovery 1000"]
    fn chromium_discovery() {
        let pid = std::env::var("CANVAS_FIXTURE_PID").unwrap().parse().unwrap();
        let mut url = String::new();
        std::io::stdin().take(513).read_to_string(&mut url).unwrap();
        let mut obs = verified(pid, url.trim_end(), Duration::from_millis(150)).unwrap();
        let page = url.trim_end().rsplit('/').next().unwrap();
        obs.call("Accessibility.enable", json!({})).unwrap();
        let mut discovery = Discovery::start(&mut obs);
        assert!(discovery.subscribed);
        let ax = obs.call("Accessibility.getRootAXNode", json!({})).unwrap();
        let root = ax["node"]["backendDOMNodeId"].as_u64().unwrap();
        assert!(ax["node"]["frameId"] == page);
        let initial = discovery.project(&mut obs, page, root).unwrap().unwrap();
        let id = initial["canvases"][0]["backendNodeId"].as_u64().unwrap();
        let mut times = [vec![], vec![]];
        let mut hits = 0;
        // Chromium can replace layers even on a static page. Include every
        // rediscovery in the event-driven timings; count actual hits separately.
        for pair in 0..11 {
            for mode in [pair % 2, 1 - pair % 2] {
                if mode == 0 {
                    discovery.candidate = None;
                }
                let start = Instant::now();
                let projected = discovery.project(&mut obs, page, root).unwrap().unwrap();
                times[mode].push(start.elapsed());
                let canvas = &projected["canvases"][0];
                assert_eq!(canvas["backendNodeId"], id);
                assert_eq!(canvas["viewportXYWH"], json!([0., 0., 300., 150.]));
                if canvas.get("documentXYWH").is_none() {
                    assert_eq!(mode, 1);
                    hits += 1;
                }
            }
        }
        assert!(hits >= 7, "only {hits} verified hits in 11 pairs");
        // Check the age and root gates outside the timed pairs, with a real socket.
        discovery.candidate.as_mut().unwrap().since -= Duration::from_secs(2);
        let expired = discovery.project(&mut obs, page, root).unwrap().unwrap();
        assert!(expired["canvases"][0]["documentXYWH"].is_array());
        assert!(discovery.project(&mut obs, page, root + 1).unwrap().is_none());
        assert!(discovery.candidate.is_none());
        let [full, event] = times.map(|mut samples| {
            samples.sort_unstable();
            samples[samples.len() / 2].as_secs_f64() * 1000.
        });
        println!("11 paired projections, median ms: full {full:.3}, event-driven {event:.3}, verified hits {hits}/11");
    }

    #[test]
    fn requires_selected_focused_root_and_same_native_window() {
        let mut node = json!({"frameId":"A","backendDOMNodeId":5,"role":{"value":"RootWebArea"},"ignored":false,
            "properties":[{"name":"focused","value":{"value":true}},{"name":"url","value":{"value":"file:///same"}}]});
        assert_eq!(focused_root(&node, "A", "file:///same"), Some(5));
        assert_eq!(focused_root(&node, "B", "file:///same"), None);
        assert_eq!(focused_root(&node, "A", "file:///other"), None);
        node["properties"][0]["value"]["value"] = json!(false);
        assert_eq!(focused_root(&node, "A", "file:///same"), None);
        let browser =
            json!({"windowId":18,"bounds":{"windowState":"normal","left":-80,"top":10,"width":800,"height":600}});
        assert_eq!(
            same_window(&browser, [-80, 10, 800, 600], [-80, 90, 800, 520]),
            Some(18)
        );
        assert_eq!(same_window(&browser, [-79, 10, 800, 600], [-79, 90, 800, 520]), None);
        assert_eq!(same_window(&browser, [-80, 10, 800, 600], [-80, 90, 800, 521]), None);
    }

    #[test]
    fn maps_page_zoom_private_padding_and_integer_downscale_without_toolbar() {
        let tree = json!({"viewportCSS":{"width":640,"height":400,"zoom":1.25},"canvases":[
            {"backendNodeId":5,"viewportXYWH":[16,32,160,80]}, {"backendNodeId":6,"documentXYWH":[0,0,64,64]}]});
        let region = [92., 42., 816., 616.];
        let content = [100, 150, 800, 500];
        assert_eq!(
            jpeg_boxes(&tree, content, region, 640),
            Some(vec![[5, 14, 74, 100, 50]])
        );
        assert_eq!(
            jpeg_boxes(&tree, content, region, 1280),
            Some(vec![[5, 28, 148, 200, 100]])
        );
        assert_eq!(jpeg_boxes(&tree, [100, 150, 790, 500], region, 1280), None);
        assert_eq!(jpeg_boxes(&tree, content, [101., 42., 816., 616.], 1280), None);
    }
}
