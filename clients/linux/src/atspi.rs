//! AT-SPI accessibles to the core's normalized nodes, and the walk over one
//! application's tree.
//!
//! The walk is pure over [`Source`]: the real source talks D-Bus
//! (`atspi_dbus`, Linux only), tests use a scripted one. Rules it keeps:
//!
//! - Only the application whose D-Bus connection pid is the bound target
//!   (and whose /proc start time matches) is walked. Other applications'
//!   trees are never read: for them only the pid of the connection is asked.
//! - Password text is never read: no Text call is made on it, and nothing
//!   under it is walked or listed.
//! - Hidden subtrees (no SHOWING state) are skipped, and the walk is capped.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use freefall_client_core::plan::Mapping;
use freefall_client_core::privacy::{AxNode, ProcessProbe, TargetBinding};

/// AT-SPI role name (Accessible.GetRoleName) to a normalized role. The second
/// value is true for protected text, which is never listed.
pub fn role(name: &str) -> (&'static str, bool) {
    match name {
        "password text" => ("field", true),
        "push button" | "toggle button" | "button" => ("button", false),
        "text" | "entry" | "editbar" => ("field", false),
        "terminal" => ("terminal", false), // not a text field for the focus floor: Return runs a command
        "link" => ("link", false),
        "page tab" => ("tab", false),
        "menu item" | "check menu item" | "radio menu item" => ("menuitem", false),
        "table cell" => ("cell", false),
        "list item" | "table row" | "tree item" => ("row", false),
        "check box" => ("checkbox", false),
        "radio button" => ("radio", false),
        "combo box" => ("combobox", false),
        "slider" | "spin button" => ("slider", false),
        "label" | "static" | "paragraph" | "heading" | "caption" => ("text", false),
        "image" | "icon" => ("image", false),
        "frame" | "window" | "dialog" => ("window", false),
        _ => ("group", false),
    }
}

/// ATSPI_ROLE_PASSWORD_TEXT in AtspiRole (the numeric role, checked as well
/// as the name so a translated role name can not hide a password field).
pub const ROLE_PASSWORD_TEXT: u32 = 40;

/// AtspiRole values of a dialog, an alert and a file chooser: containers
/// whose title and text are the context of the buttons in them (checked as
/// well as the role names, which can be translated).
pub const ROLE_ALERT: u32 = 2;
pub const ROLE_DIALOG: u32 = 16;
pub const ROLE_FILE_CHOOSER: u32 = 19;

/// A dialog, alert or file chooser, by numeric role or role name. Web
/// dialogs (role="dialog", role="alertdialog") map to these in browsers.
pub fn is_dialog(role: u32, role_name: &str) -> bool {
    matches!(role, ROLE_ALERT | ROLE_DIALOG | ROLE_FILE_CHOOSER) || is_dialog_name(role_name)
}

fn is_dialog_name(role_name: &str) -> bool {
    matches!(role_name, "dialog" | "alert" | "file chooser")
}

/// AtspiStateType bits used here.
pub mod state {
    pub const ENABLED: u32 = 8;
    pub const SENSITIVE: u32 = 24;
    pub const SHOWING: u32 = 25;
    pub const VISIBLE: u32 = 30;
}

/// Whether `bit` is set in an AT-SPI state set (`au`, 32 states per word).
pub fn has_state(states: &[u32], bit: u32) -> bool {
    states
        .get((bit / 32) as usize)
        .is_some_and(|w| w & (1 << (bit % 32)) != 0)
}

#[derive(Debug, Clone, Default)]
pub struct Accessible {
    pub role_name: String,
    pub name: String,
    pub description: String,
    /// Text interface contents; never read for protected text.
    pub text: Option<String>,
    /// STATE_ENABLED / STATE_SENSITIVE.
    pub enabled: bool,
    /// Component.GetExtents mapped to frame pixels by the backend.
    pub rect: [i64; 4],
    /// A dialog, alert or file chooser by its numeric role (`is_dialog`);
    /// the role name is checked in `to_ax` too.
    pub dialog: bool,
    pub children: Vec<Accessible>,
}

/// Every accessible of one application shares its process, so the backend
/// passes the application's binding (D-Bus connection pid plus /proc start
/// time); the tree of any other application is never walked.
pub fn to_ax(a: &Accessible, app: TargetBinding) -> AxNode {
    let (role, secure) = role(&a.role_name);
    AxNode {
        role: role.to_string(),
        title: some(&a.name),
        label: some(&a.description),
        placeholder: None,
        id: None,
        value: if secure { None } else { a.text.clone() },
        enabled: a.enabled,
        secure,
        owner: Some(app),
        rect: a.rect,
        dialog: !secure && (a.dialog || is_dialog_name(&a.role_name)),
        children: if secure {
            Vec::new()
        } else {
            a.children.iter().map(|c| to_ax(c, app)).collect()
        },
    }
}

fn some(s: &str) -> Option<String> {
    (!s.trim().is_empty()).then(|| s.to_string())
}

// ------------------------------------------------------------------ the walk

/// An accessible object: D-Bus unique name of its application plus object path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ObjRef {
    pub bus: String,
    pub path: String,
}

