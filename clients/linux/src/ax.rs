//! The core's `Accessibility` over AT-SPI: read the bound target's tree, and
//! act on its elements without the pointer (Action, Component.GrabFocus,
//! EditableText). Generic over the D-Bus seam so it is tested on any OS.

use freefall_client_core::backend::{Accessibility, AxAction};
use freefall_client_core::privacy::{AxNode, ProcessProbe, TargetBinding};
use freefall_client_core::protocol::AxElement;

use crate::atspi::{self, Listed, PRESS_ACTIONS, Source};

use std::time::{Duration, Instant};

struct Snapshot {
    target: TargetBinding,
    app: atspi::ObjRef,
    region: [f64; 4],
    frame: [u32; 2],
    since: Instant,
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
            self.src.unchanged(&app.bus);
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
    ) -> Result<Option<Vec<AxNode>>, String> {
        self.last_target = None;
        let apps = atspi::target_apps(&mut self.src, target, self.probe.as_ref())?;
        let [app] = apps.as_slice() else {
            self.src.stop_watching();
            self.snapshot = None;
            return Ok(Some(
                atspi::walk_apps(&mut self.src, target, self.probe.as_ref(), region, frame, &apps).0,
            ));
        };
        // 先清事件标记，遍历过程中发生的变化留给下一帧。漏报最多复用两秒。
        if self.src.unchanged(&app.bus)
            && self.snapshot.as_ref().is_some_and(|s| {
                s.target == target
                    && s.app == *app
                    && s.region == region
                    && s.frame == frame
                    && s.since.elapsed() < Duration::from_secs(2)
            })
        {
            return Ok(None);
        }
        let since = Instant::now();
        let (roots, listed) = atspi::walk_apps(&mut self.src, target, self.probe.as_ref(), region, frame, &apps);
        self.snapshot = (!roots.is_empty() && listed.iter().all(|l| l.obj.bus == app.bus)).then(|| Snapshot {
            target,
            app: app.clone(),
            region,
            frame,
            since,
        });
        Ok(Some(roots))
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
    fn observation_cache_requires_same_owner_mapping_pixels_and_clean_events() {
        let t = TargetBinding { pid: 10, start_time: 7 };
        let mut bus = FakeBus::fixture();
        bus.pids.remove(":1.7");
        bus.clean = true;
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
        ax.src.clean = false;
        assert_eq!(ax.frame_pending(), Some(true));
        assert_eq!(ax.frame_pending(), Some(true));
        assert!(ax.observe(t, r, [800, 600]).unwrap().is_some());
        assert_eq!(ax.frame_pending(), Some(false));
        ax.snapshot.as_mut().unwrap().since -= Duration::from_secs(3);
        assert!(ax.observe(t, r, [800, 600]).unwrap().is_some());
        ax.src.info_reads.clear();
        ax.live_frame(t, r, [800, 600]).unwrap();
        assert!(!ax.src.info_reads.is_empty());
        ax.src.clean = false;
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
