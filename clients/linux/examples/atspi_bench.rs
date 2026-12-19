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
    use freefall_linux::atspi::read_tree;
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
    let (region, frame) = ([0.0, 0.0, 1920.0, 1080.0], [1920, 1080]);
    let expected = read_tree(&mut src, target, &ProcProbe, region, frame).expect("预热读取失败");
    let (elements, _) = element_table(&expected.0, target, frame);
    assert!(
        elements.iter().any(|e| e.title.as_deref() == Some("Action 0")),
        "未读取到合成按钮"
    );
    assert!(
        elements.iter().any(|e| e.value.as_deref() == Some("value 0")),
        "未读取到合成文本"
    );
    assert!(!elements.iter().any(|e| e.value.as_deref() == Some("bench-secret")));
    let mut times = Vec::with_capacity(repeats);
    for _ in 0..repeats {
        let started = Instant::now();
        let current = read_tree(&mut src, target, &ProcProbe, region, frame).expect("读取失败");
        times.push(started.elapsed().as_secs_f64() * 1000.0);
        assert!(current == expected, "静态树内容或顺序变化");
    }

    let mut ax = AtspiAx::new(src, Box::new(ProcProbe));
    let mut observe = || ax.observe(target, region, frame).expect("观察失败");
    assert!(observe().as_ref() == Some(&expected.0));
    let mut hits = Vec::new();
    for _ in 0..repeats {
        let started = Instant::now();
        let current = observe();
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        if let Some(tree) = current {
            assert!(tree == expected.0);
        } else {
            hits.push(elapsed);
        }
    }
    // 合成窗口自行更新标签；在两秒缓存过期前必须收到变化。
    let started = Instant::now();
    std::fs::File::create_new(trigger).expect("无法通知合成窗口");
    loop {
        std::thread::sleep(Duration::from_millis(10));
        let changed = observe().is_some_and(|tree| {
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
    println!(
        "{}",
        serde_json::json!({
            "listed_nodes": expected.1.len(), "elements": elements.len(),
            "full": timings(times), "hits": timings(hits),
            "change_seen_ms": started.elapsed().as_secs_f64() * 1000.0,
        })
    );
}

#[cfg(not(target_os = "linux"))]
fn main() {}