/// What one Accessible call batch returns for a node.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NodeInfo {
    pub role: u32,
    pub role_name: String,
    pub name: String,
    pub description: String,
    pub states: Vec<u32>,
    pub interfaces: Vec<String>,
    pub child_count: Option<i32>,
    /// Component.GetExtents in screen coordinates, when it has Component.
    pub extents: Option<[i32; 4]>,
    /// 本次遍历与坐标一起读取的子列表。失败不重试，由遍历决定截断或回退。
    pub children: Option<Result<Vec<ObjRef>, String>>,
}

impl NodeInfo {
    pub fn secure(&self) -> bool {
        self.role == ROLE_PASSWORD_TEXT || role(&self.role_name).1
    }
    pub(crate) fn readable(&self, root: bool) -> bool {
        !self.secure() && (root || has_state(&self.states, state::SHOWING))
    }
    pub(crate) fn needs_text(&self, root: bool) -> bool {
        self.readable(root) && matches!(role(&self.role_name).0, "field" | "terminal") && self.has("Text")
    }
    pub(crate) fn into_node(
        self,
        value: Option<String>,
        root: bool,
        target: TargetBinding,
        region: [f64; 4],
        frame: [u32; 2],
    ) -> Option<AxNode> {
        if !self.readable(root) {
            return None;
        }
        Some(AxNode {
            role: role(&self.role_name).0.into(),
            value,
            title: (!self.name.trim().is_empty()).then_some(self.name),
            label: (!self.description.trim().is_empty()).then_some(self.description),
            enabled: has_state(&self.states, state::ENABLED) || has_state(&self.states, state::SENSITIVE),
            owner: Some(target),
            rect: self.extents.map(|e| to_frame(e, region, frame)).unwrap_or_default(),
            dialog: is_dialog(self.role, &self.role_name),
            ..Default::default()
        })
    }
    pub fn has(&self, iface: &str) -> bool {
        self.interfaces
            .iter()
            .any(|i| i == iface || i.rsplit('.').next() == Some(iface))
    }
}

/// 只定位脏路径；同一路径收到多种通知时保留约束更强的范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    /// 仅收到坐标变化。与其他通知合并时，必须保留更强的约束。
    Bounds,
    Object,
    Leaf,
    /// 仅当该对象确实在本次替换的旧或新子树内时才能局部处理。
    Member,
    Branch,
}

#[derive(Debug, Default, PartialEq)]
pub enum Changes {
    Clean,
    Local {
        paths: Vec<(String, Change)>,
        // GTK 会伴随 ChildrenChanged 广播 Cache 信号。只有结构刷新才能覆盖它。
        cache_changed: bool,
    },
    #[default]
    Full,
}

/// 经过读取规则过滤的节点及其可选正文。
pub type NodeRead = (NodeInfo, Option<String>);

/// 每批只允许为一个确定会展开的节点取子列表。
#[derive(Clone, Copy)]
pub enum Expansion {
    None,
    /// 深度优先遍历下一个节点，已知叶子无需展开。
    First,
    /// 结构更新批次的最后一个节点。即使报告零个子节点也要核实删除。
    Branch,
}

impl Expansion {
    pub(crate) fn for_index(self, index: usize, len: usize) -> Self {
        match self {
            Self::First if index == 0 => self,
            Self::Branch if index + 1 == len => self,
            _ => Self::None,
        }
    }

    pub(crate) fn needs_list(self, count: Option<i32>) -> bool {
        match self {
            Self::None => false,
            Self::First => count != Some(0),
            Self::Branch => true,
        }
    }
}

/// The D-Bus side of AT-SPI. The walk calls `text` only for nodes that are
/// not password text.
pub trait Source {
    /// Applications registered with the AT-SPI registry (their root objects).
    fn apps(&mut self) -> Result<Vec<ObjRef>, String>;
    /// Unix pid of the D-Bus connection that owns `bus`.
    fn pid(&mut self, bus: &str) -> Option<u32>;
    /// 每次重新核对注册表中的连接归属，无法核实的连接不参与匹配。
    fn app_pids(&mut self) -> Result<Vec<(ObjRef, u32)>, String> {
        Ok(self
            .apps()?
            .into_iter()
            .filter_map(|app| self.pid(&app.bus).map(|pid| (app, pid)))
            .collect())
    }
    fn change_pending(&self) -> Option<bool> {
        None
    }
    fn change_wake(&self) -> Option<&freefall_client_core::transport::FrameWake> {
        None
    }
    fn stop_watching(&mut self) {}
    /// 首次订阅、无法订阅或事件流中断时不得复用旧表。
    fn changes(&mut self, _bus: &str) -> Changes {
        Changes::Full
    }
    fn info(&mut self, obj: &ObjRef) -> Result<NodeInfo, String>;
    /// 仅核对祖先的状态与角色。无法单独核对时，退回完整遍历。
    fn ancestors_readable(&mut self, _objects: &[ObjRef]) -> bool {
        false
    }
    /// 同一轮刷新中先核验全部祖先，再请求脏对象的属性和正文。
    fn read_changes(&mut self, ancestors: &[ObjRef], dirty: &[ObjRef]) -> Option<Vec<Option<NodeRead>>> {
        if !ancestors.chunks(BATCH).all(|chunk| self.ancestors_readable(chunk)) {
            return None;
        }
        Some(self.read_children(dirty))
    }
    /// 仅接收已验证归属和祖先的非根节点，按原顺序保留失败项的位置。
    fn read_children(&mut self, objects: &[ObjRef]) -> Vec<Option<NodeRead>> {
        objects
            .iter()
            .map(|obj| {
                let info = self.info(obj).ok()?;
                let value = if info.needs_text(false) {
                    self.text(obj, MAX_TEXT)
                } else {
                    None
                };
                Some((info, value))
            })
            .collect()
    }
    /// 允许为本批下一个确定要展开的节点同步取子列表，不提前读取子节点内容。
    fn read_for_walk(&mut self, objects: &[ObjRef], _expand: Expansion) -> Vec<Option<NodeRead>> {
        self.read_children(objects)
    }
    fn children(&mut self, obj: &ObjRef) -> Result<Vec<ObjRef>, String>;
    /// Text interface contents, at most `max` characters.
    fn text(&mut self, obj: &ObjRef, max: i32) -> Option<String>;
    /// Application name (the root accessible's Name), for `--private`.
    fn app_name(&mut self, app: &ObjRef) -> Option<String> {
        self.info(app).ok().map(|i| i.name)
    }
    /// Action.DoAction on the first action named in `preferred`. An element
    /// with none of them is refused: action 0 could be anything.
    fn do_action(&mut self, obj: &ObjRef, preferred: &[&str]) -> Result<(), String>;
    fn grab_focus(&mut self, obj: &ObjRef) -> Result<(), String>;
    /// EditableText.InsertText at the caret (the end when there is none).
    fn insert_text(&mut self, obj: &ObjRef, text: &str) -> Result<(), String>;
}

