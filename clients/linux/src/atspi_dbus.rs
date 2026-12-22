//! The AT-SPI bus over zbus (Linux only): the registry's applications, the
//! pid behind each connection, and per-object Accessible, Component, Text,
//! Action and EditableText calls. The walk rules live in `atspi`.
//!
//! Never run on real Linux by its author: cross-checked from macOS; the Xvfb
//! end-to-end test exercises it against at-spi2-core and a GTK app.

use std::time::Duration;

use freefall_client_core::transport::FrameWake;
use futures_util::future::{join, join_all, join3};
use futures_util::stream::{self, StreamExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use zbus::blocking::Connection;
use zbus::zvariant::{DynamicType, OwnedObjectPath, OwnedValue, Type, Value};

use crate::atspi::{BATCH, Change, Changes, Expansion, NodeInfo, NodeRead, ObjRef, Source, press_action_index};

const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const COMPONENT: &str = "org.a11y.atspi.Component";
const TEXT: &str = "org.a11y.atspi.Text";
const EDITABLE: &str = "org.a11y.atspi.EditableText";
const ACTION: &str = "org.a11y.atspi.Action";
/// ATSPI_COORD_TYPE_SCREEN.
const COORD_SCREEN: u32 = 0;
/// A busy application must not stall the client.
const CALL_TIMEOUT: Duration = Duration::from_millis(1500);
// 限制并发占用，避免一次把整个桌面的请求塞进连接队列。
const APP_WINDOW: usize = 16;

fn e<E: std::fmt::Display>(err: E) -> String {
    format!("at-spi: {err}")
}

use std::sync::{Arc, Mutex};

// 只读取事件类型、路径和细分名称。Cache 正文、文本、状态值和子对象都不是可信数据。
#[derive(Debug, PartialEq)]
enum Event {
    Path(String, Change),
    Cache,
}

fn local_change(msg: &zbus::Message) -> Option<Event> {
    let header = msg.header();
    let member = header.member()?.as_str();
    match header.interface()?.as_str() {
        "org.a11y.atspi.Cache" if matches!(member, "AddAccessible" | "RemoveAccessible") => return Some(Event::Cache),
        "org.a11y.atspi.Event.Object" => {}
        _ => return None,
    }
    let scope = match member {
        "BoundsChanged" => Change::Bounds,
        "VisibleDataChanged" => Change::Object,
        _ => {
            let body = msg.body();
            let (detail, _) = body.data().deserialize::<&str>().ok()?;
            match (member, detail) {
                ("PropertyChange", "accessible-name" | "accessible-description") => Change::Object,
                ("TextChanged", "insert" | "delete")
                | ("TextCaretMoved" | "TextSelectionChanged", "")
                | ("StateChanged", "enabled" | "sensitive") => Change::Leaf,
                ("StateChanged", "showing" | "visible" | "defunct" | "has-tooltip")
                | ("PropertyChange", "widget" | "accessible-parent") => Change::Member,
                ("ChildrenChanged", "add" | "remove") => Change::Branch,
                _ => return None,
            }
        }
    };
    Some(Event::Path(header.path()?.to_string(), scope))
}

// 一列控件和几层容器可能一起重排。额外两批只容纳纯布局通知，不放宽结构事件的上限。
const MAX_LAYOUT_PATHS: usize = 3 * BATCH;

fn record_change(changes: &mut Changes, event: Option<Event>) {
    if *changes == Changes::Clean {
        *changes = Changes::Local {
            paths: Vec::new(),
            cache_changed: false,
        };
    }
    let Changes::Local { paths, cache_changed } = changes else {
        return;
    };
    match event {
        None => {
            *changes = Changes::Full;
            return;
        }
        Some(Event::Cache) => *cache_changed = true,
        Some(Event::Path(path, scope)) => {
            if let Some((_, previous)) = paths.iter_mut().find(|(p, _)| *p == path) {
                // 容器本身也发生挂接变化时，旧父链不能作为局部刷新的依据。
                if matches!(
                    (*previous, scope),
                    (Change::Member, Change::Branch) | (Change::Branch, Change::Member)
                ) {
                    *changes = Changes::Full;
                    return;
                }
                *previous = (*previous).max(scope);
            } else if paths.len() < MAX_LAYOUT_PATHS {
                paths.push((path, scope));
            } else {
                *changes = Changes::Full;
                return;
            }
        }
    }
    // 也检查已存在路径的升级，以及最后才到的 Cache 通知，结果不依赖事件顺序。
    if paths.len() > BATCH
        && (*cache_changed
            || paths.iter().any(|(_, c)| matches!(c, Change::Branch | Change::Member))
            || paths.iter().filter(|(_, c)| *c != Change::Bounds).count() > BATCH)
    {
        *changes = Changes::Full;
    }
}

struct Watch {
    bus: String,
    connection: Connection,
    dirty: Arc<Mutex<Changes>>,
    wake: FrameWake,
    reader: std::thread::JoinHandle<()>,
}

impl Watch {
    fn start(address: &str, bus: &str) -> Result<Self, String> {
        let connection = zbus::blocking::connection::Builder::address(address)
            .map_err(e)?
            .method_timeout(CALL_TIMEOUT)
            .build()
            .map_err(e)?;
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(zbus::names::UniqueName::try_from(bus).map_err(e)?)
            .map_err(e)?
            .build();
        let events = zbus::blocking::MessageIterator::for_match_rule(rule, &connection, Some(32)).map_err(e)?;
        connection
            .call_method(
                Some(REGISTRY),
                "/org/a11y/atspi/registry",
                Some(REGISTRY),
                "RegisterEvent",
                &("Object:", Vec::<String>::new(), bus),
            )
            .map_err(e)?;
        let dirty = Arc::new(Mutex::new(Changes::Clean));
        let flag = dirty.clone();
        let wake = FrameWake::default();
        let notify = wake.clone();
        let reader = std::thread::Builder::new()
            .name("atspi-events".into())
            .spawn(move || {
                for result in events {
                    let Ok(msg) = result else { break };
                    let mut pending = flag.lock().unwrap();
                    if *pending != Changes::Full {
                        let first = *pending == Changes::Clean;
                        record_change(&mut pending, local_change(&msg));
                        if first {
                            notify.notify();
                        }
                    }
                }
            })
            .map_err(e)?;
        Ok(Self {
            bus: bus.into(),
            connection,
            dirty,
            wake,
            reader,
        })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.connection.clone().close();
    }
}

pub struct DbusSource {
    conn: Connection,
    address: String,
    watch: Option<Watch>,
    unsupported: Option<String>,
}

impl DbusSource {
    /// Connect to the accessibility bus (its address comes from the session
    /// bus), turning toolkit accessibility on for apps that wait for it.
    /// Called only for Private mode (an element table of the bound target);
    /// full-screen sessions never connect, so they never switch it on.
    pub fn connect() -> Result<DbusSource, String> {
        let session = Connection::session().map_err(e)?;
        // org.a11y.Status.IsEnabled = true: GTK4 and Qt only expose their
        // trees once an assistive technology is announced. Best effort.
        let _ = session.call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.freedesktop.DBus.Properties"),
            "Set",
            &("org.a11y.Status", "IsEnabled", Value::from(true)),
        );
        let address: String = session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.a11y.Bus"),
                "GetAddress",
                &(),
            )
            .map_err(e)?
            .body()
            .deserialize()
            .map_err(e)?;
        let conn = zbus::blocking::connection::Builder::address(address.as_str())
            .map_err(e)?
            .method_timeout(CALL_TIMEOUT)
            .build()
            .map_err(e)?;
        Ok(DbusSource {
            conn,
            address,
            watch: None,
            unsupported: None,
        })
    }

    /// Resolve Chromium's primary web content, not an arbitrary descendant such
    /// as a toolbar, iframe or docked developer tools. Never follow foreign buses.
    pub(crate) fn web_document(&mut self, app: &ObjRef, window: [i32; 4]) -> Option<(ObjRef, [i32; 4], String)> {
        use crate::atspi::has_state;
        const FRAME: u32 = 23;
        const DOCUMENT_WEB: u32 = 95;
        const ACTIVE: u32 = 1;
        const EMBEDS: u32 = 13;
        type Relation = (u32, Vec<(String, OwnedObjectPath)>);
        let frames = self.children(app).ok()?;
        let [frame] = frames.as_slice() else { return None };
        if frame.bus != app.bus {
            return None;
        }
        let guard = zbus::block_on(self.read_guard(frame)).ok()?;
        if guard.role != FRAME || !has_state(&guard.states, ACTIVE) || !guard.readable(false) {
            return None;
        }
        let extents = |path: &str| -> Option<[i32; 4]> {
            let (x, y, w, h) = self
                .call(&app.bus, path, COMPONENT, "GetExtents", &(COORD_SCREEN,))
                .ok()?;
            Some([x, y, w, h])
        };
        if extents(&frame.path)? != window {
            return None;
        }
        let relations: Vec<Relation> = self
            .call(&app.bus, &frame.path, ACCESSIBLE, "GetRelationSet", &())
            .ok()?;
        let mut embeds = relations.into_iter().filter(|r| r.0 == EMBEDS).flat_map(|r| r.1);
        let (bus, path) = embeds.next()?;
        if bus != app.bus || embeds.next().is_some() {
            return None;
        }
        let doc = ObjRef {
            bus,
            path: path.to_string(),
        };
        let guard = zbus::block_on(self.read_guard(&doc)).ok()?;
        if guard.role != DOCUMENT_WEB || !guard.readable(false) {
            return None;
        }
        let bounds = extents(&doc.path)?;
        let url: String = self
            .call(
                &app.bus,
                &doc.path,
                "org.a11y.atspi.Document",
                "GetAttributeValue",
                &("URI",),
            )
            .ok()?;
        (!url.is_empty()).then_some((doc, bounds, url))
    }

    fn call<B, R>(&self, dest: &str, path: &str, iface: &str, method: &str, body: &B) -> Result<R, String>
    where
        B: Serialize + DynamicType,
        R: DeserializeOwned + Type,
    {
        zbus::block_on(self.call_async(dest, path, iface, method, body))
    }

    async fn call_async<B, R>(&self, dest: &str, path: &str, iface: &str, method: &str, body: &B) -> Result<R, String>
    where
        B: Serialize + DynamicType,
        R: DeserializeOwned + Type,
    {
        self.conn
            .inner()
            .call_method(Some(dest), path, Some(iface), method, body)
            .await
            .map_err(e)?
            .body()
            .deserialize::<R>()
            .map_err(e)
    }

    fn prop<T>(&self, dest: &str, path: &str, iface: &str, name: &str) -> Result<T, String>
    where
        T: TryFrom<OwnedValue>,
        T::Error: std::fmt::Display,
    {
        let v: OwnedValue = self.call(dest, path, "org.freedesktop.DBus.Properties", "Get", &(iface, name))?;
        T::try_from(v).map_err(e)
    }

    // 祖先核验和完整读取共用此步骤，不请求名称、描述或文本。
    async fn read_guard(&self, o: &ObjRef) -> Result<NodeInfo, String> {
        let (b, p) = (o.bus.as_str(), o.path.as_str());
        let (states, role, role_name) = join3(
            self.call_async::<_, Vec<u32>>(b, p, ACCESSIBLE, "GetState", &()),
            self.call_async(b, p, ACCESSIBLE, "GetRole", &()),
            self.call_async(b, p, ACCESSIBLE, "GetRoleName", &()),
        )
        .await;
        Ok(NodeInfo {
            states: states?,
            role: role?,
            role_name: role_name?,
            ..Default::default()
        })
    }

    async fn read_attributes(&self, o: &ObjRef, mut info: NodeInfo, expand: Expansion) -> Result<NodeInfo, String> {
        let (b, p) = (o.bus.as_str(), o.path.as_str());
        if !info.readable(p == ROOT) {
            return Ok(info);
        }
        let (interfaces, props) = join(
            self.call_async(b, p, ACCESSIBLE, "GetInterfaces", &()),
            self.call_async::<_, std::collections::HashMap<String, OwnedValue>>(
                b,
                p,
                "org.freedesktop.DBus.Properties",
                "GetAll",
                &(ACCESSIBLE,),
            ),
        )
        .await;
        info.interfaces = interfaces?;
        let mut props = props.unwrap_or_default();
        info.child_count = props.remove("ChildCount").and_then(|v| i32::try_from(v).ok());
        for (key, field) in [("Name", &mut info.name), ("Description", &mut info.description)] {
            *field = match props.remove(key).and_then(|v| String::try_from(v).ok()) {
                Some(s) => s,
                None => self
                    .call_async::<_, OwnedValue>(b, p, "org.freedesktop.DBus.Properties", "Get", &(ACCESSIBLE, key))
                    .await
                    .ok()
                    .and_then(|v| String::try_from(v).ok())
                    .unwrap_or_default(),
            };
        }
        if info.has(COMPONENT) {
            let bounds = self.call_async::<_, (i32, i32, i32, i32)>(b, p, COMPONENT, "GetExtents", &(COORD_SCREEN,));
            let result = if expand.needs_list(info.child_count) {
                // 子列表与屏幕坐标互不依赖。先发子列表，避免它排在可能阻塞的坐标请求后面。
                let (children, result) = join(self.read_child_refs(o), bounds).await;
                info.children = Some(children);
                result
            } else {
                bounds.await
            };
            info.extents = result.ok().map(|(x, y, w, h)| [x, y, w, h]);
        }
        Ok(info)
    }

    async fn read_child_refs(&self, o: &ObjRef) -> Result<Vec<ObjRef>, String> {
        let kids: Vec<(String, OwnedObjectPath)> =
            self.call_async(&o.bus, &o.path, ACCESSIBLE, "GetChildren", &()).await?;
        Ok(kids
            .into_iter()
            .map(|(bus, path)| ObjRef {
                bus,
                path: path.as_str().to_string(),
            })
            .collect())
    }

    async fn read_child(&self, obj: &ObjRef, guard: NodeInfo, expand: Expansion) -> Option<NodeRead> {
        let info = self.read_attributes(obj, guard, expand).await.ok()?;
        let value = if info.needs_text(false) {
            self.call_async(&obj.bus, &obj.path, TEXT, "GetText", &(0i32, crate::atspi::MAX_TEXT))
                .await
                .ok()
        } else {
            None
        };
        Some((info, value))
    }

    async fn connection_pid(&self, bus: &str) -> Option<u32> {
        self.call_async(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
            &(bus,),
        )
        .await
        .ok()
    }

    pub fn app_names(&mut self) -> Vec<(u32, String)> {
        self.app_names_for(None)
    }

    /// pid:N 只请求目标的名称。按名匹配时仍须等所有候选返回，不能抢选第一个。
    pub fn app_names_for(&mut self, target_pid: Option<u32>) -> Vec<(u32, String)> {
        let apps = self.app_pids().unwrap_or_default();
        let selected = apps.iter().filter(|(_, pid)| target_pid.is_none_or(|t| t == *pid));
        let src = &*self;
        zbus::block_on(
            stream::iter(selected)
                .map(|(app, pid)| async move {
                    let name = src
                        .call_async::<_, OwnedValue>(
                            &app.bus,
                            &app.path,
                            "org.freedesktop.DBus.Properties",
                            "Get",
                            &(ACCESSIBLE, "Name"),
                        )
                        .await
                        .ok()?;
                    Some((*pid, String::try_from(name).ok()?))
                })
                .buffered(APP_WINDOW)
                .filter_map(std::future::ready)
                .collect(),
        )
    }
}

