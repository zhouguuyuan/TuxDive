//! The command line both client binaries share.
//!
//! ```text
//! freefall-windows --fake [--brain ws://127.0.0.1:8765/v1/session] [--text "..."]
//!                  [--mode dry-run|background|drive] [--private NAME] [--seconds N]
//! ```
//!
//! Dry-run is the default. `--fake` uses the fake backends (fixture frame,
//! scripted accessibility tree, input recorder): nothing on this machine is
//! captured or touched. Without `--fake` the OS backends are used once they
//! exist. A headless client denies every confirmation.

use std::time::{Duration, Instant};

use crate::backend::Backends;
use crate::consent;
use crate::disclosure;
use crate::fakes;
use crate::owner;
use crate::privacy::{CaptureScope, TargetBinding, private_display};
use crate::protocol::{BrainEvent, DEFAULT_BRAIN_URL, Mode};
use crate::session::{ANOTHER_FREEFALL, Client, ClientConfig, UserMonitor};
use crate::transport::{Transport, WsTransport};

#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub brain: String,
    pub text: Option<String>,
    pub mode: Mode,
    pub private: Option<String>,
    pub fake: bool,
    pub seconds: u64,
    /// Accept the recipients the run names without being asked (real runs
    /// ask in the terminal before the first frame).
    pub yes: bool,
}

pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args {
        brain: DEFAULT_BRAIN_URL.into(),
        text: None,
        mode: Mode::DryRun,
        private: None,
        fake: false,
        seconds: 30,
        yes: false,
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--brain" => a.brain = value()?,
            "--text" => a.text = Some(value()?),
            "--mode" => a.mode = Mode::parse(&value()?).ok_or("mode is dry-run, background, guide or drive")?,
            "--private" => a.private = Some(value()?),
            "--seconds" => a.seconds = value()?.parse().map_err(|_| "seconds must be a number")?,
            "--fake" => a.fake = true,
            "--yes" => a.yes = true,
            "--help" | "-h" => return Err(USAGE.into()),
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    // TODO(drive): drive stays refused until (1) a consent flow exists and
    // (2) the drive fixes from the #55 review have run on a real Windows
    // desktop: held keys left out of the modifier guard and released on Esc
    // twice, takeover, a cut-short SendInput and exit (plan::Held,
    // Input::release_all, Client's Drop); takeover firing while a batch runs
    // (Client::poll_user before every command); drive points and keys
    // refused outside the target in Private mode (keys::require_on_target).
    // All are built and tested with fakes; none has run on Windows yet.
    if a.mode == Mode::Drive {
        return Err("drive mode needs the app's consent flow, which this headless client does not have".into());
    }
    // Background acts only on a bound app, and only --private binds one: a full
    // screen session would answer every acting line with no_target_app (#1155).
    if a.mode == Mode::Background && a.private.is_none() {
        return Err("background mode acts on one app: add --private APP, for example --private notepad".into());
    }
    if a.text.as_ref().is_some_and(|text| text.trim().is_empty()) {
        return Err("--text needs a non-empty request".into());
    }
    Ok(a)
}

pub const USAGE: &str = "usage: --fake [--brain URL] [--text TEXT] [--mode dry-run|background|guide] [--private NAME] [--seconds N] [--yes]";

/// The fake app instance `--private` binds to in fake runs.
pub const FAKE_TARGET: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};
const TASK_TIMEOUT: &str = "timed out before the task ended";
/// Brain errors that refuse the request itself: the model has no key, or a
/// scripted demo model was asked to act outside dry-run.
const REFUSED_REQUEST: [&str; 2] = ["missing_key", "dry_run_only"];
/// What a run without `--text` prints: it captured nothing.
pub const NO_SCREEN_SENT: &str = "connected, no screen sent (no --text: connection check only)";
/// Printed for a brain this launch did not start: it holds no token we
/// gave it, so it cannot prove what it is.
pub const NOT_VERIFIED: &str = "brain not verified: this launch did not start the brain";

/// The binaries' exit code for a run: 0 when the task finished (or there was
/// no task, only a connection check), 3 when another Freefall's brain refused
/// the run, 1 with the reason on stderr otherwise.
/// Lines already went to stdout, so a failed task still shows its results.
pub fn exit_code(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            if e.starts_with(ANOTHER_FREEFALL) {
                ANOTHER_FREEFALL_EXIT
            } else {
                1
            }
        }
    }
}

/// The exit code when another Freefall's brain refused this run: the Start
/// menu entry tells the user to close that Freefall instead of starting a
/// second brain that cannot get the port.
pub const ANOTHER_FREEFALL_EXIT: i32 = 3;

pub fn main(client_name: &str, real: fn() -> Result<Backends, String>) -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = match parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let backends = if a.fake {
        fakes::backends(a.private.as_ref().map(|_| FAKE_TARGET)).0
    } else {
        match real() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        }
    };
    let mut hooks = RunHooks::fake();
    if !a.fake {
        hooks.consent = Some(consent::Gate::terminal(a.yes));
    }
    exit_code(run_with_output(client_name, &a, backends, hooks, |line| {
        println!("{line}")
    }))
}

/// What an OS binary adds to [`run`]: the real Private-mode target and the
/// user-input monitor (low-level hooks on Windows).
pub struct RunHooks {
    /// The app instance `--private NAME` binds to.
    pub target: TargetBinding,
    /// User input from the OS monitor. The session owns it and polls it
    /// between brain messages and before every command (Esc twice stops
    /// everything, other input takes over).
    pub user_events: UserMonitor,
    /// The consent step before the first frame. None only for `--fake`
    /// runs, which send the fixture frame, never this computer's screen.
    pub consent: Option<consent::Gate>,
    /// The owner token of the brain this run started itself (Windows starts
    /// the bundled brain). None: the token a launcher put in the environment
    /// for this brain URL, if any (`owner::from_env`).
    pub owner_token: Option<String>,
}