pub(crate) const BATCH: usize = 8;
pub const MAX_NODES: usize = 3000;
pub const MAX_DEPTH: usize = 48;
pub const MAX_TEXT: i32 = 500;
/// Actions tried in order for `press #N`.
pub const PRESS_ACTIONS: [&str; 6] = ["click", "press", "activate", "toggle", "jump", "open"];

/// Index of the first `preferred` action of an element with `count`
/// actions, matched on each action's untranslated name (Action.GetName).
/// GetActions and GetLocalizedName give the desktop language's name
/// ("Klicken" in German, "clicar" in Portuguese), which never matches the
/// English list. `untranslated(i)` is None when GetName fails; that index
/// then falls back to its name from GetActions, `localized[i]`.
pub fn press_action_index(
    count: usize,
    localized: &[String],
    mut untranslated: impl FnMut(i32) -> Option<String>,
    preferred: &[&str],
) -> Option<i32> {
    let names: Vec<String> = (0..count)
        .map(|i| {
            untranslated(i as i32)
                .or_else(|| localized.get(i).cloned())
                .unwrap_or_default()
                .to_lowercase()
        })
        .collect();
    preferred
        .iter()
        .find_map(|p| names.iter().position(|n| n == p))
        .map(|i| i as i32)
}

/// One listed element and the object it came from (for acting on it).
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub role: String,
    pub title: Option<String>,
    pub label: Option<String>,
    pub rect: [i64; 4],
    pub obj: ObjRef,
    pub child_count: Option<i32>,
    pub parent: Option<usize>,
}

/// Screen extents to pixels of a frame that shows `region` at `frame` size.
pub fn to_frame(e: [i32; 4], region: [f64; 4], frame: [u32; 2]) -> [i64; 4] {
    let sx = frame[0] as f64 / region[2];
    let sy = frame[1] as f64 / region[3];
    [
        ((e[0] as f64 - region[0]) * sx).round() as i64,
        ((e[1] as f64 - region[1]) * sy).round() as i64,
        (e[2] as f64 * sx).round() as i64,
        (e[3] as f64 * sy).round() as i64,
    ]
}

/// The bound target's application roots: only connections whose pid is the
/// target and whose process start time still matches.
pub fn target_apps(
    src: &mut dyn Source,
    target: TargetBinding,
    probe: &dyn ProcessProbe,
) -> Result<Vec<ObjRef>, String> {
    let mut out = Vec::new();
    for (app, pid) in src.app_pids()? {
        if pid == target.pid && probe.start_time(target.pid) == Some(target.start_time) {
            out.push(app);
        }
    }
    Ok(out)
}

enum Scope<'a> {
    Full {
        probe: &'a dyn ProcessProbe,
        buses: HashMap<String, bool>,
    },
    // 局部遍历只接受原连接，且路径不能重复或与保留的树重叠。
    Branch(HashSet<Cow<'a, str>>),
}

struct Walk<'a> {
    src: &'a mut dyn Source,
    target: TargetBinding,
    scope: Scope<'a>,
    region: [f64; 4],
    frame: [u32; 2],
    nodes: usize,
    listed: Vec<Listed>,
}