// 同一观察内，布局变化的祖先也可能是脏节点。守卫只读状态与角色，不读控件内容。
// 从末尾划分批次，保证所有脏节点一起在最后一批核验，避免等待更深父链时复用旧检查。
async fn change_guards<'a, F>(
    ancestors: &'a [ObjRef],
    dirty: &'a [ObjRef],
    read: impl Fn(&'a ObjRef) -> F,
) -> Option<Vec<NodeInfo>>
where
    F: Future<Output = Result<NodeInfo, String>>,
{
    let checks: Vec<_> = ancestors.iter().filter(|o| !dirty.contains(o)).chain(dirty).collect();
    let mut guards = Vec::with_capacity(dirty.len());
    for batch in checks.rchunks(BATCH).rev() {
        let results = join_all(batch.iter().copied().map(&read)).await;
        for (&obj, result) in batch.iter().zip(results) {
            let guard = result.ok()?;
            if !guard.readable(obj.path == ROOT) {
                return None;
            }
            if dirty.contains(obj) {
                guards.push(guard);
            }
        }
    }
    Some(guards)
}

impl Source for DbusSource {
    fn change_pending(&self) -> Option<bool> {
        let watch = self.watch.as_ref()?;
        (!watch.reader.is_finished()).then(|| *watch.dirty.lock().unwrap() != Changes::Clean)
    }

