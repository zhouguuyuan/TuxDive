//! Read a single page endpoint from stdin so it never appears in the process list.
#[cfg(target_os = "linux")]
fn main() -> Result<(), String> {
    use std::io::{BufRead, Read};
    let mut args = std::env::args().skip(1);
    let pid = args
        .next()
        .and_then(|s| s.parse().ok())
        .filter(|pid| *pid > 0 && args.next().is_none())
        .ok_or("usage: tuxdive-canvas BROWSER_PID < page-websocket-url.txt")?;
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .take(512)
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    let tree = freefall_linux::cdp::read_page(pid, line.trim_end_matches(['\r', '\n']))?;
    println!("{tree}");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() -> Result<(), String> {
    Err("tuxdive-canvas needs Linux process identity checks".into())
}