impl Walk<'_> {
    /// A child can live on another connection (an embedded plug, a
    /// misbehaving toolkit): it is walked only when that connection's pid
    /// is the target too.
    fn owned_by_target(&mut self, bus: &str) -> bool {
        let Scope::Full { probe, buses } = &mut self.scope else {
            return false;
        };
        if let Some(ok) = buses.get(bus) {
            return *ok;
        }
        let ok = self.src.pid(bus) == Some(self.target.pid)
            && probe.start_time(self.target.pid) == Some(self.target.start_time);
        buses.insert(bus.to_string(), ok);
        ok
    }

    fn node(
        &mut self,
        obj: &ObjRef,
        depth: usize,
        parent: Option<usize>,
        mut info: NodeInfo,
        value: Option<String>,
    ) -> Option<AxNode> {
        let child_count = info.child_count;
        let children = info.children.take();
        let local = matches!(self.scope, Scope::Branch(_));
        if local && (self.nodes >= MAX_NODES || (info.needs_text(false) && value.is_none())) {
            return None;
        }
        let mut a = info.into_node(value, depth == 0, self.target, self.region, self.frame)?;
        let index = self.listed.len();
        self.listed.push(Listed {
            parent,
            role: a.role.clone(),
            title: a.title.clone(),
            label: a.label.clone(),
            rect: a.rect,
            obj: obj.clone(),
            child_count,
        });
        // 即使新计数为零，也核对发出结构事件的容器的实际子列表。
        let expansion = if local && parent.is_none() {
            Expansion::Branch
        } else {
            Expansion::First
        };
        if !expansion.needs_list(child_count) || depth == MAX_DEPTH || self.nodes == MAX_NODES {
            return Some(a);
        }
        // 每个对象最多同时发送三个请求。先核对归属并扣除本批预算，
        // 再按原顺序递归；嵌套遍历不能透支已在途的节点。
        let children = match children.unwrap_or_else(|| self.src.children(obj)) {
            Ok(children) => children,
            Err(_) if local => return None,
            Err(_) => return Some(a),
        };
        if let Scope::Branch(seen) = &mut self.scope
            && (usize::try_from(child_count?).ok()? != children.len()
                || self.nodes + children.len() >= MAX_NODES
                || children
                    .iter()
                    .any(|c| c.bus != obj.bus || !seen.insert(Cow::Owned(c.path.clone()))))
        {
            return None;
        }
        let mut children = children.into_iter();
        while self.nodes < MAX_NODES {
            let limit = BATCH.min(MAX_NODES - self.nodes);
            let batch: Vec<_> = children
                .by_ref()
                .filter(|child| child.bus == obj.bus || self.owned_by_target(&child.bus))
                .take(limit)
                .collect();
            if batch.is_empty() {
                break;
            }
            self.nodes += batch.len();
            // 深度优先：首个子树可能耗尽余量，其余兄弟尚不能提前展开。
            let expand = if depth + 1 < MAX_DEPTH && self.nodes < MAX_NODES {
                Expansion::First
            } else {
                Expansion::None
            };
            let results = self.src.read_for_walk(&batch, expand);
            if local && batch.len() != results.len() {
                return None;
            }
            for (child, result) in batch.iter().zip(results) {
                if let Some((info, value)) = result
                    && let Some(c) = self.node(child, depth + 1, Some(index), info, value)
                {
                    a.children.push(c);
                } else if local {
                    return None;
                }
            }
        }
        Some(a)
    }
}

/// 与全量读取共用深度、先序遍历和权限检查。只有完整、无歧义的子树才能拼回快照。
pub(crate) fn walk_branch(
    src: &mut dyn Source,
    target: TargetBinding,
    mapping: Mapping,
    (obj, info, value): (&ObjRef, NodeInfo, Option<String>),
    depth: usize,
    retained: usize,
    seen: HashSet<Cow<'_, str>>,
) -> Option<(AxNode, Vec<Listed>)> {
    let mut walk = Walk {
        src,
        target,
        scope: Scope::Branch(seen),
        region: mapping.region,
        frame: mapping.frame,
        nodes: retained + 1,
        listed: Vec::new(),
    };
    let node = walk.node(obj, depth, None, info, value)?;
    Some((node, walk.listed))
}

/// Walk the target's applications into nodes (rects in frame pixels), and
/// the objects behind every listable node.
pub fn read_tree(
    src: &mut dyn Source,
    target: TargetBinding,
    probe: &dyn ProcessProbe,
    region: [f64; 4],
    frame: [u32; 2],
) -> Result<(Vec<AxNode>, Vec<Listed>), String> {
    let apps = target_apps(src, target, probe)?;
    let (roots, listed, _) = walk_apps(src, target, probe, region, frame, &apps);
    Ok((roots, listed))
}

pub(crate) fn walk_apps(
    src: &mut dyn Source,
    target: TargetBinding,
    probe: &dyn ProcessProbe,
    region: [f64; 4],
    frame: [u32; 2],
    apps: &[ObjRef],
) -> (Vec<AxNode>, Vec<Listed>, usize) {
    let buses = apps.iter().map(|a| (a.bus.clone(), true)).collect();
    let mut w = Walk {
        src,
        target,
        scope: Scope::Full { probe, buses },
        region,
        frame,
        nodes: 0,
        listed: Vec::new(),
    };
    let mut roots = Vec::new();
    for app in apps {
        if w.nodes == MAX_NODES {
            break;
        }
        w.nodes += 1;
        if let Ok(info) = w.src.info(app) {
            let value = info.needs_text(true).then(|| w.src.text(app, MAX_TEXT)).flatten();
            if let Some(a) = w.node(app, 0, None, info, value) {
                roots.push(a);
            }
        }
    }
    (roots, w.listed, w.nodes)
}

