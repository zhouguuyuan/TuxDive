//! The core's `Accessibility` over AT-SPI: read the bound target's tree, and
//! act on its elements without the pointer (Action, Component.GrabFocus,
//! EditableText). Generic over the D-Bus seam so it is tested on any OS.

use freefall_client_core::backend::{Accessibility, AxAction};
use freefall_client_core::plan::Mapping;
use freefall_client_core::privacy::{AxNode, ProcessProbe, TargetBinding};
use freefall_client_core::protocol::AxElement;

use crate::atspi::{self, Change, Changes, Listed, PRESS_ACTIONS, Source};

use std::time::{Duration, Instant};

struct Snapshot {
    target: TargetBinding,
    app: atspi::ObjRef,
    mapping: Mapping,
    since: Instant,
    roots: Vec<AxNode>,
    // 与树的先序遍历一一对应；不保留第二份控件内容或可执行对象表。
    objects: Vec<ObservedObject>,
    visited: usize, // 包含隐藏和受保护节点，不能只按可见对象计费。
}

struct ObservedObject {
    path: String,
    child_count: Option<i32>,
    parent: Option<usize>,
}

impl From<Listed> for ObservedObject {
    fn from(l: Listed) -> Self {
        Self {
            path: l.obj.path,
            child_count: l.child_count,
            parent: l.parent,
        }
    }
}

impl Snapshot {
    fn unique(&self, path: &str) -> Option<usize> {
        let mut hits = self.objects.iter().enumerate().filter(|(_, o)| o.path == path);
        let (index, _) = hits.next()?;
        (index != 0 && hits.next().is_none()).then_some(index)
    }

    fn object(&self, index: usize) -> atspi::ObjRef {
        atspi::ObjRef {
            bus: self.app.bus.clone(),
            path: self.objects[index].path.clone(),
        }
    }

    // 先确认从根到容器的每条边仍存在。信号中提到的新对象绝不直接作为查询目标。
    fn branch(&mut self, src: &mut dyn Source, paths: &mut Vec<(String, Change)>, index: usize) -> Option<()> {
        if self.visited >= atspi::MAX_NODES {
            return None;
        }
        let mut chain = vec![index];
        while let Some(parent) = self.objects[*chain.last()?].parent {
            chain.push(parent);
        }
        let depth = chain.len() - 1;
        if depth >= atspi::MAX_DEPTH {
            return None;
        }
        // 只对上次可见的祖先并发读取状态和角色；子列表仍须沿实时父链逐层核验。
        chain.reverse();
        let lineage: Vec<_> = chain.iter().map(|&i| self.object(i)).collect();
        if !lineage[..depth]
            .chunks(atspi::BATCH)
            .all(|batch| src.ancestors_readable(batch))
        {
            return None;
        }
        for (edge, &parent) in lineage.windows(2).zip(&chain) {
            let children = src.children(&edge[0]).ok()?;
            if children.iter().filter(|c| **c == edge[1]).count() != 1
                || self.objects[parent].child_count != i32::try_from(children.len()).ok()
            {
                return None;
            }
        }
        // 先序表中的后代连续，且父索引不小于子树根。保守地只退还实际列出的节点预算。
        let end = index
            + 1
            + self.objects[index + 1..]
                .iter()
                .take_while(|o| o.parent.is_some_and(|p| p >= index))
                .count();
        let retained = self.visited.checked_sub(end - index)?;
        // GTK 常同时通知容器及其多级祖先的布局变化。复用刚核验的父链，合为一批。
        let mut positions = Vec::new();
        let mut batch = Vec::new();
        for (i, obj) in chain.into_iter().zip(lineage).skip(1) {
            if i == index {
                batch.push(obj);
            } else if let Some(pos) = paths
                .iter()
                .position(|(p, scope)| matches!(scope, Change::Bounds | Change::Object) && *p == obj.path)
            {
                self.unique(&obj.path)?;
                paths.swap_remove(pos);
                positions.push(i);
                batch.push(obj);
            }
        }
        let mut results = src.read_for_walk(&batch, atspi::Expansion::Branch);
        let (info, value) = results.pop()??;
        self.apply(&positions, results)?;
        let mut seen = std::collections::HashSet::with_capacity(self.objects.len());
        if self
            .objects
            .iter()
            .any(|o| !seen.insert(std::borrow::Cow::Borrowed(o.path.as_str())))
        {
            return None;
        }
        for old in &self.objects[index + 1..end] {
            seen.remove(old.path.as_str());
        }
        let (node, listed) = atspi::walk_branch(
            src,
            self.target,
            self.mapping,
            (batch.last()?, info, value),
            depth,
            retained,
            seen,
        )?;
        let mut offset = index;
        let previous = preorder_node(&mut self.roots, &mut offset)?;
        if previous.role != node.role || previous.dialog != node.dialog {
            return None;
        }
        // 增删时子控件也会发出属性和可见性通知。只消去确实被这次替换覆盖的路径。
        paths.retain(|(path, _)| {
            !self.objects[index..end].iter().any(|o| o.path == *path) && !listed.iter().any(|l| l.obj.path == *path)
        });
        *previous = node;
        let new_end = index + listed.len();
        self.visited = retained + listed.len();
        for item in &mut self.objects[end..] {
            if let Some(parent) = &mut item.parent
                && *parent >= end
            {
                *parent = *parent - end + new_end;
            }
        }
        let parent = self.objects[index].parent;
        self.objects.splice(
            index..end,
            listed.into_iter().map(|l| {
                let mut item = ObservedObject::from(l);
                item.parent = item.parent.map(|p| p + index).or(parent);
                item
            }),
        );
        Some(())
    }

