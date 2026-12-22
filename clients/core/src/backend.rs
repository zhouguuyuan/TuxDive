//! The OS seams. Each client implements these for its platform; `fakes`
//! implements them for tests on any OS.

use crate::plan::PlannedEvent;
use crate::privacy::{AxNode, CapturePlan, ProcessProbe, TargetBinding, WindowInfo};
use crate::protocol::{AxElement, DisplayInfo, Mode};

/// One encoded frame.
#[derive(Debug, Clone)]
pub struct Frame {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The process the pixels came from: Some(binding) for a Private-mode
    /// frame built only from that process's windows, None for full screen.
    pub owner: Option<TargetBinding>,
}

pub trait Capture {
    /// Re-read the display layout before bounds are used for a frame
    /// (#748). Default: no-op for backends that already read live
    /// coordinates (X11) or cannot change (portal snapshots). The session
    /// calls this at the top of every capture cycle.
    fn refresh(&mut self) {}
    /// 流式后端是否已经收到与上次采集不同的缓冲帧。不是像素变化判定。
    /// None 表示无法判断（包括按需抓取），不能等待它或用它代替归属检查。
    fn frame_advanced(&self) -> Option<bool> {
        None
    }
    fn displays(&self) -> Vec<DisplayInfo>;
    /// `[x, y, w, h]` of a display in global points.
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]>;
    /// Top-level windows with their owning process (for Private mode).
    fn windows(&self) -> Vec<WindowInfo>;
    /// Capture what `plan` allows: its region, masked to `plan.keep` when set.
    /// Windows: Windows.Graphics.Capture (per window in Private mode).
    /// Linux: X11 per-window capture, or the ScreenCast portal on Wayland.
    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String>;
    /// Optional [node, x, y, width, height] estimates for the just-grabbed JPEG only.
    fn take_canvas_boxes(&mut self) -> Vec<[u32; 5]> {
        Vec::new()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AxAction {
    Press,
    Focus,
    Insert(String),
}

pub trait Accessibility {
    /// The bound target's accessibility tree, rects in pixels of the frame
    /// that shows `region` at `frame` size. Reads only that process.
    /// Windows: UI Automation. Linux: AT-SPI.
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String>;
    /// 只窥视变化标记，不做 I/O，也不清除标记。None 表示没有可用的事件订阅。
    fn frame_pending(&self) -> Option<bool> {
        None
    }
    /// 仅用于打断等待，是否需要采集仍以 frame_pending 为准。
    fn frame_wake(&self) -> Option<&crate::transport::FrameWake> {
        None
    }
    /// 控制模式的帧必须实时读取；与单次查询分开，避免查询消耗帧通知。
    fn live_frame(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.tree(target, region, frame)
    }
    /// 仅供连续观察。None 表示上次观察的表仍有效；查询及动作必须调用 tree。
    fn observe(
        &mut self,
        target: TargetBinding,
        region: [f64; 4],
        frame: [u32; 2],
    ) -> Result<Option<std::borrow::Cow<'_, [AxNode]>>, String> {
        self.tree(target, region, frame).map(|tree| Some(tree.into()))
    }
    /// Act on an element without the pointer (invoke, focus, set value).
    /// Returns the `observed.via` value: ax-press, ax-focus, ax-insert, ax-value.
    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String>;
}

/// What `open "name"` resolved to: an app, folder, link or mail draft.
#[derive(Debug, Clone, PartialEq)]
pub struct Opened {
    pub via: &'static str,
    pub kind: &'static str,
    /// The app's display name when the session opened an app in drive mode.
    pub opened_app: Option<String>,
}

pub trait Input {
    /// `input_backend` in session.create.
    fn name(&self) -> &'static str;
    /// Post events. Background mode delivers to `target` only (no pointer
    /// takeover); drive mode posts system input. Returns `observed.via`.
    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String>;
    /// Keys and buttons the agent holds down now (`plan::Held::names`). A
    /// backend that posts system input tracks them, leaves them out of its
    /// "user holds a modifier" check, and lets go of them in `release_all`.
    fn held(&self) -> Vec<String> {
        Vec::new()
    }
    /// Let go of everything the agent holds; returns what was released. The
    /// session calls it on Esc twice, user takeover, a failed post, `release
    /// all` and exit. A backend whose post fails part way through also
    /// releases before returning the error.
    fn release_all(&mut self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    /// Let go as a stop does (Esc twice, takeover, a failed post, exit): a
    /// held mouse button first goes back to where it went down
    /// (`Held::let_go_events`), so the control it was dragged onto does not
    /// fire. Backends that hold a button override it.
    fn let_go(&mut self) -> Result<Vec<String>, String> {
        self.release_all()
    }
    /// `open "name"`: open an app or folder, or a validated http, https or
    /// mailto link. Dry-run resolves the target and reports its kind without
    /// launching anything. Clients without a launcher refuse.
    fn open(&mut self, _name: &str, _mode: Mode) -> Result<Opened, String> {
        Err("bad_command: this client cannot open apps or folders yet".into())
    }
}

/// Every OS seam a client needs, boxed so the session is OS-neutral.
pub struct Backends {
    pub capture: Box<dyn Capture>,
    pub ax: Box<dyn Accessibility>,
    pub input: Box<dyn Input>,
    pub probe: Box<dyn ProcessProbe>,
}
