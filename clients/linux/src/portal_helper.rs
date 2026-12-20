//! Capture-only bridge for the Python CLI. One session, one monitor, no input devices.
//! Each request byte asks for the latest frame. No queue of old frames can accumulate.

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{self, Read, Write};

    use freefall_linux::pixels::to_rgb;
    use freefall_linux::portal_dbus::{FrameSource, Portal};
    use freefall_linux::pw::PipeWireFrames;

    let mut session = Portal::connect()?.start(false, false)?;
    let fd = session.fd.take().ok_or("no PipeWire remote")?;
    let frames = PipeWireFrames::start(fd, &session.stream)?;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut request = [0];
    while input.read(&mut request)? == 1 && request == [1] {
        let published = frames.latest().ok_or("screen sharing stopped")?;
        let f = published.raw();
        let rgb = to_rgb(&f.data, f.width, f.height, f.stride, f.format)?;
        output.write_all(&f.width.to_be_bytes())?;
        output.write_all(&f.height.to_be_bytes())?;
        output.write_all(&rgb)?;
        output.flush()?;
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("The ScreenCast portal requires Linux");
    std::process::exit(2);
}
