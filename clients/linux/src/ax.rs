//! The core's `Accessibility` over AT-SPI: read the bound target's tree, and
//! act on its elements without the pointer (Action, Component.GrabFocus,
//! EditableText). Generic over the D-Bus seam so it is tested on any OS.

use freefall_client_core::backend::{Accessibility, AxAction};
use freefall_client_core::privacy::{AxNode, ProcessProbe, TargetBinding};
use freefall_client_core::protocol::AxElement;

use crate::atspi::{self, Changes, Listed, PRESS_ACTIONS, Source};

use std::time::{Duration, Instant};

struct Snapshot {
    target: TargetBinding,
    app: atspi::ObjRef,
    region: [f64; 4],
    frame: [u32; 2],
    since: Instant,
    roots: Vec<AxNode>,
    // 与树的先序遍历一一对应；不保留第二份控件内容或可执行对象表。
    objects: Vec<ObservedObject>,
}

struct ObservedObject {
    path: String,
    child_count: Option<i32>,
    parent: Option<usize>,
}

impl Snapshot {
    fn refresh(&mut self, src: &mut dyn Source, paths: Vec<String>) -> Option<()> {
        // 只允许上一轮确实可见、且在同一连接上唯一出现的对象。未知路径不可直接查询。
        let mut batch = Vec::with_capacity(paths.len());
        let mut positions = Vec::with_capacity(paths.len());
        let mut ancestors = Vec::new();
        for path in paths {
            let mut hits = self.objects.iter().enumerate().filter(|(_, o)| o.path == path);
            let (index, object) = hits.next()?;
            if index == 0 || hits.next().is_some() || object.child_count.is_none() {
                return None;
            }
            let mut parent = object.parent;
            while let Some(i) = parent {
                if ancestors.contains(&i) {
                    break;
                }
                ancestors.push(i);
                parent = self.objects[i].parent;
            }
            positions.push(index);
            batch.push(atspi::ObjRef {
                bus: self.app.bus.clone(),
                path,
            });
        }
        // 祖先可能没有发出事件。先只读状态和角色，整条路径仍可见才允许请求属性和正文。
        let guards: Vec<_> = ancestors
            .into_iter()
            .map(|i| atspi::ObjRef {
                bus: self.app.bus.clone(),
                path: self.objects[i].path.clone(),
            })
            .collect();
        if !guards.chunks(atspi::BATCH).all(|chunk| src.ancestors_readable(chunk)) {
            return None;
        }
        let results = src.read_children(&batch);
        if results.len() != positions.len() {
            return None;
        }
        for (mut index, result) in positions.into_iter().zip(results) {
            let (info, value) = result?;
            if info.child_count != self.objects[index].child_count || (info.needs_text(false) && value.is_none()) {
                return None;
            }
            let mut node = info.into_node(value, false, self.target, self.region, self.frame)?;
            let old = preorder_node(&mut self.roots, &mut index)?;
            if node.role != old.role || node.dialog != old.dialog {
                return None;
            }
            node.children = std::mem::take(&mut old.children);
            *old = node;
        }
        // 局部刷新不延长完整快照的有效期，也不消费读取期间到达的后续事件。
        Some(())
    }
}

fn preorder_node<'a>(nodes: &'a mut [AxNode], index: &mut usize) -> Option<&'a mut AxNode> {
    for node in nodes {
        if *index == 0 {
            return Some(node);
        }
        *index -= 1;
        if let Some(found) = preorder_node(&mut node.children, index) {
            return Some(found);
        }
    }
    None
}

pub struct AtspiAx<S: Source> {
    snapshot: Option<Snapshot>,
    pub src: S,
    probe: Box<dyn ProcessProbe>,
    /// Objects behind the last tree read (the session re-reads right before acting).
    listed: Vec<Listed>,
    last_target: Option<TargetBinding>,
}

impl<S: Source> AtspiAx<S> {
    pub fn new(src: S, probe: Box<dyn ProcessProbe>) -> Self {
        AtspiAx {
            snapshot: None,
            src,
            probe,
            listed: Vec::new(),
            last_target: None,
        }
    }
}

