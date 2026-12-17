//! `open "name"` on Linux: open an app or folder, or a validated http, https
//! or mailto link, through the desktop's own launchers (`gio launch`,
//! `xdg-open`). Never runs a shell; the model's text is only a name looked up
//! in XDG application directories or a link checked against the same rules as
//! the macOS client and the Python `open_links` module.
//!
//! Dry-run resolves the target and reports its kind without launching it.
//! Background mode has no way to open an app without possibly raising it on
//! Linux; the caller's mode gate and target check still apply.

use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use freefall_client_core::backend::Opened;
use freefall_client_core::protocol::Mode;

const MAX_DESKTOP_BYTES: u64 = 64 * 1024;
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(5);
const REFUSED: &str = "open_scheme_refused: use an HTTP or HTTPS link or a mailto draft";
const INVALID: &str = "open_invalid_url: check the address and encode spaces as %20";

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Link { url: String, kind: &'static str },
    Folder { path: String },
    App { desktop: PathBuf, id: String, name: String },
}

impl Target {
    fn kind(&self) -> &'static str {
        match self {
            Target::Link { kind, .. } => kind,
            Target::Folder { .. } => "folder",
            Target::App { .. } => "app",
        }
    }
}

/// Resolve and, outside dry-run, open `name`.
pub fn open(name: &str, mode: Mode) -> Result<Opened, String> {
    if mode == Mode::Guide {
        return Err("bad_command: guide mode never acts".into());
    }
    let target = resolve(name)?;
    let kind = target.kind();
    if mode == Mode::DryRun {
        return Ok(Opened {
            via: "dry-run",
            kind,
            opened_app: None,
        });
    }
    match &target {
        Target::Link { url, .. } => launch("xdg-open", &[url])?,
        Target::Folder { path } => launch("xdg-open", &[path])?,
        Target::App { desktop, id, name } => {
            let path = desktop.to_str().ok_or("open_not_found")?;
            match launch("gio", &["launch", path]) {
                Ok(()) => {}
                Err(err) if err == "open_launch_unavailable" => launch("gtk-launch", &[id])?,
                Err(err) => return Err(err),
            }
            return Ok(Opened {
                via: "workspace",
                kind,
                opened_app: (mode == Mode::Drive).then(|| name.clone()),
            });
        }
    }
    Ok(Opened {
        via: "workspace",
        kind,
        opened_app: None,
    })
}

fn resolve(name: &str) -> Result<Target, String> {
    let n = name.trim();
    if n.is_empty() || n.chars().any(char::is_control) {
        return Err("open_not_found".into());
    }
    if let Some(kind) = link_kind(n)? {
        return Ok(Target::Link {
            url: n.to_string(),
            kind,
        });
    }
    let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let dirs = app_dirs(&home);
    resolve_local_in(n, &home, &dirs).ok_or_else(|| "open_not_found".into())
}

/// `Some("draft" | "url")` for a validated link, `None` for a plain name.
fn link_kind(text: &str) -> Result<Option<&'static str>, String> {
    let Some(colon) = text.find(':') else { return Ok(None) };
    let scheme = &text[..colon];
    let mut chars = scheme.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '.' || c == '-')
    {
        return Ok(None);
    }
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "mailto") {
        return Err(REFUSED.into());
    }
    validate_link(text).map_err(|_| INVALID.to_string())?;
    Ok(Some(if scheme == "mailto" { "draft" } else { "url" }))
}

fn validate_link(text: &str) -> Result<(), ()> {
    if text.chars().count() > 200
        || text
            .chars()
            .any(|c| matches!(c, '\\' | '"' | '<' | '>' | ' ') || c.is_control())
    {
        return Err(());
    }
    // Percent escapes must be complete and must not decode to a control byte.
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(());
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| ())?;
            let byte = u8::from_str_radix(hex, 16).map_err(|_| ())?;
            if byte < 0x20 || byte == 0x7f {
                return Err(());
            }
            decoded.push(byte);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    if std::str::from_utf8(&decoded).is_err() {
        return Err(());
    }
    if let Some(rest) = text.strip_prefix("mailto:") {
        if rest.starts_with("//") || rest.contains('#') {
            return Err(());
        }
        let (address, query) = match rest.split_once('?') {
            Some((a, q)) => (a, Some(q)),
            None => (rest, None),
        };
        email(address).ok_or(())?;
        if let Some(q) = query {
            for field in q.split('&') {
                let (key, value) = field.split_once('=').ok_or(())?;
                if !matches!(key.to_ascii_lowercase().as_str(), "subject" | "body") || value.is_empty() {
                    return Err(());
                }
            }
        }
        return Ok(());
    }
    let rest = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))
        .ok_or(())?;
    let authority = rest.split(['/', '?', '#']).next().filter(|a| !a.is_empty()).ok_or(())?;
    if authority.contains('@') || authority.contains('%') {
        return Err(());
    }
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let end = bracketed.find(']').ok_or(())?;
        let host = &bracketed[..end];
        let after = &bracketed[end + 1..];
        let port = if after.is_empty() {
            None
        } else {
            Some(after.strip_prefix(':').ok_or(())?)
        };
        (host, port)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        (host, Some(port))
    } else {
        (authority, None)
    };
    if host.is_empty() {
        return Err(());
    }
    if let Some(port) = port {
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return Err(());
        }
        match port.parse::<u32>() {
            Ok(1..=65535) => {}
            _ => return Err(()),
        }
    }
    Ok(())
}