    fn refresh(&mut self, src: &mut dyn Source, mut paths: Vec<(String, Change)>, cache_changed: bool) -> Option<()> {
        let mut branches = paths.iter().filter(|(_, scope)| *scope == Change::Branch);
        if let Some((path, _)) = branches.next() {
            if branches.next().is_some() {
                return None;
            }
            let index = self.unique(path)?;
            self.branch(src, &mut paths, index)?;
            if paths.is_empty() {
                return Some(());
            }
        } else if cache_changed {
            return None;
        }
        // 只允许上一轮确实可见、且在同一连接上唯一出现的对象。未知路径不可直接查询。
        let mut dirty = Vec::with_capacity(paths.len());
        let mut positions = Vec::with_capacity(paths.len());
        for (path, scope) in paths {
            let index = self.unique(&path)?;
            let object = &self.objects[index];
            if scope == Change::Member
                || object.child_count.is_none()
                || (scope == Change::Leaf && object.child_count != Some(0))
            {
                return None;
            }
            positions.push(index);
            dirty.push(atspi::ObjRef {
                bus: self.app.bus.clone(),
                path,
            });
        }
        // 每批重新核验祖先，不沿用上一批的可见性。任一批失败，observe 会丢弃整个快照。
        for (indices, batch) in positions.chunks(atspi::BATCH).zip(dirty.chunks(atspi::BATCH)) {
            let mut ancestors = Vec::new();
            for &index in indices {
                let mut parent = self.objects[index].parent;
                while let Some(i) = parent {
                    if ancestors.contains(&i) {
                        break;
                    }
                    ancestors.push(i);
                    parent = self.objects[i].parent;
                }
            }
            let guards: Vec<_> = ancestors.into_iter().map(|i| self.object(i)).collect();
            self.apply(indices, src.read_changes(&guards, batch)?)?;
        }
        Some(())
    }