impl RunHooks {
    /// The hooks of a `--fake` run: the fake target, no user input, no
    /// consent step.
    pub fn fake() -> Self {
        RunHooks {
            target: FAKE_TARGET,
            user_events: Box::new(Vec::new),
            consent: None,
            owner_token: None,
        }
    }
}

/// Connect, send one request, answer the brain until the task ends or time is up.
/// A timeout or a task the brain stopped is an error; its lines are dropped
/// (the binaries use [`run_with_output`], which prints them first).
pub fn run(client_name: &str, a: &Args, backends: Backends) -> Result<Vec<String>, String> {
    run_with(client_name, a, backends, RunHooks::fake())
}

/// [`run`] with a real target and a user-input monitor.
pub fn run_with(client_name: &str, a: &Args, backends: Backends, hooks: RunHooks) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    run_with_output(client_name, a, backends, hooks, |line| lines.push(line))?;
    Ok(lines)
}

/// [`run_with`] that hands each line to `output` as it comes, so command
/// results and replies stay visible even when the task fails.
pub fn run_with_output(
    client_name: &str,
    a: &Args,
    backends: Backends,
    hooks: RunHooks,
    output: impl FnMut(String),
) -> Result<(), String> {
    run_interactive(client_name, a, backends, hooks, output, None)
}

/// App-only entry. Headless launches have no interactive approval channel.
pub fn run_interactive(
    client_name: &str,
    a: &Args,
    backends: Backends,
    mut hooks: RunHooks,
    mut output: impl FnMut(String),
    confirm: Option<consent::Ask>,
) -> Result<(), String> {
    // Don't submit a task the client would abandon at once.
    if a.text.is_some() && a.seconds == 0 {
        return Err(TASK_TIMEOUT.into());
    }
    let mut cfg = ClientConfig::new(client_name);
    // A brain this launch started proves its token before anything is sent
    // (Session::start fails otherwise); any other brain is named unverified.
    cfg.owner_token = hooks.owner_token.clone().or_else(|| owner::from_env(&a.brain));
    let verified = cfg.owner_token.is_some();
    if confirm.is_some() && (!verified || hooks.consent.is_none() || a.yes) {
        return Err("interactive sessions need owner authentication and a sharing prompt".into());
    }
    cfg.mode = a.mode;
    if a.mode == Mode::Drive {
        return Err("drive requires a supported app input backend".into());
    }
    if let Some(name) = &a.private {
        // Select once. Capture still checks the bound instance on every frame.
        let display = if cfg.platform.as_deref() == Some("windows") {
            match backends.capture.displays().as_slice() {
                [] => return Err("no display".into()),
                [only] => only.id,
                displays => private_display(hooks.target, displays, &backends.capture.windows())
                    .ok_or_else(|| format!("no visible window of {name:?} on any display"))?,
            }
        } else {
            1
        };
        cfg.scope = CaptureScope::Private {
            display,
            binding: hooks.target,
            name: name.clone(),
        };
    }
    let t = WsTransport::connect(&a.brain, Duration::from_secs(5))?;
    let mut c = Client::new(cfg, t, backends);
    c.confirmation = confirm;
    c.set_user_monitor(hooks.user_events);
    let created = c.start(Duration::from_secs(5))?;
    output(format!("session {} with {}", created.session, created.brain));
    if verified {
        output("brain verified: it is the brain this launch started".into());
    } else {
        output(format!("{NOT_VERIFIED} at {}", a.brain));
    }
    output(disclosure::line(&created, &disclosure::env_base_url));
    // No request, no frame: a bare launch (the Linux menu entry, the Windows
    // Start menu check) only checks the connection and sends no frame. The
    // binaries give such a run the fake backends, so no screen backend (on
    // Wayland, the screen-share dialog) is even opened.
    let Some(text) = &a.text else {
        output(NO_SCREEN_SENT.into());
        return Ok(());
    };
    // Real runs: the user accepts the recipients before the first frame.
    if let Some(gate) = &mut hooks.consent {
        // A brain on another machine receives the screen itself.
        let mut recipients = disclosure::recipients(&created, &disclosure::env_base_url);
        recipients.extend(disclosure::brain_recipient(&a.brain));
        gate.check(&recipients, &mut output)?;
    }
    c.poll_user()?;
    if c.stopped() {
        return Err("stopped before capture".into());
    }
    let sent = c.capture_once()?;
    for line in log_lines("capture", c.log.drain(..)) {
        output(line);
    }
    if !sent {
        // A refused first capture (Private-mode plan or guard) used to leave
        // no trace: the run exited 0 with nothing on screen (#793).
        if c.confirmation.is_some() {
            return Err("first capture sent no frame".into());
        }
        output("first capture sent no frame".into());
    }
    c.send_text(text)?;
    let outcome = run_pending_task(&mut c, Duration::from_secs(a.seconds), &mut output);
    // Exit: let go of anything the agent still holds (the Drop does it too,
    // for error paths; this one reports what was released).
    let released = c.release_input();
    for r in &c.results {
        output(format!(
            "{} ok={} {}",
            r.cmd_id,
            r.ok,
            r.error.as_deref().unwrap_or_default()
        ));
    }
    if c.stopped() {
        output(if c.confirmation.is_some() {
            "stopped: user stop or monitor disconnected".into()
        } else {
            "stopped: Esc pressed twice".into()
        });
    }
    if !released.is_empty() {
        output(format!("released: {}", released.join(", ")));
    }
    // Windows Background input refusals, one hint per command (public #900).
    for hint in c.refusal_hints() {
        output(hint);
    }
    // The rest of the session log: capture refusals, brain errors,
    // confirmations and release failures (public #907, #806).
    for line in log_lines("log", c.log.drain(..)) {
        output(line);
    }
    outcome
}

