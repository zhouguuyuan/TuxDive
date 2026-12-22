//! 由 scripts/bench_atspi.sh 启动；只输出数量和延迟，不输出任何界面内容。

#[cfg(target_os = "linux")]
fn timings(mut samples: Vec<f64>) -> serde_json::Value {
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    if n == 0 {
        return serde_json::Value::Null;
    }
    serde_json::json!({
        "samples": n,
        "median_ms": (samples[(n - 1) / 2] + samples[n / 2]) / 2.0,
        "p95_ms": samples[(95 * n).div_ceil(100) - 1],
        "max_ms": samples[n - 1],
    })
}

#[cfg(target_os = "linux")]
fn main() {
    use std::time::{Duration, Instant};

    use freefall_client_core::backend::Accessibility;
    use freefall_client_core::privacy::{ProcessProbe, TargetBinding, element_table};
    use freefall_linux::atspi::{Source, read_tree};
    use freefall_linux::atspi_dbus::DbusSource;
    use freefall_linux::ax::AtspiAx;
    use freefall_linux::proc::ProcProbe;

    let mut args = std::env::args().skip(1);
    let pid: u32 = args.next().and_then(|s| s.parse().ok()).expect("需要合成窗口 PID");
    let repeats: usize = args
        .next()
        .and_then(|s| s.parse().ok())
        .filter(|n| (1..=100).contains(n))
        .expect("需要 1 至 100 次采样");
    let trigger = args.next().expect("需要合成窗口更新标记路径");
    let start_time = ProcProbe.start_time(pid).expect("合成窗口进程未运行");
    let target = TargetBinding { pid, start_time };
    let mut src = DbusSource::connect().expect("无障碍总线不可用");
    let slow_peer = args.next().map(|s| s.parse::<u32>().expect("无效的对照窗口 PID"));
    if let Some(peer) = slow_peer {
        assert!(
            src.app_pids().unwrap().iter().any(|(_, p)| *p == peer),
            "对照窗口未注册"
        );
    }
    let mut lookup = Vec::with_capacity(repeats);
    for _ in 0..repeats {
        let started = Instant::now();
        let names = src.app_names_for(Some(pid));
        lookup.push(started.elapsed().as_secs_f64() * 1000.0);
        assert!(matches!(names.as_slice(), [(p, _)] if *p == pid), "PID 筛选结果错误");
    }
    let all_names_ms = slow_peer.map(|peer| {
        let started = Instant::now();
        let names = src.app_names();
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        assert!(names.iter().any(|(p, _)| *p == pid));
        assert!(
            !names.iter().any(|(p, _)| *p == peer) && elapsed >= 1400.0,
            "未复现无关窗口超时"
        );
        assert!(
            lookup.iter().all(|&ms| ms < elapsed),
            "PID 筛选未避开无关窗口的超时延迟"
        );
        elapsed
    });
    let (region, frame) = ([0.0, 0.0, 1920.0, 1080.0], [1920, 1080]);
    let expected = read_tree(&mut src, target, &ProcProbe, region, frame).expect("预热读取失败");
    let (elements, _) = element_table(&expected.0, target, frame);
    assert!(
        elements.iter().any(|e| e.title.as_deref() == Some("Action 0")),
        "未读取到合成按钮"
    );
    if !elements.iter().any(|e| e.value.as_deref() == Some("value 0")) {
        // 只报告阶段计数，区分读树缺失与元素表过滤，不输出任何字段内容。
        let mut nodes: Vec<_> = expected.0.iter().collect();
        let (mut fields, mut values, mut found) = (0, 0, false);
        while let Some(node) = nodes.pop() {
            fields += usize::from(node.role == "field");
            values += usize::from(node.value.is_some());
            found |= node.value.as_deref() == Some("value 0");
            nodes.extend(&node.children);
        }
        let listed = elements.iter().filter(|e| e.role == "field").count();
        panic!("未读取到合成文本：树中字段 {fields}，带值 {values}，含预期值 {found}，表中字段 {listed}");
    }
    assert!(!elements.iter().any(|e| e.value.as_deref() == Some("bench-secret")));
    let mut times = Vec::with_capacity(repeats);
    for _ in 0..repeats {
        let started = Instant::now();
        let current = read_tree(&mut src, target, &ProcProbe, region, frame).expect("读取失败");
        times.push(started.elapsed().as_secs_f64() * 1000.0);
        assert!(current == expected, "静态树内容或顺序变化");
    }

    let mut ax = AtspiAx::new(src, Box::new(ProcProbe));
    assert!(ax.observe(target, region, frame).unwrap().as_deref() == Some(expected.0.as_slice()));
    let mut hits = Vec::new();
    for _ in 0..repeats {
        let started = Instant::now();
        let current = ax.observe(target, region, frame).expect("观察失败");
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        if let Some(tree) = current {
            assert!(tree == expected.0);
        } else {
            hits.push(elapsed);
        }
    }
    // 合成窗口自行更新标签；在两秒缓存过期前必须收到变化。
    let started = Instant::now();
    std::fs::File::create_new(&trigger).expect("无法通知合成窗口");
    loop {
        std::thread::sleep(Duration::from_millis(10));
        assert!(started.elapsed() < Duration::from_secs(1), "未收到提前刷新通知");
        if !ax.frame_pending().expect("合成窗口事件订阅失效") {
            continue;
        }
        let changed = ax.observe(target, region, frame).unwrap().is_some_and(|tree| {
            element_table(&tree, target, frame)
                .0
                .iter()
                .any(|e| e.title.as_deref() == Some("Updated"))
        });
        assert!(started.elapsed() < Duration::from_secs(1), "未及时读到合成窗口变化");
        if changed {
            break;
        }
    }
    let change_seen_ms = started.elapsed().as_secs_f64() * 1000.0;
    let frame_count = repeats.min(5);
    let (frame_updates, ax_elements_bytes, deltas) = frame_updates(ax, target, region, trigger.clone(), frame_count);
    let observer = AtspiAx::new(DbusSource::connect().expect("无障碍总线不可用"), Box::new(ProcProbe));
    let (changed_observe, changed_full, incremental) = changed_updates(
        observer,
        target,
        region,
        frame,
        &trigger,
        frame_count + 1,
        repeats.min(20),
    );
    println!(
        "{}",
        serde_json::json!({
            "pid_lookup": timings(lookup), "all_names_control_ms": all_names_ms,
            "listed_nodes": expected.1.len(), "elements": elements.len(),
            "full": timings(times), "hits": timings(hits),
            "change_seen_ms": change_seen_ms, "frame_updates_ms": frame_updates,
            "update": update_kind(), "incremental": incremental, "changed_observe": timings(changed_observe), "changed_full": timings(changed_full),
            "ax_elements_bytes": ax_elements_bytes, "ax_deltas": deltas,
        })
    );
}