fn email(address: &str) -> Option<()> {
    let (local, domain) = address.split_once('@')?;
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return None;
    }
    if local
        .chars()
        .any(|c| matches!(c, '@' | '/' | ':' | ',' | ';' | '?' | '&' | '%') || c.is_whitespace() || c.is_control())
    {
        return None;
    }
    if !domain
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
    {
        return None;
    }
    Some(())
}

fn app_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    match env::var_os("XDG_DATA_HOME") {
        Some(x) if !x.is_empty() => dirs.push(PathBuf::from(x).join("applications")),
        _ => dirs.push(home.join(".local/share/applications")),
    }
    dirs.push(home.join(".local/share/flatpak/exports/share/applications"));
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    let data = env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    for dir in data.split(':').filter(|d| !d.is_empty()) {
        dirs.push(PathBuf::from(dir).join("applications"));
    }
    dirs
}

fn is_folder(path: &Path) -> bool {
    fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
}

fn home_folder(name: &str) -> Option<&'static str> {
    Some(match name.to_ascii_lowercase().as_str() {
        "home" | "home folder" => "",
        "desktop" => "Desktop",
        "documents" => "Documents",
        "downloads" => "Downloads",
        "pictures" => "Pictures",
        "music" => "Music",
        "videos" | "movies" => "Videos",
        "public" => "Public",
        "templates" => "Templates",
        _ => return None,
    })
}

fn resolve_local_in(name: &str, home: &Path, dirs: &[PathBuf]) -> Option<Target> {
    if name.starts_with('/') || name == "~" || name.starts_with("~/") {
        let raw = if let Some(rest) = name.strip_prefix('~') {
            home.join(rest.trim_start_matches('/'))
        } else {
            PathBuf::from(name)
        };
        let path = clean_path(&raw);
        if is_folder(&path) {
            return Some(Target::Folder {
                path: path.to_string_lossy().into_owned(),
            });
        }
        return None;
    }
    if let Some(sub) = home_folder(name) {
        let path = if sub.is_empty() {
            home.to_path_buf()
        } else {
            home.join(sub)
        };
        if is_folder(&path) {
            return Some(Target::Folder {
                path: path.to_string_lossy().into_owned(),
            });
        }
    }
    if name.contains('/') {
        return None;
    }
    find_app(name, dirs)
}

/// Remove `.` and `..` components lexically (the macOS client standardizes
/// the same way); the path is only opened after the folder check.
fn clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        use std::path::Component::*;
        match part {
            CurDir => {}
            ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn desktop_info(path: &Path) -> Option<(String, bool)> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_DESKTOP_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut entry = false;
    let mut hidden = false;
    let mut name: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            // Only the main section: stop at the next one (actions, etc.).
            if entry {
                break;
            }
            entry = line == "[Desktop Entry]";
            continue;
        }
        if !entry {
            continue;
        }
        if let Some(v) = line.strip_prefix("Name=")
            && name.is_none()
        {
            let v = v.trim();
            if !v.is_empty() {
                name = Some(v.to_string());
            }
        } else if line == "Hidden=true" {
            hidden = true;
        }
    }
    name.map(|n| (n, hidden))
}

fn desktop_id(dir: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(dir).ok()?;
    let id = rel.to_string_lossy().trim_end_matches(".desktop").to_string();
    if id.is_empty() {
        return None;
    }
    Some(id.replace('/', "-"))
}

