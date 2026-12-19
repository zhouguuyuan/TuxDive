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

## Experimental structured observation

Linux has no universal compositor API that exposes every application's internal DOM. Wayland deliberately keeps application contents opaque. Native GTK/Qt applications and browsers can expose semantics through AT-SPI2, while browser-only integrations can use a separately authorized CDP endpoint. These are not replacements for pixels in canvas/custom-rendered applications.

The observation-only benchmark uses the existing AT-SPI2 stack without changing Freefall's decision chain, sending input, sending pixels or calling a model:

```bash
/usr/bin/python3 -I scripts/bench_linux_observation.py --pid APP_PID -n 30
/usr/bin/python3 -I scripts/bench_linux_cdp.py -n 30
```

The Python AT-SPI benchmark only counts accessible nodes and roles. On a local synthetic GTK fixture (139 nodes, 53 actionable nodes, 20 snapshots), it measured median **64.3 ms** and p95 **85.9 ms**. The existing user-provided Wayland capture baseline was approximately **21.3 ms** grab plus **2.0 ms** JPEG encoding. Therefore a naive full AT-SPI tree walk is not automatically faster than capture; its advantage is lower payload and semantic targets, not necessarily lower per-snapshot latency.

### Rust 客户端的 AT-SPI 实测

```bash
clients/linux/scripts/bench_atspi.sh 31 13  # 采样次数、表单行数（各 1–100）
```

需要 Linux 图形会话、Cargo、`dbus-run-session`、`gdbus`、`at-spi2-core` 和系统 Python 的 GTK 3 绑定（`python3-gi`、`gir1.2-gtk-3.0`）。运行时会在当前显示器短暂显示合成窗口，请勿操作。脚本使用独立会话和无障碍总线，只读该窗口，不截图、不发输入、不调用模型。

- `full`：release 版 `read_tree`，含进程归属验证、属性、坐标、文本和树构建，不含编译、窗口启动、预热和后续元素表序列化。每轮计时后比对整棵树和对象顺序，空树、缺失测试控件或结果漂移会报错。
- `hits`：`AtspiAx::observe` 真正返回 `None` 的次数和耗时，未命中不计入，零命中显示 `null`。`change_seen_ms` 从通知合成窗口修改按钮到读取新标签，包含窗口轮询、事件递送和重新读取；不是单次 D-Bus 耗时。
- 保留 [zbus 的同一连接](https://docs.rs/zbus/5.13.2/zbus/blocking/connection/struct.Connection.html#method.inner)，用 [futures-util](https://docs.rs/futures-util/0.3.34/futures_util/future/fn.join_all.html)（MIT 或 Apache-2.0）按序收集每批最多 8 个同级节点。两者已在工作区锁定。先验证归属，再读状态和角色，密码节点不取文本、不下钻。不使用 [Cache.GetItems](https://gnome.pages.gitlab.gnome.org/at-spi2-core/devel-docs/doc-org.a11y.atspi.Cache.html)，因为它会在可见性与密码过滤前返回整棵应用树的名称、描述等属性，且仍缺坐标。

2026-12-18，13 行合成表单，51 个节点、43 个元素，每组 31 次。首次同窗顺序对照（旧版 → 新版）全量读取中位数 128.983 → 12.002 ms，P95 237.737 → 29.575 ms。新版从脚本独立复测为 19.550 / 145.348 ms（中位数 / P95），静态命中 31/31，命中中位数 0.700 ms，按钮更新在 72.666 ms 后可见。主机负载波动很大，不把这一次顺序对照的倍数当成稳定收益。以上不含截图、模型或执行耗时。

### 浏览器对照

The CDP benchmark launches an isolated synthetic Chromium profile and uses only `127.0.0.1`. On 2026-12-17, with 30 repetitions, three warm-up rounds and 138 AX nodes / 13 form rows, the measured steady-state results were:

| Read path | Payload median | Median | p95 |
| --- | ---: | ---: | ---: |
| `Accessibility.getFullAXTree` | 66,129 B | 3.951 ms | 5.084 ms |
| `DOMSnapshot.captureSnapshot` | 8,384 B | 0.849 ms | 1.021 ms |
| `Page.captureScreenshot` (browser-local JPEG control) | 35,998 B | 34.180 ms | 51.129 ms |

The one-time `Accessibility.enable` setup took 38.327 ms in this run; the Rust adapter now sends it only once per long-lived websocket instead of once per tree read. Its password filtering also pre-indexes protected backend node IDs once per DOM snapshot, avoiding a repeated document scan for every AX node. The high screenshot p95 occurred under a loaded host and is reported rather than discarded. `Page.captureScreenshot` is not the Wayland/PipeWire baseline and is only a browser-local control. No pixels, input or model calls were made. The result supports using a compact DOM snapshot as the browser fast path, while keeping AX for semantics and screenshot fallback for canvas/custom-rendered content.

The Linux client now has an event-coalesced AT-SPI observation fast path: a target-scoped event bit and a bounded two-second snapshot cache can make `ax.elements` send only the existing `unchanged: true` record. A cache hit is never used for a query or action; action paths re-read the live tree and retain `stale_target`, process start-time, password filtering and safety checks. If event subscription is unavailable, the client fails open to a fresh tree read rather than reusing stale data.

`clients/linux/src/cdp.rs` is a read-only CDP adapter for a caller that has already selected and PID-bound a browser target. It accepts only a concrete loopback `ws://` endpoint, maps CDP AX nodes plus DOM layout into the existing `AxNode` shape, drops ignored nodes and password values, and never evaluates JavaScript or dispatches browser actions. It is deliberately not an automatic remote-debugging-port scanner or an action backend; production actions remain on the existing AT-SPI path until browser-window coordinate calibration is verified.

This benchmark is not a product execution mode yet. The normal path remains: one user sentence → the unchanged Freefall planner/decider/safety/executor chain → Linux client action. Structured observation remains an input-side optimization and does not introduce a new Brain or command protocol.

## Linux `open` command

`open "Name"` resolves a desktop entry (`$XDG_DATA_HOME/applications`, `~/.local/share/flatpak/exports/share/applications`, `/var/lib/flatpak/exports/share/applications`, `$XDG_DATA_DIRS/applications`) or a folder name/path (`~/Downloads`, `home`, `desktop`, …), or validates an `http://`, `https://`, `mailto:` link (draft only) and launches through `gio launch`/`gtk-launch`/`xdg-open` without a shell. Other schemes, userinfo, malformed escapes and control characters are refused. In private mode only the target app is allowed. The brain's decision-chain source (prompt, planner and decider loop, session hints) is kept identical to upstream Freefall; the Linux client only implements the `open` command it can receive.

## Local speech

```bash
uv pip install --python .venv/bin/python -e '.[dev,voice,local-stt]'
.venv/bin/freefall speech-model install whisper:small
```

Models are verified and stored under `~/.freefall/models`. Dictation and transcription stay local; TTS uses the system `spd-say`. Live duplex voice conversation is not wired into the GTK front end yet.

## Verified and unverified

Verified locally: Rust `freefall-client-core` and `freefall-linux` unit tests, Python Orchestra/provider/desktop/prompt tests, `ruff`, `tuxdive --self-test` (offline demo end to end through bridge and UI), `freefall.desktop status` against the local gateway's model list.

Not yet verified on real hardware: real Orchestra model turns, real Portal share/confirmation/stop flows through the GTK app, real microphone dictation and Whisper output, `spd-say` playback, and real `open` launches on a live desktop. Still missing versus the macOS app: live voice conversation, on-screen drawing overlay, image clipboard (`copy X Y W H`), updater UI, shortcut recorder and model/key management UI.