impl<S: Source> Accessibility for AtspiAx<S> {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.snapshot = None;
        self.last_target = None;
        let (roots, listed) = atspi::read_tree(&mut self.src, target, self.probe.as_ref(), region, frame)?;
        self.listed = listed;
        self.last_target = Some(target);
        Ok(roots)
    }

    fn frame_pending(&self) -> Option<bool> {
        self.src.change_pending()
    }

    fn live_frame(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.snapshot = None;
        self.last_target = None;
        let apps = atspi::target_apps(&mut self.src, target, self.probe.as_ref())?;
        if let [app] = apps.as_slice() {
            // 只在采集帧时消费变化。控制模式即使没有变化也要实时读取。
            self.src.changes(&app.bus);
        } else {
            self.src.stop_watching();
        }
        let (roots, listed) = atspi::walk_apps(&mut self.src, target, self.probe.as_ref(), region, frame, &apps);
        self.listed = listed;
        self.last_target = Some(target);
        Ok(roots)
    }

    fn observe(
        &mut self,
        target: TargetBinding,
        region: [f64; 4],
        frame: [u32; 2],
    ) -> Result<Option<std::borrow::Cow<'_, [AxNode]>>, String> {
        self.last_target = None;
        let previous = self.snapshot.take();
        // 只读观察已有独立授权和帧归属检查。注册表断开时发送空表而非复用旧控件；
        // 下一帧重新探测。实时查询及控制仍须成功读取目标。
        let Ok(apps) = atspi::target_apps(&mut self.src, target, self.probe.as_ref()) else {
            self.src.stop_watching();
            self.listed.clear();
            return Ok(Some(Vec::new().into()));
        };
        let [app] = apps.as_slice() else {
            self.src.stop_watching();
            return Ok(Some(
                atspi::walk_apps(&mut self.src, target, self.probe.as_ref(), region, frame, &apps)
                    .0
                    .into(),
            ));
        };
        // 先清事件标记，遍历过程中发生的变化留给下一帧。漏报最多复用两秒。
        let changes = self.src.changes(&app.bus);
        if let Some(mut snapshot) = previous.filter(|s| {
            s.target == target
                && s.app == *app
                && s.region == region
                && s.frame == frame
                && s.since.elapsed() < Duration::from_secs(2)
        }) {
            match changes {
                Changes::Clean => {
                    self.snapshot = Some(snapshot);
                    return Ok(None);
                }
                Changes::Objects(paths) => {
                    if snapshot.refresh(&mut self.src, paths).is_some() {
                        return Ok(Some(self.snapshot.insert(snapshot).roots.as_slice().into()));
                    }
                }
                Changes::Full => {}
            }
        }
        let since = Instant::now();
        let (roots, listed) = atspi::walk_apps(&mut self.src, target, self.probe.as_ref(), region, frame, &apps);
        if roots.is_empty() || listed.iter().any(|l| l.obj.bus != app.bus) {
            return Ok(Some(roots.into()));
        }
        let snapshot = self.snapshot.insert(Snapshot {
            target,
            app: app.clone(),
            region,
            frame,
            since,
            roots,
            objects: listed
                .into_iter()
                .map(|l| ObservedObject {
                    path: l.obj.path,
                    child_count: l.child_count,
                    parent: l.parent,
                })
                .collect(),
        });
        Ok(Some(snapshot.roots.as_slice().into()))
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        // An action may mutate the UI; never reuse its pre-action observation.
        self.snapshot = None;
        if self.last_target != Some(target) || self.probe.start_time(target.pid) != Some(target.start_time) {
            return Err("stale_target".into());
        }
        let rect = [element.x, element.y, element.w, element.h];
        let found = atspi::find(
            &self.listed,
            &element.role,
            element.title.as_ref(),
            element.label.as_ref(),
            rect,
        )
        .ok_or("stale_target")?
        .obj
        .clone();
        match action {
            AxAction::Press => self.src.do_action(&found, &PRESS_ACTIONS).map(|_| "ax-press"),
            AxAction::Focus => self.src.grab_focus(&found).map(|_| "ax-focus"),
            AxAction::Insert(text) => self.src.insert_text(&found, text).map(|_| "ax-insert"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atspi::tests::{Alive, FakeBus, obj};
    use freefall_client_core::privacy::element_table;
    use std::collections::HashMap;

    #[test]
    fn registry_loss_clears_observed_controls_but_never_allows_stale_actions() {
        let t = TargetBinding { pid: 10, start_time: 7 };
        let mut bus = FakeBus::fixture();
        bus.pids.remove(":1.7");
        let mut ax = AtspiAx::new(bus, Box::new(Alive(HashMap::from([(10, 7)]))));
        let (r, f) = ([100., 100., 400., 300.], [400, 300]);
        let first = ax.observe(t, r, f).unwrap().unwrap().into_owned();
        let button = element_table(&first, t, f)
            .0
            .into_iter()
            .find(|e| e.role == "button")
            .unwrap();
        ax.src.registry_down = true;
        assert!(ax.observe(t, r, f).unwrap().unwrap().is_empty());
        assert!(ax.snapshot.is_none());
        assert!(ax.live_frame(t, r, f).is_err());
        assert!(ax.tree(t, r, f).is_err());
        assert!(ax.act(t, &button, &AxAction::Press).is_err());
        assert!(ax.src.acted.is_empty());
        ax.src.registry_down = false;
        assert_eq!(ax.observe(t, r, f).unwrap().unwrap().as_ref(), first);
    }

    #[test]
    fn observation_cache_requires_same_owner_mapping_pixels_and_clean_events() {
        let t = TargetBinding { pid: 10, start_time: 7 };
        let mut bus = FakeBus::fixture();
        bus.pids.remove(":1.7");
        bus.pending = Changes::Clean;
        let mut ax = AtspiAx::new(bus, Box::new(Alive(HashMap::from([(10, 7)]))));
        let r = [100., 100., 400., 300.];
        let f = [400, 300];
        let first = ax.observe(t, r, f).unwrap().unwrap();
        let go = element_table(&first, t, f)
            .0
            .into_iter()
            .find(|e| e.role == "button")
            .unwrap();
        ax.src.info_reads.clear();
        assert!(ax.observe(t, r, f).unwrap().is_none());
        assert!(ax.src.info_reads.is_empty());
        assert!(ax.act(t, &go, &AxAction::Press).is_err());
        assert!(ax.observe(t, r, f).unwrap().is_some());
        assert!(ax.observe(t, r, [800, 600]).unwrap().is_some());
        assert_eq!(ax.frame_pending(), Some(false));
        ax.src.pending = Changes::Full;
        assert_eq!(ax.frame_pending(), Some(true));
        assert_eq!(ax.frame_pending(), Some(true));
        assert!(ax.observe(t, r, [800, 600]).unwrap().is_some());
        assert_eq!(ax.frame_pending(), Some(false));
        ax.snapshot.as_mut().unwrap().since -= Duration::from_secs(3);
        assert!(ax.observe(t, r, [800, 600]).unwrap().is_some());
        ax.src.info_reads.clear();
        ax.live_frame(t, r, [800, 600]).unwrap();
        assert!(!ax.src.info_reads.is_empty());
        ax.src.pending = Changes::Full;
        ax.src.info_reads.clear();
        ax.tree(t, r, f).unwrap();
        assert!(!ax.src.info_reads.is_empty());
        assert_eq!(ax.frame_pending(), Some(true), "单次查询不应消费变化通知");
        ax.live_frame(t, r, f).unwrap();
        assert_eq!(ax.frame_pending(), Some(false));
        ax.src.pids.clear();
        assert!(ax.observe(t, r, f).unwrap().unwrap().is_empty());
    }

    #[test]
    fn observation_refreshes_only_identified_nodes_without_extending_the_snapshot() {
        let t = TargetBinding { pid: 10, start_time: 7 };
        let mut bus = FakeBus::fixture();
        bus.pids.remove(":1.7");
        let go = obj(":1.5", "/go");
        let window = obj(":1.5", "/w");
        for (info, kids, _) in bus.nodes.values_mut() {
            info.child_count = Some(kids.len() as i32);
        }
        let mut ax = AtspiAx::new(bus, Box::new(Alive(HashMap::from([(10, 7)]))));
        let r = [100., 100., 400., 300.];
        let f = [400, 300];
        ax.observe(t, r, f).unwrap().unwrap();
        let since = ax.snapshot.as_ref().unwrap().since;
        ax.src.info_reads.clear();
        ax.src.text_reads.clear();
        ax.src.nodes.get_mut(&go).unwrap().0.name = "Continue".into();
        ax.src.nodes.get_mut(&window).unwrap().0.extents = Some([120, 130, 260, 150]);
        ax.src.pending = Changes::Objects(vec!["/go".into(), "/w".into()]);
        let updated = ax.observe(t, r, f).unwrap().unwrap();
        assert!(matches!(updated, std::borrow::Cow::Borrowed(_)));
        let updated = updated.into_owned();
        assert_eq!(ax.src.info_reads, [go.clone(), window.clone()]);
        assert!(ax.src.text_reads.is_empty());
        assert_eq!(ax.snapshot.as_ref().unwrap().since, since);
        assert_eq!(
            updated,
            atspi::read_tree(&mut ax.src, t, ax.probe.as_ref(), r, f).unwrap().0
        );
        assert!(ax.observe(t, r, f).unwrap().is_none());

        // 未知路径不能直接读取，必须从根开始，且密码子节点始终不可访问。
        ax.src.info_reads.clear();
        ax.src.pending = Changes::Objects(vec!["/pw/inner".into()]);
        assert_eq!(ax.observe(t, r, f).unwrap().unwrap(), updated);
        assert!(ax.src.info_reads.contains(&window));
        assert!(!ax.src.info_reads.contains(&obj(":1.5", "/pw/inner")));

        ax.src.info_reads.clear();
        ax.src.nodes.get_mut(&go).unwrap().0.role = atspi::ROLE_PASSWORD_TEXT;
        ax.src.pending = Changes::Objects(vec!["/go".into()]);
        let safe = ax.observe(t, r, f).unwrap().unwrap().into_owned();
        assert!(ax.src.info_reads.contains(&window));
        assert!(
            !element_table(&safe, t, f)
                .0
                .iter()
                .any(|e| e.title.as_deref() == Some("Continue"))
        );
        assert!(!ax.src.text_reads.contains(&go));

        // 只收到后代事件，或后代事件先到，都不能向受保护区域的子控件请求属性或正文。
        for paths in [vec!["/name".into()], vec!["/name".into(), "/w".into()]] {
            let role = ax.src.nodes[&window].0.role;
            ax.src.info_reads.clear();
            ax.src.text_reads.clear();
            ax.src.nodes.get_mut(&window).unwrap().0.role = atspi::ROLE_PASSWORD_TEXT;
            ax.src.pending = Changes::Objects(paths);
            let protected = ax.observe(t, r, f).unwrap().unwrap().into_owned();
            assert!(!ax.src.info_reads.contains(&obj(":1.5", "/name")));
            assert!(ax.src.text_reads.is_empty());
            assert!(element_table(&protected, t, f).0.is_empty());
            ax.src.nodes.get_mut(&window).unwrap().0.role = role;
            ax.src.pending = Changes::Full;
            ax.observe(t, r, f).unwrap().unwrap();
        }
    }

    #[test]
    fn acts_on_the_listed_object_and_refuses_stale_ones() {
        let target = TargetBinding { pid: 10, start_time: 7 };
        let mut ax = AtspiAx::new(FakeBus::fixture(), Box::new(Alive(HashMap::from([(10, 7)]))));
        let region = [100.0, 100.0, 400.0, 300.0];
        let roots = ax.tree(target, region, [400, 300]).unwrap();
        let (table, _) = element_table(&roots, target, [400, 300]);
        let go = table.iter().find(|e| e.title.as_deref() == Some("Go")).unwrap().clone();
        let name = table
            .iter()
            .find(|e| e.title.as_deref() == Some("Name"))
            .unwrap()
            .clone();
        assert_eq!(ax.act(target, &go, &AxAction::Press), Ok("ax-press"));
        assert_eq!(ax.act(target, &name, &AxAction::Focus), Ok("ax-focus"));
        assert_eq!(ax.act(target, &name, &AxAction::Insert("hi".into())), Ok("ax-insert"));
        assert_eq!(
            ax.src.acted,
            vec![
                ("press".into(), obj(":1.5", "/go")),
                ("focus".into(), obj(":1.5", "/name")),
                ("insert hi".into(), obj(":1.5", "/name"))
            ]
        );
        let mut moved = go.clone();
        moved.x += 5;
        assert_eq!(ax.act(target, &moved, &AxAction::Press), Err("stale_target".into()));
        let other = TargetBinding { pid: 20, start_time: 9 };
        assert_eq!(ax.act(other, &go, &AxAction::Press), Err("stale_target".into()));
        // A password field is never in the table, so it can not be typed into.
        let pw = AxElement {
            role: "field".into(),
            title: Some("Password".into()),
            x: 10,
            y: 40,
            w: 200,
            h: 24,
            ..Default::default()
        };
        assert_eq!(
            ax.act(target, &pw, &AxAction::Insert("x".into())),
            Err("stale_target".into())
        );
    }
}