    fn change_wake(&self) -> Option<&FrameWake> {
        Some(&self.watch.as_ref()?.wake)
    }

    fn stop_watching(&mut self) {
        self.watch = None;
    }

    fn changes(&mut self, bus: &str) -> Changes {
        if let Some(w) = &self.watch
            && w.bus == bus
        {
            if w.reader.is_finished() {
                return Changes::Full;
            }
            // 在同一把锁内消费提示和变化，不能清掉下一批的唤醒。
            let mut dirty = w.dirty.lock().unwrap();
            w.wake.clear();
            return std::mem::replace(&mut *dirty, Changes::Clean);
        }
        if self.unsupported.as_deref() != Some(bus) {
            self.watch = Watch::start(&self.address, bus).ok();
            self.unsupported = self.watch.is_none().then(|| bus.to_owned());
        }
        Changes::Full
    }

    fn apps(&mut self) -> Result<Vec<ObjRef>, String> {
        let kids: Vec<(String, OwnedObjectPath)> = self.call(REGISTRY, ROOT, ACCESSIBLE, "GetChildren", &())?;
        Ok(kids
            .into_iter()
            .map(|(bus, path)| ObjRef {
                bus,
                path: path.as_str().to_string(),
            })
            .collect())
    }

    fn pid(&mut self, bus: &str) -> Option<u32> {
        zbus::block_on(self.connection_pid(bus))
    }

