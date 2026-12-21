//! The selected page endpoint stays on stdin, never in the process list.
#[cfg(target_os = "linux")]
fn main() -> Result<(), String> {
    use freefall_linux::cdp::CanvasSession;
    use std::io::{BufRead, Read, Write};
    let usage = "usage: tuxdive-canvas BROWSER_PID [--stream] < page-websocket-url.txt";
    let mut args = std::env::args().skip(1);
    let pid = args
        .next()
        .and_then(|s| s.parse().ok())
        .filter(|pid| *pid > 0)
        .ok_or(usage)?;
    let stream = match args.next().as_deref() {
        None => false,
        Some("--stream") if args.next().is_none() => true,
        _ => return Err(usage.into()),
    };
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut line = String::new();
    input
        .by_ref()
        .take(512)
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    let mut session = CanvasSession::connect(pid, line.trim_end_matches(['\r', '\n']))?;
    loop {
        let tree = session.observe()?;
        writeln!(output, "{tree}")
            .and_then(|_| output.flush())
            .map_err(|e| e.to_string())?;
        if !stream {
            break;
        }
        line.clear();
        match input.by_ref().take(3).read_line(&mut line).map_err(|e| e.to_string())? {
            0 => break,
            _ if matches!(line.as_str(), "\n" | "\r\n") => (),
            _ => return Err("expected a blank line for the next observation".into()),
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() -> Result<(), String> {
    Err("tuxdive-canvas needs Linux process identity checks".into())
}