fn find_app(name: &str, dirs: &[PathBuf]) -> Option<Target> {
    let want = name.trim().trim_end_matches(".desktop").to_ascii_lowercase();
    if want.is_empty() {
        return None;
    }
    let mut by_name: Option<Target> = None;
    for dir in dirs {
        let Ok(read) = fs::read_dir(dir) else { continue };
        let mut paths: Vec<PathBuf> = read
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("desktop"))
            .collect();
        paths.sort();
        for path in paths {
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let Some((display, hidden)) = desktop_info(&path) else {
                continue;
            };
            if hidden {
                continue;
            }
            let Some(id) = desktop_id(dir, &path) else { continue };
            let stem_match = stem.eq_ignore_ascii_case(&want);
            let display_match = display.eq_ignore_ascii_case(&want);
            let target = Target::App {
                desktop: path,
                id,
                name: display,
            };
            if stem_match {
                return Some(target);
            }
            if by_name.is_none() && display_match {
                by_name = Some(target);
            }
        }
    }
    by_name
}

fn launch(program: &str, args: &[&str]) -> Result<(), String> {
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err("open_launch_unavailable".into());
        }
        Err(err) => return Err(format!("open_failed: {err}")),
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err("open_failed".into())
                };
            }
            Ok(None) if start.elapsed() < LAUNCH_TIMEOUT => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("open_timeout".into());
            }
            Err(err) => return Err(format!("open_failed: {err}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_tree() -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "tuxdive-launch-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let apps = root.join("apps");
        fs::create_dir_all(&apps).unwrap();
        fs::create_dir_all(root.join("Downloads")).unwrap();
        (root, apps)
    }

    #[test]
    fn links_are_validated_like_the_other_clients() {
        assert_eq!(link_kind("https://example.com/a?b=1"), Ok(Some("url")));
        assert_eq!(link_kind("http://127.0.0.1:8080/x"), Ok(Some("url")));
        assert_eq!(link_kind("mailto:me@example.com?subject=hi"), Ok(Some("draft")));
        assert_eq!(link_kind("Notes"), Ok(None));
        assert_eq!(link_kind("file:///etc/passwd"), Err(REFUSED.into()));
        assert_eq!(link_kind("javascript:alert(1)"), Err(REFUSED.into()));
        assert_eq!(link_kind("https://user@example.com"), Err(INVALID.into()));
        assert_eq!(link_kind("https://example.com/%zz"), Err(INVALID.into()));
        assert_eq!(link_kind("https://example.com/%0a"), Err(INVALID.into()));
        assert_eq!(link_kind("https://example.com:99999"), Err(INVALID.into()));
        assert_eq!(link_kind("https:///path"), Err(INVALID.into()));
        assert_eq!(link_kind("mailto:a@b.com?cc=x@y.com"), Err(INVALID.into()));
        assert_eq!(link_kind("mailto://a@b.com"), Err(INVALID.into()));
        assert_eq!(link_kind("https://example.com/has space"), Err(INVALID.into()));
    }

    #[test]
    fn home_folders_and_desktop_files_resolve() {
        let (root, apps) = temp_tree();
        fs::write(
            apps.join("org.example.Editor.desktop"),
            "[Desktop Entry]\nType=Application\nName=Example Editor\nExec=true\n[Desktop Action]\nName=Wrong\n",
        )
        .unwrap();
        fs::write(
            apps.join("Hidden.desktop"),
            "[Desktop Entry]\nName=Hidden\nHidden=true\n",
        )
        .unwrap();
        let dirs = vec![apps];
        assert_eq!(
            resolve_local_in("Downloads", &root, &dirs),
            Some(Target::Folder {
                path: root.join("Downloads").to_string_lossy().into_owned()
            })
        );
        assert_eq!(
            resolve_local_in("~", &root, &dirs),
            Some(Target::Folder {
                path: clean_path(&root).to_string_lossy().into_owned()
            })
        );
        match resolve_local_in("example editor", &root, &dirs) {
            Some(Target::App { id, name, .. }) => {
                assert_eq!(id, "org.example.Editor");
                assert_eq!(name, "Example Editor");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(resolve_local_in("Hidden", &root, &dirs).is_none());
        assert!(resolve_local_in("No Such App", &root, &dirs).is_none());
        // A file is not a folder.
        assert!(resolve_local_in(root.to_str().unwrap(), &root, &dirs).is_some());
        fs::write(root.join("file.txt"), "x").unwrap();
        assert!(resolve_local_in(root.join("file.txt").to_str().unwrap(), &root, &dirs).is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn dry_run_reports_the_kind_without_launching() {
        let kind = open("https://example.com", Mode::DryRun).unwrap();
        assert_eq!(
            kind,
            Opened {
                via: "dry-run",
                kind: "url",
                opened_app: None
            }
        );
        assert!(open("file:///etc/passwd", Mode::DryRun).is_err());
        assert!(open("Not an installed app", Mode::DryRun).is_err());
        assert!(open("Notes", Mode::Guide).is_err());
    }
}
