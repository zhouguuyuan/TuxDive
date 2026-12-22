<p align="center"><img src="docs/site/tuxdive.png" alt="" width="76"></p>
<h1 align="center">TuxDive</h1>
<p align="center"><strong>A desktop agent built for Linux.</strong><br>Describe a task in plain language. TuxDive finds the open app and previews actions without changing your desktop.</p>
<p align="center"><a href="https://zhouguuyuan.github.io/TuxDive/">Explore the workbench</a> · <a href="#build-on-linux">Build on Linux</a> · <a href="#performance">Performance</a> · <a href="docs/tuxdive-linux.md">Linux guide</a></p>

[![TuxDive’s GTK workbench with a task editor, dry run selected and a choice of sharing targets](docs/site/task.png)](https://zhouguuyuan.github.io/TuxDive/)

TuxDive specializes [Freefall](https://github.com/walidboulanouar/freefall) for Linux. Its GTK 4 workbench and Rust client use Linux accessibility events and native screen capture to shorten the wait between a window changing and the agent seeing it. Planning, decisions and safety checks follow upstream Freefall.

**Source preview for Linux x86_64.** The default branch is `linux-python-adaptation`. Upstream Freefall packages do not include this workbench.

## Build on Linux

Use a graphical session. Ubuntu with GNOME is the tested setup. Install **Python 3.11+** and [stable Rust with Cargo](https://rustup.rs/) (Rust 2024 edition), then install the system dependencies. On Ubuntu 24.04:

```bash
sudo apt install git build-essential pkg-config libclang-dev libpipewire-0.3-dev \
  python3-venv python3-gi gir1.2-gtk-4.0
```

```bash
git clone https://github.com/zhouguuyuan/TuxDive.git
cd TuxDive
make linux-app
.venv/bin/tuxdive
```

The first build downloads dependencies, creates `.venv`, and builds the session bridge and capture helper. To add a per-user launcher, run `make linux-desktop` and keep this checkout in place. [Build help and removal instructions](docs/tuxdive-linux.md#build-and-run)

## Try it without a model

1. Click **Load example** in the empty workbench. Check that **Offline demo** and **Simulated screen** appear.
2. Click **Start task** or press <kbd>Ctrl</kbd> + <kbd>Enter</kbd>. The built-in script returns a reply and simulated command receipts. It needs no gateway, API key or screen access.
3. Open **History** and expand the task. **Load** restores it to the editor without running it again.

| Read the reply and command receipts | Reopen the task from local history |
| --- | --- |
| [![Completed offline demo in the run log](docs/site/result.png)](docs/site/result.png) | [![Expanded task with saved reply and receipt counts](docs/site/history.png)](docs/site/history.png) |

Press <kbd>Enter</kbd> for a new line. With [local speech](docs/tuxdive-linux.md#local-speech) installed, dictate at the cursor or replace a selection, then undo the whole edit with <kbd>Ctrl</kbd> + <kbd>Z</kbd>. History keeps the last 100 tasks on this machine. Press <kbd>Ctrl</kbd> + <kbd>F</kbd> to search tasks, apps and replies, or combine a query with **Failed only**.

## What gets shared?

**Dry run is not offline.** Outside the offline demo, the workbench needs the Orchestra gateway that PraxisMesh runs on this machine (found with `praxismesh orchestra status`; override with `TUXDIVE_ORCHESTRA_URL=http://127.0.0.1:PORT`). The gateway can forward tasks, the names of your open apps and shared frames to paid remote models. Check the recipients and sharing scope before you consent.

| Mode | What the agent sees | What it can do |
| --- | --- | --- |
| Offline demo | Simulated screen | Run the built-in script without a model |
| Dry run (default) | Authorized screen or window | Preview commands without injecting input |
| Guide | Authorized screen or window | Explain the steps for you to follow |
| Background | The one open app matched to your task | Act in that app only, with a working system stop shortcut and safety checks |

Press <kbd>Esc</kbd> in the workbench or click **Stop** to interrupt a task. On Wayland, verify the window in the system sharing dialog. Full desktop control (Drive) is disabled. Live model calls, sharing consent and stop behavior still need [real-hardware verification](docs/tuxdive-linux.md#verification-status).

## Performance

Authorized screenshots are the baseline, including for games, canvases and apps without an accessibility tree. The Linux client adds structured reads and pixel reuse when available. The command-line client also accepts `--private pid:N` on X11 to view one app without an AT-SPI bus, provided XRes can verify its local process. Private mode never falls back to the whole screen. [Capture compatibility and limits](docs/tuxdive-linux.md#capture-compatibility)

- **Read and transmit only what changed.** In Dry run or Guide, when your task matches one open app, AT-SPI notifications identify controls to reread, while Linux process and D-Bus ownership checks keep the observation tied to that app. The client requests `ax.elements.delta` and sends sparse `base`/`changes` rows only after the Brain echoes that capability; numbering, order and safety state must remain stable, otherwise it sends a full table. Across 20 button renames in a synthetic 43-element GTK form, median structured read time was **1.52 ms** versus **9.42 ms** for a batched full read. [Same-window measurements against full reads and upstream Freefall](docs/tuxdive-linux.md#incremental-private-window-reads)
- **React to changes.** AT-SPI can signal that a control changed before the compositor delivers new pixels. The client checks for the new PipeWire frame rather than waiting for the next periodic capture. [Frame timing](docs/tuxdive-linux.md#wayland-frame-timing)
- **Scale directly from source pixels.** For synthetic 3840 × 2160 Wayland frames resized to 1280 × 720, median resize and JPEG time fell from **46.90 ms to 16.98 ms** in a same-binary comparison on December 20, 2026. The JPEG bytes were identical. A bounded row-striped rerun of the scaler cut 4K RGB 2× scaling from **5.060 ms to 2.456 ms** median, with byte-identical output. X11 full-screen ZPixmap and PipeWire now share the same strided `RawFrame` path; private X11 crops retain their black-backed safety canvas. [Method, P95 and reproduction](docs/tuxdive-linux.md#shared-linux-scaling-path)
- **Avoid encoding identical pixels twice.** Consecutive PipeWire publications can share a JPEG only after an exact layout and byte comparison, with the same owner, crop and width limit. For identical synthetic 1080p inputs, preparing a publication and its JPEG took **0.80 ms** instead of **8.64 ms** median. Each capture still sends a complete frame. [Reuse conditions and trade-offs](docs/tuxdive-linux.md#reusing-a-published-frame)
- **Copy and scale only changed rows when possible.** With no reader holding the prior frame, a 32×32 change on a synthetic 4K image took **14.04 ms** instead of **16.62 ms** median from publication through JPEG output. Held frames remain immutable. Full redraws can be slightly slower (**19.67 vs 19.37 ms** at 4K). [Local-change handling](docs/tuxdive-linux.md#local-change-handling)

These are component measurements, not a cross-platform ranking. An end-to-end comparison needs matched tasks, models, frame sizes and safety settings, with time to first useful action, completion time and success rate reported together.

## Development

```bash
.venv/bin/tuxdive --self-test                    # Offline GTK, session bridge and Brain
/usr/bin/python3 -I scripts/check-tuxdive-ui.py  # GTK interactions with temporary settings
```

<details>
<summary>Check Wayland capture separately with the Python CLI</summary>

The Linux Python CLI is dry-run only. X11 uses `mss`. Wayland uses ScreenCast and PipeWire for `run`, `bench capture` and local MCP. Use `make linux-portal` if you only need the capture helper.

```bash
.venv/bin/freefall doctor
.venv/bin/freefall bench capture -n 10
.venv/bin/freefall run --provider fake:demo --decider local --text hi
```

`doctor` does not open the picker. The other two commands may request a real screen. Keep `--capture-backend auto --display 0` and select a monitor for each session. These local checks do not upload frames. Restart after revoking access or changing resolution. There is no XWayland fallback. Linux refuses `--exclude-app`; use the Rust client for private window sharing.

For an interactive test, run `FREEFALL_TEST_WAYLAND=1 .venv/bin/python -m pytest -s tests/test_portal_capture.py::test_real_wayland`, choose a monitor and move a window for five seconds. The test checks for nonblack pixels and scene changes without saving or uploading frames.

</details>

[Linux guide](docs/tuxdive-linux.md) · [Rust client](clients/README.md#linux-client) · [Protocol](protocol/README.md) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md) · [Website](docs/website.md) · [MIT license](LICENSE)