#[cfg(target_os = "linux")]
fn update_kind() -> String {
    let kind = std::env::var("TUXDIVE_BENCH_UPDATE").unwrap_or_else(|_| "label".into());
    assert!(matches!(
        kind.as_str(),
        "label" | "text" | "state" | "children" | "reflow"
    ));
    kind
}

#[cfg(target_os = "linux")]
fn changed_updates(
    mut ax: freefall_linux::ax::AtspiAx<freefall_linux::atspi_dbus::DbusSource>,
    target: freefall_client_core::privacy::TargetBinding,
    region: [f64; 4],
    frame: [u32; 2],
    trigger: &str,
    first_revision: usize,
    count: usize,
) -> (Vec<f64>, Vec<f64>, usize) {
    use freefall_client_core::backend::Accessibility;
    use freefall_client_core::privacy::element_table;
    use freefall_linux::atspi::read_tree;
    use freefall_linux::proc::ProcProbe;
    use std::time::{Duration, Instant};

    let initial = ax
        .observe(target, region, frame)
        .expect("初始观察失败")
        .expect("初始观察未执行完整读取");
    let kind = update_kind();
    let initial_title = if kind == "label" {
        format!("Updated{}", first_revision - 1)
    } else {
        "Updated".into()
    };
    let initial_elements = element_table(&initial, target, frame).0;
    assert!(
        initial_elements
            .iter()
            .any(|e| e.title.as_deref() == Some(initial_title.as_str())),
        "观察者初始树未包含预期标签"
    );
    assert!(
        !initial_elements
            .iter()
            .any(|e| e.value.as_deref() == Some("bench-secret"))
    );

    // 确认改名真的触发了整列重排，而不只是收到了标签通知。
    let resize = kind == "label" && std::env::var("TUXDIVE_BENCH_RESIZE").as_deref() == Ok("1");
    let button_width = |rows: &[freefall_client_core::protocol::AxElement]| {
        rows.iter()
            .find(|e| e.title.as_deref() == Some("Action 1"))
            .map(|e| e.w)
    };
    let mut last_width = resize.then(|| button_width(&initial_elements).expect("整列重排基准需要至少两行可见按钮"));
    let mut observed_ms = Vec::with_capacity(count);
    let mut full_ms = Vec::with_capacity(count);
    for revision in first_revision..first_revision + count {
        let expected_title = format!("Updated{revision}");
        let marker = format!("{trigger}{revision}.painted");
        std::fs::File::create_new(format!("{trigger}{revision}")).expect("无法通知合成窗口");
        let deadline = Instant::now() + Duration::from_secs(1);
        while !std::path::Path::new(&marker).exists() || !ax.frame_pending().expect("合成窗口事件订阅失效") {
            assert!(
                Instant::now() < deadline,
                "等待更新超时：{revision}，已绘制={}，事件待处理={:?}",
                std::path::Path::new(&marker).exists(),
                ax.frame_pending()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        // 同一绘制版本交替先后次序，不把通知和布局时间算进读取时间。
        let mut trees = [Vec::new(), Vec::new()];
        for slot in [revision % 2, 1 - revision % 2] {
            let started = Instant::now();
            if slot == 0 {
                let observed = ax
                    .observe(target, region, frame)
                    .expect("变化观察失败")
                    .expect("未刷新变化树");
                observed_ms.push(started.elapsed().as_secs_f64() * 1000.0);
                trees[0] = observed.into_owned();
            } else {
                trees[1] = read_tree(&mut ax.src, target, &ProcProbe, region, frame)
                    .expect("变化后的独立完整读取失败")
                    .0;
                full_ms.push(started.elapsed().as_secs_f64() * 1000.0);
            }
        }
        assert!(trees[0] == trees[1], "变化观察与完整读取的整棵树不一致：{revision}");
        let elements = element_table(&trees[0], target, frame).0;
        let odd = revision % 2 == 1;
        let matches = match kind.as_str() {
            "text" => elements.iter().any(|e| e.value.as_deref() == Some(&expected_title)),
            "state" => elements
                .iter()
                .any(|e| e.title.as_deref() == Some(&initial_title) && e.enabled.unwrap_or(true) != odd),
            "children" | "reflow" => elements.iter().any(|e| e.title.as_deref() == Some("Extra")) == odd,
            _ => elements.iter().any(|e| e.title.as_deref() == Some(&expected_title)),
        };
        assert!(matches, "未读到预期变化：{revision}");
        if let Some(width) = &mut last_width {
            let current = button_width(&elements).expect("重排后第二行按钮消失");
            assert_ne!(*width, current, "第二行按钮宽度未变化：{revision}");
            *width = current;
        }
        assert!(!elements.iter().any(|e| e.value.as_deref() == Some("bench-secret")));
    }
    (observed_ms, full_ms, ax.incremental_reads())
}

/// 合成截图和内存接收端，使用真实 GTK 事件、任务循环、归属检查和元素表序列化。
#[cfg(target_os = "linux")]
fn frame_updates(
    ax: freefall_linux::ax::AtspiAx<freefall_linux::atspi_dbus::DbusSource>,
    target: freefall_client_core::privacy::TargetBinding,
    region: [f64; 4],
    trigger: String,
    count: usize,
) -> (Vec<f64>, Vec<usize>, usize) {
    use freefall_client_core::fakes::{self, FakeCapture};
    use freefall_client_core::privacy::{CaptureScope, WindowInfo};
    use freefall_client_core::protocol::{encode, ev};
    use freefall_client_core::runner::run_pending_task;
    use freefall_client_core::session::{Client, ClientConfig};
    use freefall_client_core::transport::{Incoming, Transport, mem_pair};
    use serde_json::{Value, json};
    use std::time::{Duration, Instant};

    let (mut backends, _) = fakes::backends(None);
    let mut capture = FakeCapture::new();
    capture.display.width_pt = region[2];
    capture.display.height_pt = region[3];
    capture.windows.push(WindowInfo {
        owner: target,
        rect: region,
        on_screen: true,
    });
    capture.owner = Some(target);
    backends.capture = Box::new(capture);
    backends.ax = Box::new(ax);
    backends.probe = Box::new(freefall_linux::proc::ProcProbe);
    let mut cfg = ClientConfig::new("bench");
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: target,
        name: "fixture".into(),
    };
    let (transport, mut peer) = mem_pair();
    let mut client = Client::new(cfg, transport, backends);
    let created = json!({"session":"s_1", "brain":"fixture", "capabilities":["ax.elements.delta"]});
    peer.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0., 1, &created))
        .unwrap();
    client.start(Duration::from_secs(1)).unwrap();
    assert!(client.capture_once().unwrap());
    client.send_text("bench").unwrap();
    let receiver = std::thread::spawn(move || {
        let mut times = Vec::new();
        let mut bytes = Vec::new();
        let mut store = freefall_lines::elements::ElementStore::default();
        let kind = update_kind();
        let mut deltas = 0;
        let mut offered = false;
        let mut started = Instant::now();
        for revision in 0..=count {
            let title = if revision == 0 {
                "Updated".to_owned()
            } else {
                format!("Updated{revision}")
            };
            loop {
                let timeout = Duration::from_secs(1).saturating_sub(started.elapsed());
                let msg = peer.recv(timeout).unwrap().expect("未在兜底刷新前收到更新表");
                let Incoming::Text(text) = msg else { continue };
                let msg: Value = serde_json::from_str(&text).unwrap();
                if msg["type"] == ev::SESSION_CREATE {
                    offered = msg["data"]["capabilities"]
                        .as_array()
                        .unwrap()
                        .contains(&json!("ax.elements.delta"));
                }
                if msg["type"] == ev::AX_ELEMENTS {
                    assert!(offered);
                    let data = msg["data"].as_object().unwrap();
                    store.receive(data).expect("Brain 拒绝元素表");
                    deltas += usize::from(data.contains_key("changes"));
                    let table = store.latest.as_ref().unwrap();
                    assert!(
                        !table
                            .elements
                            .iter()
                            .any(|(_, row)| row.get("value").and_then(Value::as_str) == Some("bench-secret"))
                    );
                    let rows = &table.elements;
                    let has_title = |name: &str| {
                        rows.iter()
                            .any(|(_, row)| row.get("title").and_then(Value::as_str) == Some(name))
                    };
                    let odd = revision % 2 == 1;
                    let received = match kind.as_str() {
                        _ if revision == 0 => has_title("Updated"),
                        "text" => rows
                            .iter()
                            .any(|(_, row)| row.get("value").and_then(Value::as_str) == Some(&title)),
                        "state" => rows.iter().any(|(_, row)| {
                            row.get("title").and_then(Value::as_str) == Some("Updated")
                                && row.get("enabled").and_then(Value::as_bool).unwrap_or(true) != odd
                        }),
                        "children" | "reflow" => has_title("Updated") && has_title("Extra") == odd,
                        _ => has_title(&title),
                    };
                    if received {
                        bytes.push(text.len());
                        break;
                    }
                }
            }
            if revision > 0 {
                times.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            if revision < count {
                started = Instant::now();
                std::fs::File::create_new(format!("{trigger}{}", revision + 1)).unwrap();
            }
        }
        let done = json!({"task_id":1, "state":"done", "title":"bench"});
        peer.send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1., 2, &done))
            .unwrap();
        (times, bytes, deltas)
    });
    let outcome = run_pending_task(&mut client, Duration::from_secs(7), |_| {});
    let result = receiver.join().unwrap();
    outcome.unwrap();
    result
}

#[cfg(not(target_os = "linux"))]
fn main() {}