/// The listed object an element of the table refers to (same role, title,
/// label and rect as the last walk saw).
pub fn find<'a>(
    listed: &'a [Listed],
    role: &str,
    title: Option<&String>,
    label: Option<&String>,
    rect: [i64; 4],
) -> Option<&'a Listed> {
    listed
        .iter()
        .find(|l| l.role == role && l.title.as_ref() == title && l.label.as_ref() == label && l.rect == rect)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use freefall_client_core::privacy::element_table;
    use std::collections::HashMap;

    #[test]
    fn a_press_is_found_whatever_the_desktop_language() {
        // #1142: GTK under LANG=de_DE names a button's action "Klicken" in
        // GetActions; GetName(0) still says "click".
        let localized = vec!["Klicken".to_string()];
        let untranslated = |i: i32| (i == 0).then(|| "click".to_string());
        assert_eq!(press_action_index(1, &localized, untranslated, &PRESS_ACTIONS), Some(0));

        // A check box under pt_BR: "alternar" is "toggle", and the
        // preferred order still holds across indexes.
        let localized = vec!["alternar".to_string(), "clicar".to_string()];
        let names = ["toggle", "click"];
        let untranslated = |i: i32| names.get(i as usize).map(|n| n.to_string());
        assert_eq!(press_action_index(2, &localized, untranslated, &PRESS_ACTIONS), Some(1));
    }

    #[test]
    fn an_unknown_action_is_never_pressed_in_any_language() {
        // "Löschen" is "delete": no press-like name, so nothing is chosen,
        // even though it is action 0.
        let localized = vec!["Löschen".to_string()];
        let untranslated = |_: i32| Some("delete".to_string());
        assert_eq!(press_action_index(1, &localized, untranslated, &PRESS_ACTIONS), None);
        assert_eq!(press_action_index(0, &[], |_: i32| None, &PRESS_ACTIONS), None);
    }

    #[test]
    fn a_failed_get_name_falls_back_to_the_listed_name() {
        // An English desktop's listed names are the untranslated ones.
        let localized = vec!["expand".to_string(), "Press".to_string()];
        assert_eq!(
            press_action_index(2, &localized, |_: i32| None, &PRESS_ACTIONS),
            Some(1)
        );
    }

    #[test]
    fn a_terminal_is_not_a_text_field() {
        // The brain treats "field" as a text field that keeps focus; Return
        // in a terminal runs a command, so it gets its own role.
        assert_eq!(role("terminal"), ("terminal", false));
        assert_eq!(role("entry"), ("field", false));
    }

    #[test]
    fn protected_text_is_never_listed() {
        let app = TargetBinding { pid: 3, start_time: 4 };
        let acc = |role: &str, name: &str, rect| Accessible {
            role_name: role.into(),
            name: name.into(),
            enabled: true,
            rect,
            ..Default::default()
        };
        let mut pw = acc("password text", "Password", [0, 30, 100, 20]);
        pw.text = Some("secret".into());
        let mut win = acc("frame", "Login", [0, 0, 300, 200]);
        win.children = vec![
            acc("entry", "User", [0, 0, 100, 20]),
            pw,
            acc("push button", "Log in", [0, 60, 80, 20]),
        ];
        let node = to_ax(&win, app);
        assert!(node.children[1].secure && node.children[1].value.is_none());
        let (table, _) = element_table(&[node], app, [300, 200]);
        let names: Vec<_> = table.iter().map(|e| e.title.clone().unwrap()).collect();
        assert_eq!(names, ["User", "Log in"]);
        assert_eq!(role("spin button"), ("slider", false));
        assert_eq!(role("unknown thing"), ("group", false));
    }

    #[test]
    fn a_button_in_a_dialog_or_alert_carries_its_text() {
        let app = TargetBinding { pid: 3, start_time: 4 };
        let acc = |role: &str, name: &str, rect| Accessible {
            role_name: role.into(),
            name: name.into(),
            enabled: true,
            rect,
            ..Default::default()
        };
        for (role_name, numeric) in [
            ("dialog", false),
            ("alert", false),
            ("file chooser", false),
            ("Dialogfenster", true),
        ] {
            let mut d = acc(role_name, "Delete report?", [0, 0, 300, 200]);
            d.dialog = numeric; // a translated role name: the walk sets it from the numeric role
            d.children = vec![
                acc("label", "This cannot be undone.", [10, 10, 200, 20]),
                acc("push button", "OK", [10, 100, 80, 20]),
            ];
            let mut win = acc("frame", "Reports", [0, 0, 300, 200]);
            win.children = vec![acc("push button", "New", [200, 150, 80, 20]), d];
            let (table, _) = element_table(&[to_ax(&win, app)], app, [300, 200]);
            let by = |t: &str| {
                table
                    .iter()
                    .find(|e| e.title.as_deref() == Some(t))
                    .unwrap()
                    .dialog
                    .clone()
            };
            assert_eq!(
                by("OK").as_deref(),
                Some("Delete report? This cannot be undone."),
                "{role_name}"
            );
            assert_eq!(by("New"), None, "{role_name}: outside the dialog");
        }
        assert!(is_dialog(ROLE_DIALOG, "Dialog") && is_dialog(ROLE_ALERT, "") && is_dialog(ROLE_FILE_CHOOSER, ""));
        assert!(!is_dialog(23, "frame") && !is_dialog(39, "panel"));
    }

    /// A scripted AT-SPI bus: two applications, one of them the target.
    #[derive(Default)]
    pub struct FakeBus {
        pub registry_down: bool,
        pub pending: Changes,
        pub pids: HashMap<String, u32>,
        pub nodes: HashMap<ObjRef, (NodeInfo, Vec<ObjRef>, Option<String>)>,
        pub text_reads: Vec<ObjRef>,
        pub info_reads: Vec<ObjRef>,
        pub guard_batches: Vec<Vec<ObjRef>>,
        pub acted: Vec<(String, ObjRef)>,
    }

    pub fn obj(bus: &str, path: &str) -> ObjRef {
        ObjRef {
            bus: bus.into(),
            path: path.into(),
        }
    }

    pub fn showing() -> Vec<u32> {
        vec![
            (1 << state::ENABLED) | (1 << state::SENSITIVE) | (1 << state::SHOWING) | (1 << state::VISIBLE),
            0,
        ]
    }

    impl FakeBus {
        #[allow(clippy::too_many_arguments)]
        pub fn add(
            &mut self,
            o: ObjRef,
            role_name: &str,
            role: u32,
            name: &str,
            ext: [i32; 4],
            kids: Vec<ObjRef>,
            text: Option<&str>,
        ) {
            let mut interfaces = vec![
                "org.a11y.atspi.Accessible".to_string(),
                "org.a11y.atspi.Component".to_string(),
            ];
            if text.is_some() {
                interfaces.push("org.a11y.atspi.Text".into());
                interfaces.push("org.a11y.atspi.EditableText".into());
            }
            let info = NodeInfo {
                role,
                role_name: role_name.into(),
                name: name.into(),
                description: String::new(),
                states: if role_name == "application" {
                    vec![0, 0]
                } else {
                    showing()
                },
                interfaces,
                child_count: None,
                extents: Some(ext),
                children: None,
            };
            self.nodes.insert(o, (info, kids, text.map(str::to_string)));
        }

        /// Target app `:1.5` (pid 10): window > [Name entry, password, Go button, hidden panel > secret button,
        /// a plug embedded from the other app, a plug on the target's second connection `:1.7`].
        /// Other app `:1.9` (pid 20): one button.
        pub fn fixture() -> FakeBus {
            let mut b = FakeBus::default();
            b.pids.insert(":1.5".into(), 10);
            b.pids.insert(":1.7".into(), 10);
            b.pids.insert(":1.9".into(), 20);
            let root = "/org/a11y/atspi/accessible/root";
            b.add(
                obj(":1.5", root),
                "application",
                75,
                "gtk_fixture",
                [0, 0, 0, 0],
                vec![obj(":1.5", "/w")],
                None,
            );
            b.add(
                obj(":1.5", "/w"),
                "frame",
                23,
                "Freefall Fixture",
                [100, 100, 400, 300],
                vec![
                    obj(":1.5", "/name"),
                    obj(":1.5", "/pw"),
                    obj(":1.5", "/go"),
                    obj(":1.5", "/hidden"),
                    obj(":1.9", "/b"),
                    obj(":1.7", "/plug"),
                ],
                None,
            );
            b.add(
                obj(":1.7", "/plug"),
                "push button",
                43,
                "Plug",
                [110, 210, 80, 30],
                vec![],
                None,
            );
            b.add(
                obj(":1.5", "/name"),
                "text",
                61,
                "Name",
                [110, 110, 200, 24],
                vec![],
                Some("Ada"),
            );
            b.add(
                obj(":1.5", "/pw"),
                "password text",
                ROLE_PASSWORD_TEXT,
                "Password",
                [110, 140, 200, 24],
                vec![obj(":1.5", "/pw/inner")],
                Some("hunter2"),
            );
            b.add(
                obj(":1.5", "/pw/inner"),
                "label",
                29,
                "inner",
                [110, 140, 10, 10],
                vec![],
                None,
            );
            b.add(
                obj(":1.5", "/go"),
                "push button",
                43,
                "Go",
                [110, 170, 80, 30],
                vec![],
                None,
            );
            b.add(
                obj(":1.5", "/hidden"),
                "panel",
                39,
                "Hidden",
                [0, 0, 10, 10],
                vec![obj(":1.5", "/secret")],
                None,
            );
            b.nodes.get_mut(&obj(":1.5", "/hidden")).unwrap().0.states = vec![1 << state::ENABLED, 0];
            b.add(
                obj(":1.5", "/secret"),
                "push button",
                43,
                "Secret",
                [0, 0, 10, 10],
                vec![],
                None,
            );
            b.add(
                obj(":1.9", root),
                "application",
                75,
                "other",
                [0, 0, 0, 0],
                vec![obj(":1.9", "/b")],
                None,
            );
            b.add(
                obj(":1.9", "/b"),
                "push button",
                43,
                "Other app",
                [0, 0, 50, 20],
                vec![],
                None,
            );
            b
        }
    }

    impl Source for FakeBus {
        fn change_pending(&self) -> Option<bool> {
            Some(self.pending != Changes::Clean)
        }
        fn changes(&mut self, _: &str) -> Changes {
            std::mem::replace(&mut self.pending, Changes::Clean)
        }
        fn apps(&mut self) -> Result<Vec<ObjRef>, String> {
            if self.registry_down {
                return Err("registry offline".into());
            }
            let root = "/org/a11y/atspi/accessible/root";
            let mut apps: Vec<ObjRef> = self
                .pids
                .keys()
                .map(|b| obj(b, root))
                .filter(|o| self.nodes.contains_key(o))
                .collect();
            apps.sort_by(|a, b| a.bus.cmp(&b.bus));
            Ok(apps)
        }
        fn pid(&mut self, bus: &str) -> Option<u32> {
            self.pids.get(bus).copied()
        }
        fn ancestors_readable(&mut self, objects: &[ObjRef]) -> bool {
            self.guard_batches.push(objects.to_vec());
            objects.iter().all(|o| {
                self.nodes
                    .get(o)
                    .is_some_and(|n| n.0.readable(o.path == "/org/a11y/atspi/accessible/root"))
            })
        }
        fn info(&mut self, o: &ObjRef) -> Result<NodeInfo, String> {
            self.info_reads.push(o.clone());
            self.nodes.get(o).map(|n| n.0.clone()).ok_or("gone".into())
        }
        fn children(&mut self, o: &ObjRef) -> Result<Vec<ObjRef>, String> {
            self.nodes.get(o).map(|n| n.1.clone()).ok_or("gone".into())
        }
        fn text(&mut self, o: &ObjRef, _max: i32) -> Option<String> {
            self.text_reads.push(o.clone());
            self.nodes.get(o).and_then(|n| n.2.clone())
        }
        fn do_action(&mut self, o: &ObjRef, _preferred: &[&str]) -> Result<(), String> {
            self.acted.push(("press".into(), o.clone()));
            Ok(())
        }
        fn grab_focus(&mut self, o: &ObjRef) -> Result<(), String> {
            self.acted.push(("focus".into(), o.clone()));
            Ok(())
        }
        fn insert_text(&mut self, o: &ObjRef, text: &str) -> Result<(), String> {
            self.acted.push((format!("insert {text}"), o.clone()));
            Ok(())
        }
    }

    pub struct Alive(pub HashMap<u32, u64>);
    impl ProcessProbe for Alive {
        fn start_time(&self, pid: u32) -> Option<u64> {
            self.0.get(&pid).copied()
        }
    }

    #[test]
    fn walks_only_the_target_and_never_reads_password_text() {
        let mut bus = FakeBus::fixture();
        let target = TargetBinding { pid: 10, start_time: 7 };
        let probe = Alive(HashMap::from([(10, 7), (20, 9)]));
        // Frame shows global [100,100,400,300] at 800x600 (scale 2).
        let (roots, listed) = read_tree(&mut bus, target, &probe, [100.0, 100.0, 400.0, 300.0], [800, 600]).unwrap();
        assert!(
            bus.info_reads.iter().all(|o| o.bus != ":1.9"),
            "the other app's objects are never read, even embedded"
        );
        assert!(
            bus.info_reads.contains(&obj(":1.7", "/plug")),
            "the target's own second connection is read"
        );
        assert_eq!(
            bus.text_reads,
            vec![obj(":1.5", "/name")],
            "password text is never read"
        );
        assert!(
            !bus.info_reads.contains(&obj(":1.5", "/pw/inner")),
            "nothing under a password field is walked"
        );
        assert!(
            !bus.info_reads.contains(&obj(":1.5", "/secret")),
            "hidden subtrees are skipped"
        );
        let (table, _) = freefall_client_core::privacy::element_table(&roots, target, [800, 600]);
        let rows: Vec<_> = table
            .iter()
            .map(|e| {
                (
                    e.role.as_str(),
                    e.title.clone().unwrap(),
                    e.value.clone(),
                    [e.x, e.y, e.w, e.h],
                )
            })
            .collect();
        assert_eq!(
            rows,
            vec![
                ("field", "Name".to_string(), Some("Ada".to_string()), [20, 20, 400, 48]),
                ("button", "Go".to_string(), None, [20, 140, 160, 60]),
                ("button", "Plug".to_string(), None, [20, 220, 160, 60]),
            ]
        );
        let go = find(&listed, "button", Some(&"Go".to_string()), None, [20, 140, 160, 60]).unwrap();
        assert_eq!(go.obj, obj(":1.5", "/go"));
        assert!(find(&listed, "field", Some(&"Password".to_string()), None, [20, 80, 400, 48]).is_none());

        // A reused pid (other start time) reads nothing at all.
        let mut bus = FakeBus::fixture();
        let reused = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let (roots, listed) = read_tree(&mut bus, reused, &probe, [0.0, 0.0, 10.0, 10.0], [10, 10]).unwrap();
        assert!(roots.is_empty() && listed.is_empty() && bus.info_reads.is_empty());
    }

    #[test]
    fn only_the_next_container_can_request_children_with_bounds() {
        let requests = |expand: Expansion, count| {
            (0..BATCH)
                .filter(|&i| expand.for_index(i, BATCH).needs_list(count))
                .collect::<Vec<_>>()
        };
        assert!(requests(Expansion::None, Some(1)).is_empty());
        assert!(requests(Expansion::First, Some(0)).is_empty());
        assert_eq!(requests(Expansion::First, Some(1)), [0]);
        assert_eq!(requests(Expansion::First, None), [0]);
        assert_eq!(requests(Expansion::Branch, Some(0)), [BATCH - 1]);
        assert_eq!(requests(Expansion::Branch, Some(1)), [BATCH - 1]);
    }

    #[test]
    fn batches_keep_depth_first_order_across_missing_and_hidden_siblings() {
        let mut bus = FakeBus::default();
        let root = obj(":1.5", "/org/a11y/atspi/accessible/root");
        let kids: Vec<_> = (0..12).map(|i| obj(":1.5", &format!("/{i}"))).collect();
        let nested = obj(":1.5", "/nested");
        bus.pids.insert(root.bus.clone(), 10);
        bus.add(root.clone(), "application", 75, "app", [0; 4], kids.clone(), None);
        bus.add(nested.clone(), "button", 43, "nested", [0; 4], vec![], None);
        for (i, kid) in kids.iter().enumerate() {
            if i == 3 {
                continue;
            }
            let children = if i == 1 { vec![nested.clone()] } else { vec![] };
            bus.add(kid.clone(), "entry", 79, "field", [0; 4], children, Some("test"));
        }
        bus.nodes.get_mut(&kids[7]).unwrap().0.states.clear();
        bus.nodes.get_mut(&kids[8]).unwrap().0.role = ROLE_PASSWORD_TEXT;
        let target = TargetBinding { pid: 10, start_time: 7 };
        let probe = Alive(HashMap::from([(10, 7)]));
        let (_, listed) = read_tree(&mut bus, target, &probe, [0., 0., 10., 10.], [10, 10]).unwrap();
        let paths: Vec<_> = listed.iter().map(|n| n.obj.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                root.path.as_str(),
                "/0",
                "/1",
                "/nested",
                "/2",
                "/4",
                "/5",
                "/6",
                "/9",
                "/10",
                "/11"
            ]
        );
        assert_eq!(bus.text_reads.len(), 9);
        assert!(!bus.text_reads.contains(&kids[7]) && !bus.text_reads.contains(&kids[8]));

        // 第一批中的嵌套节点不能使后续读取越过硬上限。
        bus.nodes.get_mut(&kids[1]).unwrap().1 = vec![nested; MAX_NODES];
        bus.info_reads.clear();
        read_tree(&mut bus, target, &probe, [0., 0., 10., 10.], [10, 10]).unwrap();
        assert_eq!(bus.info_reads.len(), MAX_NODES);
    }

    #[test]
    fn the_walk_marks_a_dialog_by_its_numeric_role() {
        // A translated role name: the numeric role still makes it a dialog.
        let mut bus = FakeBus::fixture();
        bus.add(
            obj(":1.5", "/dlg"),
            "Dialogfenster",
            ROLE_DIALOG,
            "Delete report?",
            [150, 150, 200, 100],
            vec![obj(":1.5", "/dlg/msg"), obj(":1.5", "/dlg/ok")],
            None,
        );
        bus.add(
            obj(":1.5", "/dlg/msg"),
            "label",
            29,
            "This cannot be undone.",
            [160, 160, 150, 20],
            vec![],
            None,
        );
        bus.add(
            obj(":1.5", "/dlg/ok"),
            "push button",
            43,
            "OK",
            [160, 200, 60, 20],
            vec![],
            None,
        );
        bus.nodes
            .get_mut(&obj(":1.5", "/w"))
            .unwrap()
            .1
            .push(obj(":1.5", "/dlg"));
        let target = TargetBinding { pid: 10, start_time: 7 };
        let probe = Alive(HashMap::from([(10, 7)]));
        let (roots, _) = read_tree(&mut bus, target, &probe, [100.0, 100.0, 400.0, 300.0], [400, 300]).unwrap();
        let (table, _) = element_table(&roots, target, [400, 300]);
        let dialog = |t: &str| {
            table
                .iter()
                .find(|e| e.title.as_deref() == Some(t))
                .unwrap()
                .dialog
                .clone()
        };
        assert_eq!(dialog("OK").as_deref(), Some("Delete report? This cannot be undone."));
        assert_eq!(dialog("Go"), None);
    }

    #[test]
    fn states_and_mapping() {
        assert!(has_state(&showing(), state::SHOWING));
        assert!(!has_state(&[0, 0], state::ENABLED));
        assert!(!has_state(&[], state::ENABLED));
        assert!(has_state(&[0, 1], 32));
        assert_eq!(
            to_frame([150, 150, 10, 10], [100.0, 100.0, 200.0, 200.0], [400, 400]),
            [100, 100, 20, 20]
        );
        let info = NodeInfo {
            role: ROLE_PASSWORD_TEXT,
            role_name: "Passworttext".into(),
            ..Default::default()
        };
        assert!(info.secure(), "the numeric role wins over a translated name");
    }
}