/// Session log lines for the terminal, each with `prefix`. A run whose
/// target stays hidden logs the same refusal on every capture, so repeats
/// in a row print once with a count.
pub fn log_lines(prefix: &str, log: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut runs: Vec<(String, usize)> = Vec::new();
    for line in log {
        match runs.last_mut() {
            Some((last, n)) if *last == line => *n += 1,
            _ => runs.push((line, 1)),
        }
    }
    runs.into_iter()
        .map(|(line, n)| match n {
            1 => format!("{prefix}: {line}"),
            n => format!("{prefix}: {line} (x{n})"),
        })
        .collect()
}

/// 在首帧和请求已发送的会话中处理任务。退出后由调用方释放输入。
pub fn run_pending_task<T: Transport>(
    c: &mut Client<T>,
    budget: Duration,
    output: impl FnMut(String),
) -> Result<(), String> {
    let start = Instant::now();
    wait_for_task(c, budget, || start.elapsed(), output)
}

/// 单会话变化帧限频：空闲后最多突发三次，持续变化每 250 ms 补一帧。
/// 按采集完成时间计费，慢读取后不追赶积压事件。
#[derive(Default)]
struct ChangePacer {
    next: Duration,
    replenished: Duration,
    align_until: Option<Duration>,
    follow_until: Duration,
}

impl ChangePacer {
    /// 返回最长等待时间及是否允许帧提示打断等待。零表示可以采集，仍须先处理消息。
    fn wait<T: Transport>(&mut self, now: Duration, c: &Client<T>) -> (Duration, bool) {
        let poll = Duration::from_millis(100);
        let Some(pending) = c.frame_pending() else {
            self.align_until = None;
            self.follow_until = Duration::ZERO;
            return (poll, false);
        };
        if now < self.next {
            return (poll.min(self.next - now), false);
        }
        if !pending {
            // 纯语义变化已发出。若合成器稍后补上新画面，不必再等第二个 AX 事件。
            if now < self.follow_until && c.frame_advanced() == Some(true) {
                return (Duration::ZERO, false);
            }
            return (Duration::from_millis(25), true);
        }
        if c.frame_advanced() != Some(false) {
            self.align_until = None;
            return (Duration::ZERO, false);
        }
        // 事件可能领先于合成。在同一事件上只等待一次，不阻塞停止、命令或查询。
        let until = self
            .align_until
            .get_or_insert_with(|| now.saturating_add(Duration::from_millis(32)));
        (until.saturating_sub(now).min(Duration::from_millis(4)), false)
    }

    fn captured(&mut self, finished: Duration) {
        const PERIOD: Duration = Duration::from_millis(250);
        const MIN_GAP: Duration = Duration::from_millis(50);
        self.follow_until = if self.align_until.take().is_some() {
            finished.saturating_add(PERIOD)
        } else {
            Duration::ZERO
        };
        self.replenished = self.replenished.max(finished).saturating_add(PERIOD);
        self.next = finished
            .saturating_add(MIN_GAP)
            .max(self.replenished.saturating_sub(PERIOD * 2));
    }
}