    fn apply(&mut self, positions: &[usize], results: Vec<Option<atspi::NodeRead>>) -> Option<()> {
        if results.len() != positions.len() {
            return None;
        }
        for (mut index, result) in positions.iter().copied().zip(results) {
            let (info, value) = result?;
            if info.child_count.is_none()
                || info.child_count != self.objects[index].child_count
                || (info.needs_text(false) && value.is_none())
            {
                return None;
            }
            let mut node = info.into_node(value, false, self.target, self.mapping.region, self.mapping.frame)?;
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
    incremental_reads: usize,
    pub src: S,
    probe: Box<dyn ProcessProbe>,
    /// Objects behind the last tree read (the session re-reads right before acting).
    listed: Vec<Listed>,
    last_target: Option<TargetBinding>,
}

impl<S: Source> AtspiAx<S> {
    /// 仅计入完整通过核验并返回给观察者的局部刷新，不含静态命中。
    pub fn incremental_reads(&self) -> usize {
        self.incremental_reads
    }

    pub fn new(src: S, probe: Box<dyn ProcessProbe>) -> Self {
        AtspiAx {
            snapshot: None,
            incremental_reads: 0,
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

    fn frame_wake(&self) -> Option<&freefall_client_core::transport::FrameWake> {
        self.src.change_wake()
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
        let (roots, listed, _) = atspi::walk_apps(&mut self.src, target, self.probe.as_ref(), region, frame, &apps);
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
                && s.mapping == (Mapping { region, frame })
                && s.since.elapsed() < Duration::from_secs(2)
        }) {
            let refreshed = match changes {
                Changes::Clean => {
                    self.snapshot = Some(snapshot);
                    return Ok(None);
                }
                Changes::Local { paths, cache_changed } => snapshot.refresh(&mut self.src, paths, cache_changed),
                Changes::Full => None,
            };
            if refreshed.is_some() {
                self.incremental_reads += 1;
                return Ok(Some(self.snapshot.insert(snapshot).roots.as_slice().into()));
            }
        }
        let since = Instant::now();
        let (roots, listed, visited) =
            atspi::walk_apps(&mut self.src, target, self.probe.as_ref(), region, frame, &apps);
        if roots.is_empty() || listed.iter().any(|l| l.obj.bus != app.bus) {
            return Ok(Some(roots.into()));
        }
        let snapshot = self.snapshot.insert(Snapshot {
            target,
            app: app.clone(),
            mapping: Mapping { region, frame },
            since,
            visited,
            roots,
            objects: listed.into_iter().map(ObservedObject::from).collect(),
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

    fn objects(paths: Vec<String>) -> Changes {
        Changes::Local {
            paths: paths.into_iter().map(|p| (p, Change::Object)).collect(),
            cache_changed: false,
        }
    }

    const TARGET: TargetBinding = TargetBinding { pid: 10, start_time: 7 };
    const REGION: [f64; 4] = [100., 100., 400., 300.];
    const FRAME: [u32; 2] = [400, 300];

    fn local(paths: &[(&str, Change)]) -> Changes {
        Changes::Local {
            paths: paths.iter().map(|(p, c)| (p.to_string(), *c)).collect(),
            cache_changed: paths.iter().any(|(_, c)| *c == Change::Branch),
        }
    }

    fn node(path: &str) -> atspi::ObjRef {
        obj(":1.5", path)
    }

    fn form() -> AtspiAx<FakeBus> {
        let mut bus = FakeBus::fixture();
        bus.pids.remove(":1.7");
        bus.nodes.get_mut(&node("/w")).unwrap().1 = vec![node("/panel"), node("/tail"), node("/pw"), node("/hidden")];
        bus.add(node("/panel"), "panel", 39, "", [0; 4], vec![], None);
        bus.add(node("/row"), "panel", 39, "", [0; 4], vec![node("/name")], None);
        bus.add(node("/tail"), "panel", 39, "", [0; 4], vec![node("/go")], None);
        for (info, kids, _) in bus.nodes.values_mut() {
            info.child_count = Some(kids.len() as i32);
        }
        let mut ax = AtspiAx::new(bus, Box::new(Alive(HashMap::from([(10, 7)]))));
        ax.observe(TARGET, REGION, FRAME).unwrap().unwrap();
        ax.src.info_reads.clear();
        ax.src.text_reads.clear();
        ax
    }

    fn edit_panel(ax: &mut AtspiAx<FakeBus>, children: Vec<atspi::ObjRef>) {
        let (info, kids, _) = ax.src.nodes.get_mut(&node("/panel")).unwrap();
        info.child_count = Some(children.len() as i32);
        *kids = children;
        ax.src.pending = local(&[("/panel", Change::Branch)]);
    }

    #[test]
    fn nested_insert_edit_remove_and_shifted_sibling_match_full_reads() {
        let mut ax = form();
        let since = ax.snapshot.as_ref().unwrap().since;
        let visited = ax.snapshot.as_ref().unwrap().visited;
        for insert in [true, false] {
            edit_panel(&mut ax, if insert { vec![node("/row")] } else { vec![] });
            ax.src.nodes.get_mut(&node("/w")).unwrap().0.extents = Some([100, 100, 300 + i32::from(insert), 250]);
            ax.src.pending = local(&[
                ("/row", Change::Member),
                ("/panel", Change::Branch),
                ("/w", Change::Object),
            ]);
            let tree = ax.observe(TARGET, REGION, FRAME).unwrap().unwrap().into_owned();
            assert!(!ax.src.info_reads.contains(&node("/tail")));
            assert!(!ax.src.info_reads.contains(&node("/go")));
            assert_eq!(ax.src.text_reads.len(), usize::from(insert));
            let snap = ax.snapshot.as_ref().unwrap();
            assert_eq!(snap.visited, visited + 2 * usize::from(insert));
            assert_eq!(snap.since, since);
            let (full, listed) = atspi::read_tree(&mut ax.src, TARGET, ax.probe.as_ref(), REGION, FRAME).unwrap();
            assert_eq!(tree, full);
            assert_eq!(snap.objects.len(), listed.len());
            for (o, l) in snap.objects.iter().zip(listed) {
                assert_eq!(
                    (&o.path, o.parent, o.child_count),
                    (&l.obj.path, l.parent, l.child_count)
                );
            }
            ax.src.info_reads.clear();
            ax.src.text_reads.clear();
            let go = &mut ax.src.nodes.get_mut(&node("/go")).unwrap().0;
            go.states[0] ^= (1 << atspi::state::ENABLED) | (1 << atspi::state::SENSITIVE);
            ax.src.pending = if insert {
                ax.src.nodes.get_mut(&node("/name")).unwrap().2 = Some("New".into());
                local(&[("/name", Change::Leaf), ("/go", Change::Leaf)])
            } else {
                local(&[("/go", Change::Leaf)])
            };
            let updated = ax.observe(TARGET, REGION, FRAME).unwrap().unwrap().into_owned();
            assert_eq!(ax.src.info_reads.len(), 1 + usize::from(insert));
            assert_eq!(
                updated,
                atspi::read_tree(&mut ax.src, TARGET, ax.probe.as_ref(), REGION, FRAME)
                    .unwrap()
                    .0
            );
            ax.src.info_reads.clear();
            ax.src.text_reads.clear();
            assert!(ax.observe(TARGET, REGION, FRAME).unwrap().is_none());
        }
        assert_eq!(ax.incremental_reads(), 4);
    }

    #[test]
    fn layout_changes_share_the_branch_guard_batch_but_not_unrelated_siblings() {
        let mut ax = form();
        edit_panel(&mut ax, vec![node("/row")]);
        ax.src.pending = local(&[("/w", Change::Object), ("/panel", Change::Branch)]);
        ax.observe(TARGET, REGION, FRAME).unwrap().unwrap();
        let root = node("/org/a11y/atspi/accessible/root");
        assert_eq!(ax.src.guard_batches, [vec![root.clone(), node("/w")]]);
        assert_eq!(
            ax.src.info_reads,
            [node("/w"), node("/panel"), node("/row"), node("/name")]
        );

        ax.src.guard_batches.clear();
        edit_panel(&mut ax, vec![]);
        ax.src.nodes.get_mut(&node("/go")).unwrap().0.name = "Refresh".into();
        ax.src.pending = local(&[
            ("/panel", Change::Branch),
            ("/w", Change::Object),
            ("/go", Change::Object),
        ]);
        let updated = ax.observe(TARGET, REGION, FRAME).unwrap().unwrap().into_owned();
        assert_eq!(ax.src.guard_batches.len(), 2);
        assert!(ax.src.guard_batches[1].contains(&node("/tail")));
        assert_eq!(
            updated,
            atspi::read_tree(&mut ax.src, TARGET, ax.probe.as_ref(), REGION, FRAME)
                .unwrap()
                .0
        );
        assert_eq!(ax.incremental_reads(), 2);
    }

    #[test]
    fn wide_layout_rechecks_each_batch_and_discards_a_partial_patch() {
        let mut ax = form();
        let buttons: Vec<_> = (0..=2 * atspi::BATCH).map(|i| node(&format!("/button{i}"))).collect();
        for button in &buttons {
            ax.src
                .add(button.clone(), "push button", 43, "Button", [0; 4], vec![], None);
            ax.src.nodes.get_mut(button).unwrap().0.child_count = Some(0);
        }
        edit_panel(&mut ax, buttons.clone());
        ax.src.pending = Changes::Full;
        ax.observe(TARGET, REGION, FRAME).unwrap().unwrap();
        let since = ax.snapshot.as_ref().unwrap().since;
        let layout = || Changes::Local {
            paths: buttons.iter().map(|o| (o.path.clone(), Change::Bounds)).collect(),
            cache_changed: false,
        };
        ax.src.info_reads.clear();
        for (i, button) in buttons.iter().enumerate() {
            ax.src.nodes.get_mut(button).unwrap().0.extents = Some([110, 110 + i as i32, 160, 20]);
        }
        ax.src.pending = layout();
        let tree = ax.observe(TARGET, REGION, FRAME).unwrap().unwrap().into_owned();
        assert_eq!(ax.src.info_reads, buttons);
        assert_eq!(ax.src.guard_batches.len(), 3);
        assert!(ax.src.guard_batches.iter().all(|batch| batch.contains(&node("/panel"))));
        assert_eq!(ax.snapshot.as_ref().unwrap().since, since);
        assert_eq!(
            tree,
            atspi::read_tree(&mut ax.src, TARGET, ax.probe.as_ref(), REGION, FRAME)
                .unwrap()
                .0
        );

        // 最后一批失效，必须回到根读取。未发通知的另一分支也应出现在新结果中。
        ax.src.nodes.get_mut(&node("/go")).unwrap().0.name = "Changed".into();
        ax.src.nodes.get_mut(buttons.last().unwrap()).unwrap().0.states.clear();
        ax.src.pending = layout();
        let tree = ax.observe(TARGET, REGION, FRAME).unwrap().unwrap().into_owned();
        assert_eq!(ax.incremental_reads(), 1);
        assert_eq!(
            tree,
            atspi::read_tree(&mut ax.src, TARGET, ax.probe.as_ref(), REGION, FRAME)
                .unwrap()
                .0
        );
    }

    #[test]
    fn unsafe_or_incomplete_changes_discard_the_whole_patch() {
        for children in [
            vec![node("/pw")],
            vec![node("/row"), node("/row")],
            vec![obj(":1.9", "/b")],
            vec![node("/missing")],
        ] {
            let mut ax = form();
            edit_panel(&mut ax, children);
            ax.observe(TARGET, REGION, FRAME).unwrap().unwrap();
            assert_eq!(ax.incremental_reads(), 0);
            assert!(ax.src.info_reads.contains(&node("/tail")));
            assert!(!ax.src.info_reads.contains(&node("/pw/inner")));
            assert!(!ax.src.info_reads.contains(&obj(":1.9", "/b")));
            assert!(!ax.src.text_reads.contains(&node("/pw")));
        }
        for changes in [
            local(&[("/tail", Change::Leaf)]),
            local(&[("/go", Change::Member)]),
            local(&[("/panel", Change::Branch), ("/tail", Change::Branch)]),
            local(&[("/panel", Change::Branch), ("/pw/inner", Change::Member)]),
            Changes::Local {
                paths: vec![],
                cache_changed: true,
            },
        ] {
            let mut ax = form();
            edit_panel(&mut ax, vec![node("/row")]);
            ax.src.pending = changes;
            let tree = ax.observe(TARGET, REGION, FRAME).unwrap().unwrap().into_owned();
            assert_eq!(ax.incremental_reads(), 0);
            assert!(ax.src.info_reads.contains(&node("/tail")));
            assert!(!ax.src.info_reads.contains(&node("/pw/inner")));
            assert_eq!(
                tree,
                atspi::read_tree(&mut ax.src, TARGET, ax.probe.as_ref(), REGION, FRAME)
                    .unwrap()
                    .0
            );
        }
    }

    #[test]
    fn branch_checks_the_batched_list_without_retrying_a_failed_or_inconsistent_read() {
        for list in [Err("gone".into()), Ok(vec![]), Ok(vec![obj(":1.9", "/b")])] {
            let mut ax = form();
            // 若丢弃已收到的结果重查，FakeBus 会返回正常的 /row 并错误地接受补丁。
            edit_panel(&mut ax, vec![node("/row")]);
            ax.src.nodes.get_mut(&node("/panel")).unwrap().0.children = Some(list);
            ax.observe(TARGET, REGION, FRAME).unwrap().unwrap();
            assert_eq!(ax.incremental_reads(), 0);
            assert!(ax.src.info_reads.contains(&node("/tail")));
            assert!(!ax.src.info_reads.contains(&node("/row")));
            assert!(!ax.src.info_reads.contains(&obj(":1.9", "/b")));
        }
    }

    #[test]
    fn branch_requires_live_ancestry_and_room_for_the_entire_tree() {
        for protected in [true, false] {
            let mut ax = form();
            edit_panel(&mut ax, vec![node("/row")]);
            let (window, kids, _) = ax.src.nodes.get_mut(&node("/w")).unwrap();
            if protected {
                window.role = atspi::ROLE_PASSWORD_TEXT;
            } else {
                kids[0] = node("/pw");
            }
            ax.observe(TARGET, REGION, FRAME).unwrap().unwrap();
            assert_eq!(ax.incremental_reads(), 0);
            assert!(!ax.src.info_reads.contains(&node("/panel")));
            assert!(ax.src.text_reads.is_empty());
        }
        let mut ax = form();
        ax.snapshot.as_mut().unwrap().visited = atspi::MAX_NODES - 1;
        edit_panel(&mut ax, vec![node("/row")]);
        ax.observe(TARGET, REGION, FRAME).unwrap().unwrap();
        assert_eq!(ax.incremental_reads(), 0);
        assert!(ax.src.info_reads.contains(&node("/tail")));
    }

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
        ax.src.pending = objects(vec!["/go".into(), "/w".into()]);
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
        ax.src.pending = objects(vec!["/pw/inner".into()]);
        assert_eq!(ax.observe(t, r, f).unwrap().unwrap(), updated);
        assert!(ax.src.info_reads.contains(&window));
        assert!(!ax.src.info_reads.contains(&obj(":1.5", "/pw/inner")));

        ax.src.info_reads.clear();
        ax.src.nodes.get_mut(&go).unwrap().0.role = atspi::ROLE_PASSWORD_TEXT;
        ax.src.pending = objects(vec!["/go".into()]);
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
            ax.src.pending = objects(paths);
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
