//! GTK application bridge. The app owns stdin and the authenticated brain.
//! Logs and questions are separate JSON records; model text is never a reply.
use std::cell::{Cell, RefCell};
use std::io::{self, BufRead, Write};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use freefall_client_core::consent::{Ask, Gate};
use freefall_client_core::owner;
use freefall_client_core::protocol::Mode;
use freefall_client_core::runner::{self, Args, FAKE_TARGET, RunHooks};
use freefall_client_core::safety::{Decision, InputArbiter};
use freefall_linux::{CLIENT_NAME, monitor, real_backends, require_monitor, with_cause};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    mode: String,
    text: String,
    target: Option<Selection>,
    width: u32,
    #[serde(default)]
    demo: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    pid: u32,
    start_time: u64,
    label: String,
}

impl Selection {
    fn verify(&self, actual: Option<freefall_client_core::privacy::TargetBinding>) -> Result<(), String> {
        if actual.is_some_and(|t| t.pid == self.pid && t.start_time == self.start_time) {
            Ok(())
        } else {
            Err("The app closed or restarted. Start the task again.".into())
        }
    }
}

#[cfg(target_os = "linux")]
fn list_apps() -> Result<(), String> {
    let apps: Vec<_> = freefall_linux::running_apps()?
        .into_iter()
        .map(|app| json!({"pid": app.binding.pid, "start_time": app.binding.start_time, "names": app.names}))
        .collect();
    println!("{}", json!(apps));
    Ok(())
}

fn emit(kind: &str, message: &str) {
    println!("{}", json!({"kind": kind, "text": message}));
    let _ = io::stdout().flush();
}

struct Control {
    answers: Receiver<String>,
    monitor: RefCell<monitor::ChannelMonitor>,
    stopped: Cell<bool>,
    arbiter: RefCell<InputArbiter>,
}

impl Control {
    fn cancelled(&self) -> bool {
        if self
            .monitor
            .borrow_mut()
            .drain()
            .into_iter()
            .any(|e| self.arbiter.borrow_mut().observe(e, false) == Decision::KillAll)
        {
            self.stopped.set(true);
        }
        self.stopped.get()
    }

    fn interrupted(&self) -> bool {
        if self.answers.try_recv() != Err(mpsc::TryRecvError::Empty) {
            self.stopped.set(true);
        }
        self.cancelled()
    }

    fn question(self: &Rc<Self>, kind: &'static str) -> Ask {
        let this = self.clone();
        Box::new(move |question| {
            if this.interrupted() {
                return None;
            }
            emit(kind, question);
            for _ in 0..1200 {
                if this.cancelled() {
                    return None;
                }
                match this.answers.recv_timeout(Duration::from_millis(50)) {
                    Ok(a) if a == "yes" || a == "no" => return Some(a),
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    _ => break,
                }
            }
            this.stopped.set(true);
            None
        })
    }
}

fn run() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if std::env::args().nth(1).as_deref() == Some("--apps") {
        return list_apps();
    }
    let brain = std::env::var(owner::BRAIN_ENV).map_err(|_| "launch from TuxDive")?;
    let token = owner::from_env(&brain).ok_or("missing app identity")?;
    let mut line = String::new();
    io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
    let request: Request = serde_json::from_str(&line).map_err(|e| e.to_string())?;
    let mode = Mode::parse(&request.mode).ok_or("unknown mode")?;
    if request.text.trim().is_empty() || !(320..=7680).contains(&request.width) {
        return Err("invalid task or width".into());
    }
    if mode == Mode::Drive {
        return Err("Drive is disabled until takeover and key release are verified".into());
    }
    if request.demo && (mode != Mode::DryRun || request.target.is_some()) {
        return Err("The offline demo requires a simulated screen and dry run mode".into());
    }
    freefall_linux::pixels::set_frame_width(request.width);
    let a = Args {
        brain,
        text: Some(request.text),
        mode,
        private: request.target.as_ref().map(|app| app.label.clone()),
        fake: false,
        seconds: 300,
        yes: false,
    };
    let (tx, answers) = mpsc::channel();
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    if request.demo {
        let mut demo = a;
        demo.fake = true;
        let hooks = RunHooks {
            owner_token: Some(token),
            ..RunHooks::fake()
        };
        return runner::run_with_output(
            CLIENT_NAME,
            &demo,
            freefall_client_core::fakes::backends(None).0,
            hooks,
            |s| emit("log", &s),
        );
    }
    // 已匹配的应用在建立会话时重新核验，关闭或 PID 复用不会退化为全屏共享。
    // 未匹配时只有只读模式可由用户在系统对话框中选择屏幕；Background 必须绑定单个应用。
    let (real, mut scope) = match &request.target {
        Some(app) => {
            emit(
                "log",
                &format!("Choose the {} window if your desktop asks to share it.", app.label),
            );
            let real = real_backends(mode, Some(&format!("pid:{}", app.pid)))?;
            app.verify(real.target)?;
            let scope = format!(
                "Share only windows and accessible elements from {} (PID {})",
                app.label, app.pid
            );
            (real, scope)
        }
        None if mode == Mode::Background => {
            return Err("Background needs one matched app. Nothing was shared.".into());
        }
        None => {
            emit("log", "Choose a screen in your desktop's sharing dialog.");
            (real_backends(mode, None)?, "Share the selected screen".to_string())
        }
    };
    let stop = match real.stop_shortcut {
        Some(key) => format!("Stop shortcut: {key}"),
        None => "System shortcut unavailable. Use Stop in TuxDive.".into(),
    };
    let monitor = require_monitor(mode, real.monitor).map_err(|e| with_cause(e, real.monitor_error))?;
    if request.target.is_some() && std::env::var_os("TUXDIVE_CANVAS_ENDPOINT_FILE").is_some() {
        scope.push_str(". On X11, also check the selected local browser page for Canvas geometry");
    }
    let action = if mode == Mode::Background {
        "This will perform real actions in the background."
    } else {
        "No input will be sent."
    };
    let disclosure = format!("{scope}. {action} {stop}");
    emit("stop", &stop);
    let ctrl = Rc::new(Control {
        answers,
        monitor: RefCell::new(monitor),
        stopped: Cell::new(false),
        arbiter: RefCell::new(InputArbiter::new()),
    });
    let user = ctrl.clone();
    let hooks = RunHooks {
        target: real.target.unwrap_or(FAKE_TARGET),
        user_events: Box::new(move || {
            if user.interrupted() {
                monitor::stop_events(0.0).to_vec()
            } else {
                Vec::new()
            }
        }),
        consent: Some(Gate::new(None, false, {
            let mut ask = ctrl.question("share");
            Box::new(move |q| ask(&format!("{disclosure}\n{q}")))
        })),
        owner_token: Some(token),
    };
    runner::run_interactive(
        CLIENT_NAME,
        &a,
        real.backends,
        hooks,
        |s| emit("log", &s),
        Some(ctrl.question("confirm")),
    )?;
    if ctrl.stopped.get() {
        return Err("stopped".into());
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        emit("error", &e);
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::privacy::TargetBinding;

    #[test]
    fn selected_app_must_still_be_the_same_process() {
        let app = Selection {
            pid: 42,
            start_time: 7,
            label: "Editor".into(),
        };
        assert!(app.verify(Some(TargetBinding { pid: 42, start_time: 7 })).is_ok());
        for stale in [
            None,
            Some(TargetBinding { pid: 42, start_time: 8 }),
            Some(TargetBinding { pid: 41, start_time: 7 }),
        ] {
            assert!(app.verify(stale).is_err());
        }
    }
}