    fn app_pids(&mut self) -> Result<Vec<(ObjRef, u32)>, String> {
        let apps = self.apps()?;
        let src = &*self;
        Ok(zbus::block_on(
            stream::iter(apps)
                .map(|app| async move {
                    let pid = src.connection_pid(&app.bus).await?;
                    Some((app, pid))
                })
                .buffered(APP_WINDOW)
                .filter_map(std::future::ready)
                .collect(),
        ))
    }

    fn info(&mut self, o: &ObjRef) -> Result<NodeInfo, String> {
        zbus::block_on(async {
            self.read_attributes(o, self.read_guard(o).await?, Expansion::None)
                .await
        })
    }

    fn ancestors_readable(&mut self, objects: &[ObjRef]) -> bool {
        zbus::block_on(change_guards(objects, &[], |obj| self.read_guard(obj))).is_some()
    }

    fn read_changes(&mut self, ancestors: &[ObjRef], dirty: &[ObjRef]) -> Option<Vec<Option<NodeRead>>> {
        zbus::block_on(async {
            let guards = change_guards(ancestors, dirty, |obj| self.read_guard(obj)).await?;
            let reads = dirty
                .iter()
                .zip(guards)
                .map(|(o, guard)| self.read_child(o, guard, Expansion::None));
            Some(join_all(reads).await)
        })
    }