/// Answer the brain until the task ends. `Ok` when it is done or the user
/// pressed Esc twice (their own stop, reported as a line); an error when the
/// brain stopped it or `budget` ran out. Polls take the remaining budget, so a
/// huge `--seconds` never overflows an `Instant`.
fn wait_for_task<T: Transport>(
    c: &mut Client<T>,
    budget: Duration,
    mut elapsed: impl FnMut() -> Duration,
    mut output: impl FnMut(String),
) -> Result<(), String> {
    let mut last_frame = Duration::ZERO;
    let mut changes = ChangePacer::default();
    loop {
        let before = elapsed();
        let remaining = budget.saturating_sub(before);
        if remaining.is_zero() {
            break;
        }
        c.poll_user()?;
        if c.stopped() {
            return Ok(());
        }
        let (wait, interruptible) = changes.wait(before, c);
        let event = c.pump_with_frame_wake(remaining.min(wait), interruptible)?;
        if c.stopped() {
            return Ok(()); // Esc twice while a batch ran
        }
        match event {
            Some(BrainEvent::Label(l)) => output(format!("status: {}", l.label)),
            Some(BrainEvent::Say(s)) => output(format!("say: {}", s.text)),
            Some(BrainEvent::TaskUpdated(t)) => match t.state.as_str() {
                "done" => return Ok(()),
                "stopped" => return Err("task stopped".into()),
                _ => {}
            },
            // The brain refused the request before any task existed: no task
            // will ever end, so stop now with its words instead of waiting
            // out --seconds and saying "timed out".
            Some(BrainEvent::Error(e)) if REFUSED_REQUEST.contains(&e.code.as_str()) => return Err(e.message),
            _ => {}
        }
        // A read can cross both the refresh interval and the task timeout.
        let now = elapsed();
        if now >= budget {
            break;
        }
        // 等待期间也可能收到变化。无事件仍按一秒刷新，采集被拒绝时不因旧标志频繁重试。
        let changed = changes.wait(now, c).0.is_zero();
        if changed || now.saturating_sub(last_frame) >= Duration::from_secs(1) {
            let sent = c.capture_once()?;
            last_frame = elapsed();
            if !sent {
                changes = ChangePacer {
                    next: last_frame.saturating_add(Duration::from_secs(1)),
                    ..Default::default()
                };
            } else if changed || changes.align_until.is_some() {
                changes.captured(last_frame);
            }
        }
    }
    Err(TASK_TIMEOUT.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_confirmation_needs_an_explicit_yes_and_a_live_monitor() {
        use crate::protocol::{encode, ev};
        use crate::safety::{UserEvent, UserEventKind};
        use crate::transport::{Incoming, mem_pair};
        use serde_json::{Value, json};
        for (answer, stop, approved) in [
            (Some("yes"), false, true),
            (Some("no"), false, false),
            (None, false, false),
            (Some(""), false, false),
            (Some("yes"), true, false),
        ] {
            let (transport, mut brain) = mem_pair();
            let mut c = Client::new(ClientConfig::new("test"), transport, fakes::backends(None).0);
            let timeout = Duration::from_secs(1);
            let created = json!({"session":"s_1","brain":"test"});
            brain
                .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
                .unwrap();
            c.start(timeout).unwrap();
            brain.recv(timeout).unwrap();
            c.confirmation = Some(Box::new(move |text| {
                assert_eq!(text, "send it");
                answer.map(String::from)
            }));
            c.set_user_monitor(Box::new(move || {
                if stop {
                    vec![
                        UserEvent {
                            kind: UserEventKind::KeyDown { escape: true },
                            tag: 0,
                            t: 1.0
                        };
                        2
                    ]
                } else {
                    vec![]
                }
            }));
            let request = json!({"confirm_id":"k_1","summary":"send it","countdown_s":60.0});
            brain
                .send_text(encode(ev::CONFIRM_REQUEST, Some("s_1"), 0.1, 2, &request))
                .unwrap();
            c.pump(timeout).unwrap();
            loop {
                let Some(Incoming::Text(msg)) = brain.recv(timeout).unwrap() else {
                    panic!("no reply")
                };
                let msg: Value = serde_json::from_str(&msg).unwrap();
                if msg["type"] == ev::CONFIRM_REPLY {
                    assert_eq!(msg["data"]["confirm_id"], "k_1");
                    assert_eq!(msg["data"]["approved"], approved);
                    break;
                }
            }
        }
    }

    #[test]
    fn log_lines_prefix_each_line_and_count_repeats() {
        // public #907: a hidden Private-mode target logs one refusal per
        // capture; the exit print says it once with a count.
        let log = [
            "no frame: NoTargetWindow",
            "no frame: NoTargetWindow",
            "brain error x: y",
            "no frame: NoTargetWindow",
        ];
        assert_eq!(
            log_lines("log", log.map(String::from)),
            [
                "log: no frame: NoTargetWindow (x2)",
                "log: brain error x: y",
                "log: no frame: NoTargetWindow",
            ]
        );
        assert!(log_lines("capture", Vec::new()).is_empty());
    }

    #[test]
    fn a_session_with_an_owner_token_needs_the_brains_matching_proof() {
        use crate::protocol::{encode, ev};
        use crate::transport::{Incoming, mem_pair};
        use serde_json::{Value, json};

        let token = "k".repeat(64);
        // `answer`: what the brain puts in owner_proof for the nonce it got.
        let start = |answer: fn(&str, &str) -> Option<String>| {
            let (transport, mut brain) = mem_pair();
            let brain_token = token.clone();
            let brain_side = std::thread::spawn(move || {
                let Ok(Some(Incoming::Text(create))) = brain.recv(Duration::from_secs(5)) else {
                    panic!("no session.create");
                };
                let create: Value = serde_json::from_str(&create).unwrap();
                let data = &create["data"];
                let nonce = data["owner_nonce"].as_str().unwrap().to_string();
                assert_eq!(nonce.len(), 64);
                assert_eq!(
                    data["owner_proof"].as_str().unwrap(),
                    owner::proof(&brain_token, owner::Role::App, &nonce),
                    "the client proves the token, never sends it"
                );
                assert!(!create.to_string().contains(&brain_token));
                let mut created = json!({"session": "s_1", "brain": "test"});
                if let Some(p) = answer(&brain_token, &nonce) {
                    created["owner_proof"] = p.into();
                }
                brain
                    .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
                    .unwrap();
            });
            let mut cfg = ClientConfig::new("test");
            cfg.owner_token = Some(token.clone());
            let mut c = Client::new(cfg, transport, fakes::backends(None).0);
            let result = c.start(Duration::from_secs(5)).map(|_| ());
            brain_side.join().unwrap();
            result
        };
        assert_eq!(start(|t, n| Some(owner::proof(t, owner::Role::Brain, n))), Ok(()));
        let not_ours = Err(crate::session::NOT_OURS.to_string());
        assert_eq!(start(|_, _| None), not_ours, "a brain without the token");
        // The app's proof sent back (a replay) is not the brain's.
        assert_eq!(start(|t, n| Some(owner::proof(t, owner::Role::App, n))), not_ours);
    }

    #[test]
    fn nothing_the_brain_sends_before_its_proof_is_acted_on() {
        use crate::protocol::{encode, ev};
        use crate::transport::{Incoming, mem_pair};
        use serde_json::{Value, json};

        let token = "k".repeat(64);
        let (transport, mut brain) = mem_pair();
        let brain_token = token.clone();
        let brain_side = std::thread::spawn(move || {
            let Ok(Some(Incoming::Text(create))) = brain.recv(Duration::from_secs(5)) else {
                panic!("no session.create");
            };
            let create: Value = serde_json::from_str(&create).unwrap();
            let nonce = create["data"]["owner_nonce"].as_str().unwrap().to_string();
            // Before session.created: a click, an element query and a
            // confirmation. A brain that is not ours must not get any of them run.
            let click = json!({"cmds": [{"cmd_id": "c_1", "line": "click 10 10", "mode": "background"}]});
            brain
                .send_text(encode(ev::COMMANDS, Some("s_1"), 0.0, 1, &click))
                .unwrap();
            let query = json!({"query_id": "q_1"});
            brain
                .send_text(encode(ev::AX_QUERY, Some("s_1"), 0.0, 2, &query))
                .unwrap();
            let confirm = json!({"confirm_id": "k_1", "summary": "send it", "countdown_s": 5.0});
            brain
                .send_text(encode(ev::CONFIRM_REQUEST, Some("s_1"), 0.0, 3, &confirm))
                .unwrap();
            let proof = owner::proof(&brain_token, owner::Role::Brain, &nonce);
            let created = json!({"session": "s_1", "brain": "test", "owner_proof": proof});
            brain
                .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 4, &created))
                .unwrap();
            // Everything the client sent after its session.create.
            let mut sent = Vec::new();
            while let Ok(Some(Incoming::Text(t))) = brain.recv(Duration::from_millis(300)) {
                sent.push(t);
            }
            sent
        });
        let (backends, h) = fakes::backends(Some(FAKE_TARGET));
        let mut cfg = ClientConfig::new("test");
        cfg.owner_token = Some(token);
        cfg.mode = Mode::Background;
        cfg.confirm = crate::safety::ConfirmPolicy::Approve;
        let mut c = Client::new(cfg, transport, backends);
        let created = c.start(Duration::from_secs(5)).unwrap();
        assert_eq!(created.session, "s_1");
        drop(c);
        let sent = brain_side.join().unwrap();
        assert!(sent.is_empty(), "nothing went back to the brain: {sent:?}");
        assert!(h.posted.borrow().is_empty(), "no input was posted");
        assert!(h.ax_reads.borrow().is_empty(), "no element table was read");
    }

    #[test]
    fn a_brain_that_serves_another_freefall_is_named_plainly() {
        use crate::session::ANOTHER_FREEFALL;
        assert_eq!(exit_code(Err(ANOTHER_FREEFALL.into())), ANOTHER_FREEFALL_EXIT);
        assert_eq!(exit_code(Err("cannot reach the brain: refused".into())), 1);
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    /// What a stub brain received: frames, and the kinds of text messages.
    struct Received {
        frames: usize,
        kinds: Vec<String>,
    }

    /// A WebSocket brain on a free loopback port that answers
    /// `session.created` with `created` and ends any task at once.
    fn stub_brain(created: serde_json::Value) -> (String, std::thread::JoinHandle<Received>) {
        use crate::protocol::{encode, ev};
        use tungstenite::Message;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut ws = tungstenite::accept(stream).unwrap();
            let mut got = Received {
                frames: 0,
                kinds: Vec::new(),
            };
            while let Ok(msg) = ws.read() {
                match msg {
                    Message::Binary(_) => got.frames += 1,
                    Message::Text(text) => {
                        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
                        let kind = v["type"].as_str().unwrap_or_default().to_string();
                        let reply = match kind.as_str() {
                            ev::SESSION_CREATE => Some(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)),
                            ev::INPUT_TEXT_APPEND => {
                                let task = serde_json::json!({"task_id": 1, "state": "done", "title": "t"});
                                Some(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, 2, &task))
                            }
                            _ => None,
                        };
                        got.kinds.push(kind);
                        if let Some(reply) = reply {
                            ws.send(Message::text(reply)).unwrap();
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            got
        });
        (url, handle)
    }

    fn anthropic_brain() -> serde_json::Value {
        serde_json::json!({
            "session": "s_1", "brain": "freefall/0.2",
            "provider": "anthropic:claude-sonnet-5", "decider": "local", "stt": "off", "voice_local": false
        })
    }

    /// The hooks of a real run, with a consent gate that answers `answers`
    /// in order and records each question.
    fn real_hooks(
        path: &std::path::Path,
        answers: &[Option<&str>],
    ) -> (RunHooks, std::rc::Rc<std::cell::RefCell<Vec<String>>>) {
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = asked.clone();
        let mut answers: Vec<Option<String>> = answers.iter().rev().map(|a| a.map(String::from)).collect();
        let gate = consent::Gate::new(
            Some(path.to_path_buf()),
            false,
            Box::new(move |q: &str| {
                log.borrow_mut().push(q.to_string());
                answers.pop().flatten()
            }),
        );
        let hooks = RunHooks {
            consent: Some(gate),
            ..RunHooks::fake()
        };
        (hooks, asked)
    }

    fn consent_file(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("freefall-runner-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join(consent::FILE)
    }

    #[test]
    fn a_bare_launch_connects_and_sends_no_frame() {
        // The Linux menu entry runs `freefall` with no arguments: it used to
        // send one full-screen frame before looking at --text.
        let (url, brain) = stub_brain(anthropic_brain());
        let a = parse_args(&s(&["--brain", &url])).unwrap();
        let path = consent_file("bare");
        let (hooks, asked) = real_hooks(&path, &[]);
        let mut out = Vec::new();
        run_with_output("test", &a, fakes::backends(None).0, hooks, |l| out.push(l)).unwrap();
        let got = brain.join().unwrap();
        assert_eq!(got.frames, 0, "{out:?}");
        assert_eq!(got.kinds, [crate::protocol::ev::SESSION_CREATE]);
        assert!(
            out.iter().any(|l| l.starts_with("connected, no screen sent")),
            "{out:?}"
        );
        assert!(asked.borrow().is_empty(), "nothing to consent to");
    }

    #[test]
    fn a_real_run_names_the_recipients_and_waits_for_a_yes_before_the_first_frame() {
        let path = consent_file("ask");
        let args = |url: &str| parse_args(&s(&["--brain", url, "--text", "hi", "--seconds", "5"])).unwrap();

        // No one answers (no terminal): no frame, no request.
        let (url, brain) = stub_brain(anthropic_brain());
        let (hooks, asked) = real_hooks(&path, &[None]);
        let err = run_with_output("test", &args(&url), fakes::backends(None).0, hooks, |_| {}).unwrap_err();
        let got = brain.join().unwrap();
        assert!(err.starts_with("no screen sent"), "{err}");
        assert_eq!(got.frames, 0);
        assert_eq!(got.kinds, [crate::protocol::ev::SESSION_CREATE]);
        assert!(asked.borrow()[0].contains("to Anthropic"), "{:?}", asked.borrow());
        assert!(!path.exists());

        // Enter: the frame and the request go out, and the yes is kept.
        let (url, brain) = stub_brain(anthropic_brain());
        let (hooks, _) = real_hooks(&path, &[Some("\n")]);
        let mut out = Vec::new();
        run_with_output("test", &args(&url), fakes::backends(None).0, hooks, |l| out.push(l)).unwrap();
        let got = brain.join().unwrap();
        assert!(got.frames >= 1, "{out:?}");
        assert!(out.contains(&"consent: accepted for Anthropic".to_string()), "{out:?}");

        // The same recipients on the next run: no question.
        let (url, brain) = stub_brain(anthropic_brain());
        let (hooks, asked) = real_hooks(&path, &[]);
        run_with_output("test", &args(&url), fakes::backends(None).0, hooks, |_| {}).unwrap();
        assert!(brain.join().unwrap().frames >= 1);
        assert!(asked.borrow().is_empty());

        // A hosted safety check adds OpenAI: ask again before any frame.
        let mut more = anthropic_brain();
        more["decider"] = "openai:gpt-6-luna".into();
        let (url, brain) = stub_brain(more);
        let (hooks, asked) = real_hooks(&path, &[Some("n\n")]);
        let err = run_with_output("test", &args(&url), fakes::backends(None).0, hooks, |_| {}).unwrap_err();
        assert_eq!(err, "no screen sent: you did not accept");
        assert_eq!(brain.join().unwrap().frames, 0);
        assert!(asked.borrow()[0].contains("OpenAI is new"), "{:?}", asked.borrow());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn yes_is_a_flag() {
        assert!(parse_args(&s(&["--yes"])).unwrap().yes);
        assert!(!parse_args(&s(&[])).unwrap().yes);
    }

    #[test]
    fn a_refused_request_ends_at_once_with_the_brains_words() {
        use crate::protocol::{encode, ev};
        use crate::transport::mem_pair;
        use serde_json::json;

        let cases = [
            (
                "freefall-windows/0.2",
                "missing_key",
                "No key for OpenRouter. Run setx OPENROUTER_API_KEY <your key> in a terminal, then start Freefall again.",
            ),
            (
                "freefall-linux/0.2",
                "missing_key",
                "No key for OpenRouter. Run export OPENROUTER_API_KEY=<your key>, then start Freefall from that terminal.",
            ),
            (
                "freefall-linux/0.2",
                "dry_run_only",
                "The demo model only runs in dry run.",
            ),
        ];
        for (client, code, message) in cases {
            let (transport, mut brain) = mem_pair();
            let mut c = Client::new(ClientConfig::new(client), transport, fakes::backends(None).0);
            let created = json!({"session": "s_1", "brain": "test"});
            brain
                .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
                .unwrap();
            c.start(Duration::from_secs(1)).unwrap();
            let error = json!({"code": code, "message": message});
            brain.send_text(encode(ev::ERROR, Some("s_1"), 1.0, 2, &error)).unwrap();
            // The clock stands still for a few reads: without the fix the
            // loop waits out the whole budget and says "timed out".
            let budget = Duration::from_secs(30);
            let mut clock = [0, 0, 0, 0].into_iter().map(Duration::from_secs);
            let outcome = wait_for_task(&mut c, budget, || clock.next().unwrap_or(budget), |_| {});
            assert_eq!(outcome, Err(message.to_string()), "{client} {code}");
        }
    }

    #[test]
    fn brief_changes_burst_but_a_storm_keeps_the_long_term_rate() {
        let ms = Duration::from_millis;
        let mut changes = ChangePacer::default();
        for (at, next) in [(0, 50), (50, 100), (100, 250), (250, 500), (500, 750)] {
            assert_eq!(changes.next, ms(at));
            changes.captured(ms(at));
            assert_eq!(changes.next, ms(next));
        }
        // 慢采集后不能追发；即使空闲很久，也只恢复三个突发名额。
        changes.captured(ms(5000));
        assert_eq!(changes.next, ms(5050));
        changes.captured(ms(5050));
        changes.captured(ms(5100));
        assert_eq!(changes.next, ms(5250));
    }

    #[test]
    fn private_changes_refresh_early_but_never_after_done_or_on_full_screen() {
        use crate::backend::{Accessibility, AxAction};
        use crate::privacy::AxNode;
        use crate::protocol::{AxElement, encode, ev};
        use crate::transport::mem_pair;
        use serde_json::json;

        // 首个变化立即刷新，随后两个名额各至少间隔 50 ms。
        struct Busy;
        impl Accessibility for Busy {
            fn frame_pending(&self) -> Option<bool> {
                Some(true)
            }
            fn tree(&mut self, _: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
                Ok(Vec::new())
            }
            fn act(&mut self, _: TargetBinding, _: &AxElement, _: &AxAction) -> Result<&'static str, String> {
                panic!("观察不应执行动作")
            }
        }
        for (target, expected) in [(Some(FAKE_TARGET), 3), (None, 1)] {
            let (transport, mut brain) = mem_pair();
            let (mut backends, h) = fakes::backends(target);
            backends.ax = Box::new(Busy);
            let mut cfg = ClientConfig::new("test");
            if let Some(binding) = target {
                cfg.scope = CaptureScope::Private {
                    display: 1,
                    binding,
                    name: "Fixture".into(),
                };
            }
            let mut c = Client::new(cfg, transport, backends);
            let created = json!({"session":"s_1","brain":"test"});
            brain
                .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0., 1, &created))
                .unwrap();
            c.start(Duration::from_secs(1)).unwrap();
            assert!(c.capture_once().unwrap());
            for (i, state) in ["active", "active", "active", "done"].iter().enumerate() {
                let task = json!({"task_id":1,"state":state,"title":"test"});
                brain
                    .send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1., i as u64 + 2, &task))
                    .unwrap();
            }
            // 第一次变化在 1 ms，50 ms 时只过去 49 ms，51 ms 才允许第二次。
            // 全屏不发提前帧，也不读取额外的采集完成时刻。
            let mut clock = if target.is_some() {
                [0, 1, 1, 1, 50, 50, 51, 51, 101].iter()
            } else {
                [0, 1, 1, 50, 50, 51, 101].iter()
            };
            wait_for_task(
                &mut c,
                Duration::from_secs(2),
                || Duration::from_millis(*clock.next().unwrap()),
                |_| {},
            )
            .unwrap();
            assert_eq!(*h.grabs.borrow(), expected);
        }
    }

    #[test]
    fn an_event_between_check_and_sleep_wakes_only_an_idle_private_task() {
        use crate::backend::{Accessibility, AxAction};
        use crate::privacy::AxNode;
        use crate::protocol::{AxElement, encode, ev};
        use crate::transport::{FrameWake, mem_pair};
        use serde_json::json;
        use std::cell::Cell;

        struct Event {
            pending: Cell<bool>,
            wake: FrameWake,
        }
        impl Accessibility for Event {
            fn frame_pending(&self) -> Option<bool> {
                Some(self.pending.get())
            }
            fn frame_wake(&self) -> Option<&FrameWake> {
                // 首次检查没有变化，开始阻塞之前收到事件。
                self.pending.set(true);
                self.wake.notify();
                Some(&self.wake)
            }
            fn tree(&mut self, _: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
                self.pending.set(false);
                Ok(Vec::new())
            }
            fn act(&mut self, _: TargetBinding, _: &AxElement, _: &AxAction) -> Result<&'static str, String> {
                unreachable!()
            }
        }
        for done_first in [false, true] {
            let (transport, mut brain) = mem_pair();
            let (mut b, h) = fakes::backends(Some(FAKE_TARGET));
            b.ax = Box::new(Event {
                pending: Cell::new(false),
                wake: FrameWake::default(),
            });
            let mut cfg = ClientConfig::new("test");
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: FAKE_TARGET,
                name: "Fixture".into(),
            };
            let mut client = Client::new(cfg, transport, b);
            // 在首次等待前或采集完成后的下一轮结束任务，后者仍在限频期内。
            let done_at = if done_first { 1 } else { 4 };
            let mut tick = 0;
            let elapsed = || {
                tick += 1;
                if tick == done_at {
                    let task = json!({"task_id":1,"state":"done","title":"test"});
                    brain
                        .send_text(encode(ev::TASK_UPDATED, Some("s"), 0., 1, &task))
                        .unwrap();
                }
                Duration::from_millis(tick)
            };
            wait_for_task(&mut client, Duration::from_secs(1), elapsed, |_| {}).unwrap();
            assert_eq!(*h.grabs.borrow(), u32::from(!done_first));
            assert_eq!(client.frame_pending(), Some(done_first));
        }
    }

    #[test]
    fn stream_frame_follows_an_early_accessibility_event() {
        use crate::backend::{Accessibility, AxAction, Capture, Frame};
        use crate::privacy::{AxNode, CapturePlan, WindowInfo};
        use crate::protocol::{AxElement, DisplayInfo, encode, ev};
        use crate::transport::Incoming;
        use serde_json::json;
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;

        // 虚拟时间：首帧发完立即收到唯一一次 AX 事件，合成器稍后才交付新像素。
        struct Event(Cell<bool>);
        impl Accessibility for Event {
            fn frame_pending(&self) -> Option<bool> {
                Some(self.0.get())
            }
            fn tree(&mut self, _: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
                self.0.set(false);
                Ok(Vec::new())
            }
            fn act(&mut self, _: TargetBinding, _: &AxElement, _: &AxAction) -> Result<&'static str, String> {
                unreachable!()
            }
        }
        struct Stream {
            inner: Box<dyn Capture>,
            clock: Rc<Cell<Duration>>,
            ready: Option<Duration>,
            frames: Rc<RefCell<Vec<(u128, bool)>>>,
        }
        impl Capture for Stream {
            fn frame_advanced(&self) -> Option<bool> {
                self.ready.map(|at| self.clock.get() >= at)
            }
            fn displays(&self) -> Vec<DisplayInfo> {
                self.inner.displays()
            }
            fn display_bounds(&self, id: u32) -> Option<[f64; 4]> {
                self.inner.display_bounds(id)
            }
            fn windows(&self) -> Vec<WindowInfo> {
                self.inner.windows()
            }
            fn grab(&mut self, id: u32, plan: &CapturePlan) -> Result<Frame, String> {
                let frame = self.inner.grab(id, plan)?;
                self.frames
                    .borrow_mut()
                    .push((self.clock.get().as_millis(), self.frame_advanced() != Some(false)));
                Ok(frame)
            }
        }
        struct Clock(Rc<Cell<Duration>>, Duration);
        impl Transport for Clock {
            fn send_binary(&mut self, _: Vec<u8>) -> Result<(), String> {
                Ok(())
            }
            fn send_text(&mut self, _: String) -> Result<(), String> {
                Ok(())
            }
            fn recv(&mut self, wait: Duration) -> Result<Option<Incoming>, String> {
                let now = self.0.get() + wait;
                self.0.set(now);
                if now < self.1 {
                    return Ok(None);
                }
                let done = json!({"task_id":1,"state":"done","title":"test"});
                Ok(Some(Incoming::Text(encode(ev::TASK_UPDATED, Some("s"), 0., 1, &done))))
            }
        }
        let check = |ready: Option<u64>, end| {
            let clock = Rc::new(Cell::new(Duration::ZERO));
            let frames = Rc::new(RefCell::new(Vec::new()));
            let (mut b, _) = fakes::backends(Some(FAKE_TARGET));
            b.ax = Box::new(Event(Cell::new(true)));
            b.capture = Box::new(Stream {
                inner: b.capture,
                clock: clock.clone(),
                ready: ready.map(Duration::from_millis),
                frames: frames.clone(),
            });
            let mut cfg = ClientConfig::new("test");
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: FAKE_TARGET,
                name: "Fixture".into(),
            };
            let mut client = Client::new(cfg, Clock(clock.clone(), Duration::from_millis(end)), b);
            wait_for_task(&mut client, Duration::from_secs(2), || clock.get(), |_| {}).unwrap();
            frames.take()
        };
        let normal = check(Some(16), 1100);
        assert_eq!(normal[0], (16, true), "采集时间及新帧状态: {normal:?}");
        assert_eq!(check(Some(16), 8), []);
        assert_eq!(check(Some(16), 16), [], "结束与新帧同时到达时，结束优先");
        assert_eq!(check(None, 100), [(0, true)]);
        assert_eq!(check(Some(0), 100), [(0, true)]);
        assert_eq!(check(Some(5000), 500), [(32, false)]);
        assert_eq!(check(Some(80), 500), [(32, false), (82, true)]);
        assert_eq!(check(Some(320), 500), [(32, false)], "补发窗口不能无限延续");
    }

    #[test]
    fn refresh_only_while_the_task_is_pending() {
        use crate::protocol::{encode, ev};
        use crate::transport::mem_pair;
        use serde_json::json;

        let check = |states: &[&str], seconds, expected, frames| {
            let (transport, mut brain) = mem_pair();
            let (backends, h) = fakes::backends(Some(FAKE_TARGET));
            let mut cfg = ClientConfig::new("test");
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: FAKE_TARGET,
                name: "Fixture".into(),
            };
            let mut c = Client::new(cfg, transport, backends);
            let created = json!({"session": "s_1", "brain": "test"});
            brain
                .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
                .unwrap();
            c.start(Duration::from_secs(1)).unwrap();
            c.capture_once().unwrap();
            for (i, state) in states.iter().enumerate() {
                let task = json!({"task_id": 1, "state": state, "title": "test"});
                brain
                    .send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, i as u64 + 2, &task))
                    .unwrap();
            }
            // The first read reaches the one-second refresh boundary.
            let budget = Duration::from_secs(seconds);
            let mut clock = [0, 1, 1, 1].into_iter().map(Duration::from_secs);
            let outcome = wait_for_task(&mut c, budget, || clock.next().unwrap_or(budget), |_| {});
            assert_eq!(outcome, expected);
            assert_eq!(*h.grabs.borrow(), frames);
            assert_eq!(h.ax_reads.borrow().len(), frames as usize);
        };
        check(&["done"], u64::MAX, Ok(()), 1);
        check(&["stopped"], 2, Err("task stopped".into()), 1);
        check(&["active"], 1, Err(TASK_TIMEOUT.into()), 1);
        check(&["active", "done"], 2, Ok(()), 2);
    }

    #[test]
    fn dry_run_is_the_default_and_drive_is_refused() {
        let a = parse_args(&s(&["--fake", "--text", "hi"])).unwrap();
        assert_eq!(
            (a.mode, a.fake, a.brain.as_str()),
            (Mode::DryRun, true, DEFAULT_BRAIN_URL)
        );
        assert!(parse_args(&s(&["--text", "  "])).is_err());
        assert!(parse_args(&s(&["--mode", "drive"])).is_err());
        assert!(
            parse_args(&s(&["--mode", "background"]))
                .unwrap_err()
                .contains("--private"),
            "full screen binds no app, so background could never act"
        );
        for mode in ["dry-run", "guide"] {
            assert!(parse_args(&s(&["--mode", mode])).is_ok(), "{mode} needs no --private");
        }
        assert!(parse_args(&s(&["--mode"])).is_err());
        assert!(parse_args(&s(&["--bogus"])).is_err());
        assert_eq!(
            parse_args(&s(&["--mode", "background", "--private", "FixtureApp"]))
                .unwrap()
                .private
                .as_deref(),
            Some("FixtureApp")
        );
    }
}
