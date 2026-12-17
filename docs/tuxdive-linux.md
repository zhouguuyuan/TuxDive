# TuxDive on Linux

TuxDive keeps Freefall's brain, wire protocol, safety gates and planner/decider split and adapts the platform to Linux. The GTK 4 front end starts its own authenticated brain on loopback and talks to the local Orchestra gateway.

## What runs where

- **Brain**: `freefall/` (unchanged Freefall protocol, default dry-run, owner-token HMAC proof, dangerous-action confirmation, kill switch).
- **Planner (Super)**: `orchestra:super` → `agentos-superior` through the local Orchestra Anthropic-compatible gateway.
- **Fast decisions (Sub)**: `structured:orchestra:sub` → `agentos-subordinate`.
- **Client bridge**: `tuxdive-session` (Rust; wraps `freefall-client-core` and `freefall-linux`).
- **Front end**: `scripts/tuxdive.py` installed as `.venv/bin/tuxdive` (GTK 4 with the system PyGObject).

The gateway URL is discovered from `orchestra url` or `TUXDIVE_ORCHESTRA_URL` and must be `http://127.0.0.1:PORT`. No API key is stored or sent by the front end. A local gateway does not mean inference is local: tasks and shared frames can be forwarded to remote models and incur cost.

## Build and run

Requirements: Linux x86_64 (Ubuntu/GNOME tested), Rust, pkg-config, libclang and PipeWire development headers (`build-essential pkg-config libclang-dev libpipewire-0.3-dev`), `python3-gi` and `gir1.2-gtk-4.0` for the system Python, and the project `.venv`.

```bash
make linux-app        # builds and installs freefall-portal, tuxdive-session, tuxdive
.venv/bin/tuxdive     # start the GTK front end
.venv/bin/tuxdive --self-test   # offline demo: Brain + bridge + UI, no model or screen
make linux-desktop    # optional per-user .desktop launcher
```

On a build machine without network, run the Cargo commands with `CARGO_NET_OFFLINE=true cargo build --offline --locked ...` after satisfying dependencies.

```bash
.venv/bin/python -I -m freefall.desktop status   # local gateway/speech diagnostics, sends nothing
```

## Front end tabs

- **Task**: pick dry-run, guide, background or the offline demo; width and optional target app/pid; live log; share and per-action confirmation prompts; stop by button, Esc or the session stop shortcut.
- **History**: last 100 task results stored in `${XDG_DATA_HOME:-~/.local/share}/tuxdive/history.json`; reload fills the task form, delete/clear are local.
- **Voice and notes**: download/remove a local Whisper model, run an 8-second local dictation that only fills the task box, optional `spd-say` speech of replies, and per-app notes (`freefall notes`).
- **Settings**: roles, cost/privacy disclosure, stop shortcut and shortcuts, reset defaults. Settings live in `${XDG_CONFIG_HOME:-~/.config}/tuxdive/settings.json`.
- **Diagnostics**: checks local binaries and runs `freefall.desktop status` (loopback `/v1/models` only).

## Modes and safety

- `dry-run` is the default and never injects input.
- `guide` only explains steps.
- `background` targets one named app or `pid:N` and requires the system stop shortcut; input goes through the client safety gates.
- `demo` uses the built-in fake screen and scripted demo planner.
- **Drive is refused** until full-screen sharing consent, takeover/held-input release and double-ended owner checks are accepted on real hardware. The app does not offer it.

Real screen sharing goes through the GNOME ScreenCast portal on Wayland; refusal or revocation stops the run, and XWayland black frames are not treated as success. Model output and logs are never accepted as consent answers.

## Linux `open` command

`open "Name"` resolves a desktop entry (`$XDG_DATA_HOME/applications`, `~/.local/share/flatpak/exports/share/applications`, `/var/lib/flatpak/exports/share/applications`, `$XDG_DATA_DIRS/applications`) or a folder name/path (`~/Downloads`, `home`, `desktop`, …), or validates an `http://`, `https://`, `mailto:` link (draft only) and launches through `gio launch`/`gtk-launch`/`xdg-open` without a shell. Other schemes, userinfo, malformed escapes and control characters are refused. In private mode only the target app is allowed. The brain prompt on Linux tells the planner to use `open` instead of the Super key/app search.

## Local speech

```bash
uv pip install --python .venv/bin/python -e '.[dev,voice,local-stt]'
.venv/bin/freefall speech-model install whisper:small
```

Models are verified and stored under `~/.freefall/models`. Dictation and transcription stay local; TTS uses the system `spd-say`. Live duplex voice conversation is not wired into the GTK front end yet.

## Verified and unverified

Verified locally: Rust `freefall-client-core` and `freefall-linux` unit tests, Python Orchestra/provider/desktop/prompt tests, `ruff`, `tuxdive --self-test` (offline demo end to end through bridge and UI), `freefall.desktop status` against the local gateway's model list.

Not yet verified on real hardware: real Orchestra model turns, real Portal share/confirmation/stop flows through the GTK app, real microphone dictation and Whisper output, `spd-say` playback, and real `open` launches on a live desktop. Still missing versus the macOS app: live voice conversation, on-screen drawing overlay, image clipboard (`copy X Y W H`), updater UI, shortcut recorder and model/key management UI.