    fn read_children(&mut self, objects: &[ObjRef]) -> Vec<Option<NodeRead>> {
        self.read_for_walk(objects, Expansion::None)
    }

    fn read_for_walk(&mut self, objects: &[ObjRef], expand: Expansion) -> Vec<Option<NodeRead>> {
        let src = &*self;
        zbus::block_on(join_all(objects.iter().enumerate().map(|(i, obj)| async move {
            let guard = src.read_guard(obj).await.ok()?;
            src.read_child(obj, guard, expand.for_index(i, objects.len())).await
        })))
    }

    fn children(&mut self, o: &ObjRef) -> Result<Vec<ObjRef>, String> {
        zbus::block_on(self.read_child_refs(o))
    }

    fn text(&mut self, o: &ObjRef, max: i32) -> Option<String> {
        self.call(&o.bus, &o.path, TEXT, "GetText", &(0i32, max)).ok()
    }

    fn do_action(&mut self, o: &ObjRef, preferred: &[&str]) -> Result<(), String> {
        let actions: Vec<(String, String, String)> = self.call(&o.bus, &o.path, ACTION, "GetActions", &())?;
        if actions.is_empty() {
            return Err("bad_command: the element has no action".into());
        }
        // GetActions lists the names in the desktop's language; GetName(i)
        // is the untranslated one that `preferred` holds (#1142).
        let localized: Vec<String> = actions.iter().map(|a| a.0.clone()).collect();
        let untranslated = |i: i32| -> Option<String> { self.call(&o.bus, &o.path, ACTION, "GetName", &(i,)).ok() };
        // Only a known press-like action: the first action of an unknown
        // element could do anything (delete, expand, open a menu).
        let index = press_action_index(actions.len(), &localized, untranslated, preferred)
            .ok_or("bad_command: the element has no press action (click, press, activate, toggle, jump or open)")?;
        let ok: bool = self.call(&o.bus, &o.path, ACTION, "DoAction", &(index,))?;
        if ok {
            Ok(())
        } else {
            Err("bad_command: the action was refused".into())
        }
    }

    fn grab_focus(&mut self, o: &ObjRef) -> Result<(), String> {
        let ok: bool = self.call(&o.bus, &o.path, COMPONENT, "GrabFocus", &())?;
        if ok {
            Ok(())
        } else {
            Err("bad_command: focus was refused".into())
        }
    }

    fn insert_text(&mut self, o: &ObjRef, text: &str) -> Result<(), String> {
        let caret: i32 = self.prop(&o.bus, &o.path, TEXT, "CaretOffset").unwrap_or(-1);
        let position = if caret >= 0 {
            caret
        } else {
            self.prop(&o.bus, &o.path, TEXT, "CharacterCount").unwrap_or(0)
        };
        let length = text.chars().count() as i32;
        let ok: bool = self.call(&o.bus, &o.path, EDITABLE, "InsertText", &(position, text, length))?;
        if ok {
            Ok(())
        } else {
            Err("bad_command: the field refused the text".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_guards_preserve_dirty_order_and_stop_before_content_on_failure() {
        use crate::atspi::tests::{obj, showing};
        use std::cell::RefCell;
        let mut ancestors = vec![obj(":1.5", ROOT)];
        ancestors.extend((1..=BATCH).map(|i| obj(":1.5", &format!("/parent{i}"))));
        let dirty = [obj(":1.5", "/child"), ancestors[1].clone(), ancestors[3].clone()];
        let calls = RefCell::new(Vec::new());
        let check = |blocked: &str| {
            zbus::block_on(change_guards(&ancestors, &dirty, |o| {
                calls.borrow_mut().push(o.clone());
                std::future::ready(if o.path == blocked && blocked == "/child" {
                    Err("gone".into())
                } else {
                    Ok(NodeInfo {
                        role_name: o.path.clone(),
                        role: if o.path == blocked {
                            crate::atspi::ROLE_PASSWORD_TEXT
                        } else {
                            0
                        },
                        states: if o.path == ROOT { vec![] } else { showing() },
                        ..Default::default()
                    })
                })
            }))
        };
        let guards = check("").unwrap();
        assert_eq!(calls.borrow().len(), ancestors.len() + 1);
        assert!(
            ancestors
                .iter()
                .all(|o| calls.borrow().iter().filter(|v| *v == o).count() == 1)
        );
        assert_eq!(
            guards.iter().map(|g| &g.role_name).collect::<Vec<_>>(),
            dirty.each_ref().map(|o| &o.path)
        );
        calls.borrow_mut().clear();
        assert!(check(ROOT).is_none());
        assert!(!calls.borrow().contains(&dirty[0]));
        assert!(check("/parent1").is_none());
        assert!(check("/child").is_none());
    }

    #[test]
    fn extra_batches_only_accept_layout_paths_even_after_coalescing() {
        let path = |i: usize, change| Some(Event::Path(format!("/item{i}"), change));
        let layout = || {
            let mut changes = Changes::Clean;
            for i in 0..MAX_LAYOUT_PATHS {
                record_change(&mut changes, path(i, Change::Bounds));
            }
            changes
        };
        let mut changes = layout();
        for i in 0..BATCH {
            record_change(&mut changes, path(i, Change::Object));
            record_change(&mut changes, path(i, Change::Bounds));
        }
        assert!(matches!(&changes, Changes::Local { paths, .. } if paths.len() == MAX_LAYOUT_PATHS));
        record_change(&mut changes, path(BATCH, Change::Leaf));
        assert_eq!(changes, Changes::Full);
        for event in [
            path(MAX_LAYOUT_PATHS, Change::Bounds),
            path(0, Change::Branch),
            path(0, Change::Member),
            Some(Event::Cache),
            None,
        ] {
            let mut changes = layout();
            record_change(&mut changes, event);
            assert_eq!(changes, Changes::Full);
        }
        let mut changes = Changes::Clean;
        record_change(&mut changes, path(0, Change::Branch));
        for i in 1..=BATCH {
            record_change(&mut changes, path(i, Change::Bounds));
        }
        assert_eq!(changes, Changes::Full);
    }

    #[test]
    fn coalesces_only_local_changes_and_never_downgrades_a_full_refresh() {
        let event = |member: &str, detail: &str| {
            let msg = zbus::Message::signal("/button", "org.a11y.atspi.Event.Object", member)
                .unwrap()
                .build(&(
                    detail,
                    0i32,
                    0i32,
                    Value::from("not a trusted value"),
                    std::collections::HashMap::<String, Value>::new(),
                ))
                .unwrap();
            local_change(&msg)
        };
        let mut changes = Changes::Clean;
        record_change(&mut changes, event("PropertyChange", "accessible-name"));
        record_change(&mut changes, event("BoundsChanged", ""));
        let expected = |scope| Changes::Local {
            paths: vec![("/button".into(), scope)],
            cache_changed: false,
        };
        assert_eq!(changes, expected(Change::Object));
        for (member, detail) in [
            ("TextChanged", "insert"),
            ("TextChanged", "delete"),
            ("TextCaretMoved", ""),
            ("TextSelectionChanged", ""),
            ("StateChanged", "enabled"),
            ("StateChanged", "sensitive"),
        ] {
            assert_eq!(event(member, detail), Some(Event::Path("/button".into(), Change::Leaf)));
            record_change(&mut changes, event(member, detail));
            assert_eq!(changes, expected(Change::Leaf));
        }
        let mut branch = Changes::Clean;
        for detail in ["add", "remove"] {
            record_change(&mut branch, event("ChildrenChanged", detail));
            assert_eq!(branch, expected(Change::Branch));
        }
        record_change(&mut branch, Some(Event::Path("/child".into(), Change::Member)));
        record_change(&mut branch, Some(Event::Cache));
        record_change(&mut branch, event("BoundsChanged", ""));
        assert_eq!(
            branch,
            Changes::Local {
                paths: vec![("/button".into(), Change::Branch), ("/child".into(), Change::Member)],
                cache_changed: true,
            }
        );
        record_change(&mut branch, event("StateChanged", "showing"));
        assert_eq!(branch, Changes::Full);
        for (member, detail) in [
            ("ChildrenChanged", "reorder"),
            ("StateChanged", "focused"),
            ("PropertyChange", "accessible-role"),
            ("TextChanged", "unknown"),
            ("Other", ""),
        ] {
            assert_eq!(event(member, detail), None);
        }
        for i in 0..crate::atspi::BATCH {
            record_change(&mut changes, Some(Event::Path(format!("/node{i}"), Change::Object)));
        }
        record_change(&mut changes, event("VisibleDataChanged", ""));
        assert_eq!(changes, Changes::Full);
    }
}
