# TuxDive on Linux

TuxDive is optimized for Linux desktops. It preserves Freefall's Brain, communication protocol, separation of planning and decision-making, and safety checks, while using AT-SPI events, PipeWire frames, and native window interfaces to reduce waiting time. The GTK 4 frontend starts an authenticated Brain on the local loopback address; the offline demo does not require an Orchestra gateway.

[Back to the project README](../README.md)

## Component responsibilities

- **Brain**: `freefall/` (uses the existing Freefall wire protocol; defaults to dry-run; uses owner-token HMAC proof, dangerous-operation confirmation, and an emergency-stop switch).
- **Planner (Super)**: calls `orchestra:super` → `agentos-superior` through a local Orchestra gateway that implements the Anthropic-compatible API.
- **Fast decisions (Sub)**: `structured:orchestra:sub` → `agentos-subordinate`.
- **Client bridge**: Rust program `tuxdive-session`, wrapping `freefall-client-core` and `freefall-linux`.
- **Frontend**: `scripts/tuxdive.py`, installed as `.venv/bin/tuxdive`; uses system Python's GTK 4 and PyGObject.

The gateway address comes from `praxismesh orchestra status` (falling back to `orchestra url` only when PraxisMesh is not installed) or `TUXDIVE_ORCHESTRA_URL`, and must be `http://127.0.0.1:PORT`. The frontend does not store or send API keys. A local gateway does not mean inference runs locally: tasks and shared frames may be forwarded to remote models and incur costs.

## Build and run

Dependencies: Linux x86_64 (tested on Ubuntu/GNOME), Rust, pkg-config, libclang, PipeWire development headers (`build-essential pkg-config libclang-dev libpipewire-0.3-dev`), and the system Python packages `python3-gi` and `gir1.2-gtk-4.0`. `make linux-app` creates the project `.venv` automatically (preferring `uv`, otherwise using `python3 -m venv`) and installs the `.[dev]` dependencies there.

```bash
make linux-app        # Build and install freefall-portal, tuxdive-session, and tuxdive
.venv/bin/tuxdive     # Launch the GTK frontend
.venv/bin/tuxdive --self-test   # Offline demo: Brain, bridge, and UI; no model calls or screen sharing
make linux-desktop    # Optional: install a .desktop launcher for the current user
```

On an offline build host, prepare dependencies first, then use `CARGO_NET_OFFLINE=true cargo build --offline --locked ...` for Cargo build commands.

If compiling `libspa-sys` reports `ar: ... invalid choice: 'cq'`, use `type -a ar` to check for a command with the same name. After confirming `/usr/bin/ar --version` reports GNU Binutils, run `AR=/usr/bin/ar make linux-app`; changing the system PATH is not required.

```bash
.venv/bin/python -I -m freefall.desktop status   # Check the local gateway and voice configuration; sends no data
```

## GTK workbench

![TuxDive dark workbench: task input, run mode, sharing target, and offline example](site/task.png)

On first use, click **Load example**, then **Start task**. The offline demo displays only a “Simulated screen”; it does not share the screen or call a model. When switching to a real mode, the UI shows the previously entered goal again; verify the target and cost notice. Click the pixel count to the right of “New task” to adjust screenshot width.

Press `Enter` in the task field to add a line break, `Tab` to move to the next control, or `Ctrl+Enter` to start the task. Long lines wrap automatically, and the task field grows with its content; after it reaches the limit, scroll inside the field. Leading and trailing whitespace is removed on submission, but blank lines between paragraphs and indentation are preserved. Press `Esc` or click **Stop** in the top bar to cancel a running task. In a narrow or short window, the sidebar collapses to icons; hover to see their names. If the task is empty or a background operation has no target, focus moves to the relevant input field. Prompts appear only in the input area; they do not start a session or write to the run history.

The run history shows a summary of replies, service disclosures, errors, and command acknowledgements by default. Select **Technical details** to view session IDs, status, and individual acknowledgements for successful commands. Scrolling up pauses automatic following; return to the bottom to resume. An acknowledgement reports only the command's return result; a successful dry run does not mean an operation was performed on the desktop. When the activity log is longer than one screen, click **Latest reply** or **Latest error** to jump to the relevant event; the buttons are hidden when no such event exists. The search range starts after the display was last cleared. The UI uses native GTK [TextMark](https://docs.gtk.org/gtk4/class.TextMark.html) markers for protocol-event boundaries and shares one text buffer with [TextTag](https://docs.gtk.org/gtk4/class.TextTag.html). Expanding technical details does not change the jump target, and there is no need to search the assistant's response for error keywords.

To find text in **Activity**, click the magnifying glass or press `Ctrl+F` on the Workbench. The first match is selected. Press `Enter` or `Shift+Enter` in the search field to cycle forward or backward. Only visible text is searched; turn on **Technical details** to include hidden receipts. New lines can satisfy a search that had no matches without moving an existing selection. Click the magnifying glass again to close the search. `Esc` closes it when idle, but always stops a running task first. **Clear** resets the search and log, not saved history.

The search uses GTK 4's [visible-only text search](https://docs.gtk.org/gtk4/method.TextIter.forward_search.html) on the existing buffer. This keeps the workbench on its existing [GTK](https://github.com/GNOME/gtk) runtime (LGPL-2.1-or-later) without adding [GtkSourceView](https://github.com/GNOME/gtksourceview) and a separate source editor buffer for a read-only log.

In a graphical desktop session, run `/usr/bin/python3 -I scripts/check-tuxdive-ui.py` to check navigation, settings, history loading, shortcuts, activity search and scrolling, and authorization default-deny behavior with temporary configuration. Run `.venv/bin/tuxdive --self-test` to check the installed offline session without writing normal settings or history. To retest themes, set `GTK_THEME=Adwaita`, `GTK_THEME=Adwaita:dark`, or `GTK_THEME=HighContrast` before the command.

The History page searches local tasks, application names, or saved replies with `Ctrl+F`; English search is case-insensitive. The **Failed only** filter shows sessions that failed or contain failed acknowledgements, and can be combined with a keyword. Expand a record to see the counts of successful and failed acknowledgements received in that session. Older records without counts are filtered only by their saved status; the UI does not infer zero failures. Changing filters preserves expanded records. **Clear history** is unavailable while searching or filtering. This reuses GTK's native [ListBox filtering](https://docs.gtk.org/gtk4/method.ListBox.set_filter_func.html) without copying or reordering records. When no task is running, `Esc` in the search field clears the search; while a task is running, it stops the task instead.

To inspect the installed version's real window, run `/usr/bin/python3 -I scripts/check-tuxdive-ui.py --preview /tmp/tuxdive-preview`, using a directory that does not already exist. The command runs one offline demo with temporary configuration and history and generates `task.png`, `result.png`, `history.png` with an expanded reply, plus `voice.png`, `settings.png`, `diag.png`, and the narrow-window `compact.png`. Opening the Voice & notes or Diagnostics page does not start recording or diagnostics. The command renders only the GTK window it creates; it does not capture the desktop. Keep the window visible; Wayland may pause drawing for obscured windows. The script uses the [GDK frame clock](https://docs.gtk.org/gdk4/signal.FrameClock.after-paint.html) and widget dimensions to determine when drawing is complete; timeouts report the stage and frame number.

`make linux-app` installs styles and icons under `.venv/share/tuxdive/`. Optional `make linux-desktop` installs `applications/io.github.tuxdive.Desktop.desktop` under `${XDG_DATA_HOME:-~/.local/share}`, along with the matching color icon and `-symbolic` icon under `icons/hicolor/{scalable,symbolic}/apps/`. Delete those three files to remove the desktop launcher without affecting settings or history. The older `tuxdive.desktop` is not removed automatically.

The layout follows the [GNOME sidebar guidelines](https://developer.gnome.org/hig/patterns/nav/sidebars.html), using GTK 4 Stack and grouped buttons without an additional [libadwaita](https://gnome.pages.gitlab.gnome.org/libadwaita/doc/1-latest/class.NavigationSplitView.html) dependency. The task field uses GTK [TextView](https://docs.gtk.org/gtk4/class.TextView.html) and [ScrolledWindow](https://docs.gtk.org/gtk4/class.ScrolledWindow.html), rather than a single-line Entry, with no additional editor required. Action icons refer to the [system theme](https://github.com/GNOME/adwaita-icon-theme/) by name; no third-party icons are bundled. The launcher uses an original combined T and D mark, with a separately drawn 16-pixel monochrome version. The sidebar uses five original line icons, colored by GTK according to theme and selection state. The design follows the [GNOME app icon guidelines](https://developer.gnome.org/hig/guidelines/app-icons.html) and [UI icon guidelines](https://developer.gnome.org/hig/guidelines/ui-icons.html).

### Sidebar pages

- **Workbench**: Choose dry-run, guide, background operation, or offline demo; set the screenshot width (TuxDive picks the app from the task text); view live history; handle sharing and per-action confirmation prompts; stop using the button, `Esc`, or the session emergency-stop shortcut.
- **History**: The most recent 100 tasks are stored in `${XDG_DATA_HOME:-~/.local/share}/tuxdive/history.json`. Expand a record to see the full task, target application, and up to the five most recently saved replies or errors; text can be selected and copied. Viewing a record does not start a task; **Load** only fills the form. If loading would overwrite edited but unsubmitted task text, the UI asks first. Replacing or deleting an individual record and clearing all records are canceled by default. A deletion updates the list only after the local history has been written successfully. If saving a new record fails, it remains in the current window and refresh is disabled; check disk space and directory permissions, then click **Retry save** before closing the window. This page uses native GTK [Expander](https://docs.gtk.org/gtk4/class.Expander.html) widgets and creates result controls only when expanded.
- **Voice & notes**: Place the cursor where text should be inserted, or select text to replace, then click the microphone to dictate for 8 seconds. Speech recognition runs locally and does not automatically start a task. If canceled, if recognition fails, or if no speech is recognized, the original text remains unchanged. Press `Ctrl+Z` after dictation to undo the entire edit; this uses GTK [TextBuffer user-action grouping](https://docs.gtk.org/gtk4/method.TextBuffer.begin_user_action.html) without saving a separate draft copy. This page can also download or remove the local Whisper model, enable reply read-aloud through `spd-say`, or manage application notes (`freefall notes`).
- **Settings**: View model roles, cost and privacy information, emergency stop and shortcuts, or restore defaults. Configuration is stored in `${XDG_CONFIG_HOME:-~/.config}/tuxdive/settings.json`. Options are saved when changed. If a settings or history write fails, the workbench shows unsaved items at the top. **Retry save** retries only failed items; if anything remains unsaved, closing the window is canceled by default.
- **Diagnostics**: Check local binaries and run `freefall.desktop status` (queries only `/v1/models` on the loopback address).

## Modes and safety

- **Offline demo (`demo`)**: Uses the built-in simulated screen and scripted demo planner. It does not share the real screen, call a model, or send desktop input.
- **Dry run (`dry-run`)**: The default mode; does not inject keyboard or mouse input. Acknowledgements report command return results, not that an operation was performed on the real desktop.
- **Guide (`guide`)**: Explains operation steps without performing them.
- **Background (`background`)**: Targets the one open application matched to the task and requires the system emergency-stop shortcut to be available; input must still pass the client safety gate. This is distinct from both the offline demo and dry run.
- **Drive**: The system rejects Drive until full-screen sharing authorization, held-input takeover/release, and owner checks at both ends have been verified on real hardware. The GTK app does not currently offer this mode.

### Automatic app selection

Describe the task, for example “Summarize this web page”. With one recognized browser open, TuxDive matches it locally without a model call for app selection. English and Chinese phrases for web pages, email, spreadsheets and other common tasks work without an app name. TuxDive checks open apps by process and accessibility name, filtering desktop components such as `gnome-shell`, input methods and portals.

If local clues conflict or do not identify one app, the decider's Sub model (`orchestra:sub`) can receive the task and a numbered list of open app names **before screen sharing**. This step sends no PIDs, window titles or pixels. The model replies only `{"app": N, "confidence": C}`, where `0` means no single app fits. The number must identify one instance; confidence below 0.8 is rejected, and any other reply stops the task with an error instead of guessing. Asking for a number and one confidence instead of a probability for every option cut the median selection time from **5.29 to 3.83 s** in 5 alternating pairs on December 23, 2026 (same task, gateway and open apps; all 10 picked the same app). The session rechecks the PID and process start time. Without a match, Background stops; Dry run and Guide can request screen sharing instead.

**Startup measurements.** On December 22, 2026, overlapping discovery and server imports reduced median time from starting the Brain to receiving its port and matched app from **490 to 365 ms** in 10 alternating pairs against `903c511`. Both versions used a fresh Python process, the same browser process, live gateway discovery and a locally matched browser task. This excludes sharing, planning and execution.

On December 23, discovery moved ahead of the `asyncio` import using a [single worker](https://docs.python.org/3/library/concurrent.futures.html#threadpoolexecutor). Real tasks preload the HTTP module while waiting. TuxDive does not cache the address across launches: in a simulated switch, the old gateway still listed both roles, so a model-list probe would have kept using the wrong instance. In a separate 12-pair comparison against `62af93b`, startup medians were **457 vs 411 ms**. The new version was faster in 10 pairs; the median paired saving was **13 ms**, and the slowest start increased from 575 to 730 ms. Do not compare absolute times across runs.

On December 26, PraxisMesh `a150033` deferred Orchestra's public gateway imports until first use ([PEP 562](https://peps.python.org/pep-0562/)). In eight alternating pairs, `orchestra.service status` returned identical results in **153 vs 60 ms** median. TuxDive still checks service readiness on every launch. Brain launch through local browser selection and port readiness took **351 vs 250 ms** median in separate batches of eight fresh processes before and after the update. No planning or screen sharing was involved.

If discovery is still pending, real tasks preload [HTTPX's lazy transport dependency](https://github.com/encode/httpx/pull/3368) without opening a connection. In 12 alternating pairs against `96bb631` with the updated Orchestra, readiness took **241 vs 244 ms** median, the first loopback Messages request took **37 vs 24 ms**, and launch through its completion took **278 vs 268 ms**. This used live discovery, then a synthetic SSE server instead of model inference, without app selection.

The offline demo no longer imports the HTTP client through speech modules. Across 12 alternating pairs against the same revision, median time from Brain launch to Rust client exit was **179 vs 157 ms**, with all five dry-run receipts in every run. From port readiness to the first receipt took 23.5 vs 23.3 ms. This used the installed `tuxdive-session`, a simulated screen, `fake:demo` and a real loopback WebSocket, not GTK startup or a remote model. Run `.venv/bin/python -I -m pytest tests/test_app_target.py tests/test_orchestra.py` to check routing and startup, and `.venv/bin/tuxdive --self-test` for the offline flow.

Real screen sharing on Wayland uses the GNOME ScreenCast portal; denying or revoking authorization stops the task. XWayland black frames are not treated as successful sharing. Neither model output nor run logs substitutes for the user's confirmation of an authorization prompt.

## Capture compatibility

Start with an authorized screen or window. A canvas, custom widget or game can still supply useful pixels with no accessible controls. Full-screen capture does not connect to AT-SPI. Private mode never switches to a monitor to work around a missing window, permission or process binding.

- **X11:** With the command-line client, use `--private pid:N`, replacing `N` with the local window owner's process ID. If the AT-SPI bus is unavailable at startup, the client checks its own connection and each client window with [x11rb's XRes 1.2 interface](https://github.com/psychon/x11rb/blob/master/x11rb/src/protocol/res.rs) and checks process start time in `/proc`. Missing `_NET_WM_PID` is allowed in this path; conflicting or unverified owners are excluded. Composite, Damage and the black-backed private canvas are still required. This session has no control table; restart after restoring the bus to enable it. Name selection and Private control modes still require the bus.
- **Wayland:** Private mode still needs AT-SPI at startup and a window selected through [ScreenCast](https://github.com/flatpak/xdg-desktop-portal/blob/main/data/org.freedesktop.portal.ScreenCast.xml). The portal does not attest the selected window's PID. A running read-only session with an AT-SPI connection clears the control table on a failed registry refresh and retries on the next observation. This does not enable actions from stale data.
- **Pixel formats:** X11 TrueColor includes RGB565 and RGB555. PipeWire offers BGRx, BGRA, RGBx, RGBA, RGB, BGR, xRGB, ARGB, xBGR, ABGR and the `xRGB`, `ARGB`, `xBGR`, `ABGR` variants of `_210LE`. The last four reduce ten bits per component to eight for RGB/JPEG; this is not HDR tone mapping. Shared memory is preferred, then linear DMA-BUF. Negative stride, tiled buffers and YUV-only streams are not supported.

The existing [SPA formats](https://github.com/PipeWire/pipewire/tree/master/spa/include/spa/param/video) and channel masks keep negotiation and conversion in sync without another codec. [OBS](https://github.com/obsproject/obs-studio/blob/master/plugins/linux-pipewire/formats.c) was a format reference only; no GPL code was imported. Reproduce X11 checks from the repository root with `clients/linux/scripts/e2e.sh` and `FREEFALL_XVFB_DEPTH=16 clients/linux/scripts/e2e.sh`. Each runs an isolated missing-bus case before the normal GTK and Brain flow.

### Structure from pixels

Games, canvases and custom-drawn widgets often expose no AT-SPI tree. On Linux, when a turn has no element table, the Brain derives approximate structure from the same JPEG it sends to the model. It lists up to 12 high-contrast regions (`[x, y, w, h]`) and the areas that changed since the previous observed frame. It never reads another process, injects into the app or writes the frame to disk. The model sees these lines as estimates; the screenshot still wins. `freefall_observe` returns the same data as `visual`.

| `TUXDIVE_VISUAL` | Behavior |
|---|---|
| `auto` (default) | Regions and changes when there is no element table, or inside [verified Canvas boxes](#automatic-canvas-placement-on-x11) even with a table |
| `regions` | Regions and changes even with an element table |
| `ocr` | Also runs local [Tesseract](https://github.com/tesseract-ocr/tesseract) (Apache-2.0) to return up to 32 words with boxes and confidence |
| `off` | Disabled |

OCR is optional and local: `sudo apt install tesseract-ocr tesseract-ocr-chi-sim`, then set `TUXDIVE_OCR_LANG=chi_sim+eng` for Chinese and English. Missing OCR is reported as `ocr: not-installed`; regions still work. Words below 60% confidence are dropped, and OCR text is treated like other on-screen text: untrusted. On December 21, 2026 (Ryzen 7 7435H), a synthetic 1280×720 game-style menu took **7.8 ms** median for regions and **184 ms** with English OCR (27 words). Run `PYTHONPATH=src .venv/bin/python -m pytest tests/test_visual.py` to test regions, motion, repeated frames, invalid JPEGs, prompt coordinates and, when Tesseract is installed, OCR.

Deeper layers can expose more, but each needs an app-specific opt-in: browser canvases through [CDP](https://github.com/ChromeDevTools/devtools-protocol) and libraries such as the [PixiJS accessibility layer](https://github.com/pixijs/pixijs/blob/dev/src/accessibility/AccessibilitySystem.ts), engines such as [Godot](https://github.com/godotengine/godot) through their scene and accessibility APIs, and GPU tools such as [RenderDoc](https://github.com/baldurk/renderdoc) through injection. GPU captures show draw calls and textures, not labels or roles, and injection can conflict with anti-cheat and app integrity. TuxDive does not inject into other processes.

**Region extraction (December 23, 2026).** TuxDive processes horizontal runs of pixels rather than growing each connected region pixel by pixel. Only overlapping columns on adjacent rows connect. For 0/255 masks, a nonzero [Pillow box average](https://pillow.readthedocs.io/en/stable/reference/ImageFilter.html) over 3×3 pixels gives exactly the same on/off result as the maximum. This uses the existing Pillow dependency rather than adding [SciPy](https://docs.scipy.org/doc/scipy/reference/generated/scipy.ndimage.label.html) or OpenCV. All 512 binary neighborhoods matched the maximum filter; the old and new region lists agreed on 2,000 generated masks.

Against `e7a8e1b`, 30 alternating pairs per synthetic 1280×720 JPEG gave median decode-to-regions times of **2.59 → 1.02 ms** (blank), **5.26 → 1.40 ms** (five buttons) and **6.86 → 1.91 ms** (nine text lines). No OCR or previous frame was involved. In 12 separate offline demo pairs, Brain readiness to first Rust command receipt fell from **22.7 to 20.3 ms**. Run `.venv/bin/python -I -m pytest tests/test_visual.py tests/test_visual_incremental.py tests/test_visual_prefetch.py` for region, motion, OCR and prefetch checks.

Real tasks also [initialize Pillow's common decoders](https://pillow.readthedocs.io/en/stable/reference/Image.html#PIL.Image.preinit) during discovery. In 10 fresh-process pairs with live PraxisMesh status and one synthetic JPEG injected directly into `Session.media` after readiness, first-frame validation took **9.05 → 3.38 ms** median. Launch through frame acceptance took **348 → 344 ms**. This excludes the portal, transport, app selection and inference; the frame still goes through the JPEG allowlist, size limit and full decode.

**Sparse updates (December 26, 2026).** Empty edge or motion masks need no dilation. When the [nonzero bounding box](https://pillow.readthedocs.io/en/stable/reference/Image.html#PIL.Image.Image.getbbox) covers at most half the thumbnail, TuxDive expands only that box plus a one-pixel border and restores the full coordinate system before counting regions. Against `da808c8`, all 3,000 generated masks matched. In 50 alternating pairs per synthetic 1280×720 JPEG without OCR, median decode-to-regions time fell from **1.02 to 0.75 ms** on a blank frame and from **1.70 to 1.36 ms** and **2.13 to 1.81 ms** for a local update over five buttons and nine text lines respectively. A screen-wide text change stayed at **2.42 ms**. These are local processing times, not task latency.

### Incremental OCR

With `TUXDIVE_VISUAL=ocr`, both the frame observer and verified Canvas crops compare every decoded grayscale pixel with the previous observation. A thumbnail or `changed_rect` can miss small text edits. The full-frame observer only re-decodes a previous JPEG while the session still holds that frame; it does not keep a second screen history. Canvas comparisons stay inside the matched crop. Changes to display, region, window rectangles, hold generation, dimensions, language or Canvas identity invalidate reuse.

A local edit is read as a full-width strip within the authorized image. The cut must cross four uniform rows on each interior edge, with 12–76 pixels of context, and cover at most half the image. The search includes the full height of old word boxes touching the changed rows, since some boxes extend into visually blank space. Old words inside the strip are discarded, including when a label is erased. A uniform strip needs no OCR. The [Tesseract sparse-text mode](https://github.com/tesseract-ocr/tessdoc/blob/main/ImproveQuality.md) reads the other strips, with boxes translated back to JPEG coordinates. Unsafe cuts, crossing words, saturated word lists and ambiguous empty replacements fall back to normal recognition of the entire authorized input. Engine failures report status, not old words. OCR is still an estimate: segmentation and confidence can differ from a full pass. Region and motion detection continue to use the whole thumbnail.

### Resident Tesseract on Linux

`TUXDIVE_VISUAL=ocr TUXDIVE_OCR_LANG=chi_sim+eng .venv/bin/tuxdive` enables bilingual OCR. The CLI must be installed. Only OCR mode starts a worker, on the first recognition request. Planning and MCP observations in a session share one serialized worker, never a global engine. A separate offline Canvas reader owns its own worker. A hold, disconnect or cancellation discards the worker and observation history. A change of capture context, Canvas selection, language or tessdata path retires the old engine before reuse.

The worker uses the [Tesseract 5 C API](https://github.com/tesseract-ocr/tesseract/blob/5.5.0/include/tesseract/capi.h) via Python's standard `ctypes` rather than requiring a compiled Python binding. It receives grayscale bytes, dimensions and segmentation mode over a private socket, not JPEGs, filenames, tokens or model settings. It clears image results and [adaptive state](https://tesseract-ocr.github.io/tessdoc/FAQ.html) between reads while keeping language data loaded. The Brain validates TSV output and does not log recognized text.

If `libtesseract.so.5` cannot load or the worker crashes, the same context uses the CLI instead. `TUXDIVE_OCR_TIMEOUT` (default 1.5 seconds per recognition) covers worker startup, transfer and recognition; a fallback gets only the remaining time. A timeout kills the worker and returns `ocr: timeout` without stale words. The next read can start again. Set `TUXDIVE_OCR_ENGINE=cli` to force the previous engine or `TUXDIVE_VISUAL=regions` to omit OCR.

Run `.venv/bin/python -I -m pytest tests/test_visual.py tests/test_visual_incremental.py tests/test_ocr_worker.py` and `.venv/bin/python -I scripts/bench_linux_ocr.py` with Tesseract 5, English and Simplified Chinese data, DejaVu Sans Bold and Noto Sans CJK. On 2026-12-22 (Ryzen 7 7435H, Tesseract 5.5.0), two synthetic 1280×720 menus alternated scores. Times are milliseconds including JPEG decode, region analysis, IPC and OCR, excluding capture and inference. The first read has no previous frame. Each subsequent column is the median of nine reads per path.

| Menu | First full CLI → native (one read) | Warm full CLI → native | Warm incremental CLI → native |
|---|---:|---:|---:|
| English | 190.50 → 157.85 | 167.36 → 59.61 | 105.30 → 19.01 |
| Chinese + English | 286.22 → 279.74 | 291.36 → 84.16 | 202.30 → 30.16 |

The benchmark rejects worker restarts or silent CLI fallback. It compares all returned words, boxes and rounded confidence between engines for each matching path, and words and boxes between full and incremental paths. These samples do not establish general accuracy parity. Dense changes may require a full pass plus the cost of comparison.

### Overlap visual analysis with AT-SPI

During an active Linux planning task the app sends the authorized JPEG, then frame metadata (including any verified Canvas boxes), then its accessibility table. Once metadata passes validation, the server can analyze those pixels while the client reads AT-SPI. The selected frame gets priority at turn start. In `auto`, a target with an expected element table skips speculative full-frame analysis; verified Canvas crops still qualify. `off` never computes previews. Set `TUXDIVE_VISUAL_PREFETCH=0` before launch to return to on-demand analysis, for example to avoid spending CPU on unconsumed frames.

There is one background reader and one replaceable pending slot, not a FIFO of old screenshots. This follows the latest-frame principle in [aiortc's unbuffered MediaRelay](https://github.com/aiortc/aiortc/pull/498) (BSD-3-Clause) without adding a WebRTC dependency. [Python asyncio](https://docs.python.org/3/library/asyncio-task.html) runs the reader; cancellation also revokes the worker because cancelling a thread await does not stop native OCR. Task exit drops pending previews, and a capture hold clears observation history. A preview must match the selected frame object, JPEG, sequence, capture context, Canvas boxes and OCR settings. Only consumed observations advance motion and OCR history. The planner still waits for its normal table, and the original screenshot and action checks are unchanged.

Run `.venv/bin/python -I -m pytest tests/test_visual_prefetch.py` and `.venv/bin/python -I scripts/bench_linux_ocr.py --pipeline` with the resident OCR prerequisites above. The test exercises a real session turn with a simulated client and provider. The benchmark alternates both paths on synthetic 1280×720 menus and compares the entire observation, including motion, words, boxes and confidence. The table delays are **injected**, not measurements of AT-SPI. Median milliseconds over nine warm samples per path on 2026-12-22 (Ryzen 7 7435H):

| Menu | Injected table delay | Total serial → overlap | Remaining after table serial → overlap |
|---|---:|---:|---:|
| English | 0 | 20.26 → 20.29 | 20.25 → 20.25 |
| Chinese + English | 0 | 30.00 → 29.86 | 29.99 → 29.83 |
| English | 30 | 49.63 → 30.53 | 19.43 → 0.05 |
| Chinese + English | 30 | 58.80 → 30.70 | 28.60 → 0.03 |

With the table already available and no lead time, overlap saves essentially nothing. The benchmark includes the element store wait and visual processing but excludes capture, transport, real accessibility traversal and model inference.

## Experimental structured observation

Linux has no universal compositor API that exposes every application's internal DOM. Wayland deliberately keeps application contents opaque. Native GTK/Qt applications and browsers can expose semantics through AT-SPI2, while browser-only integrations can use a separately authorized CDP endpoint. These are not replacements for pixels in canvas/custom-rendered applications.

The observation-only benchmark uses the existing AT-SPI2 stack without changing Freefall's decision chain, sending input, sending pixels or calling a model:

```bash
/usr/bin/python3 -I scripts/bench_linux_observation.py --pid APP_PID -n 30
/usr/bin/python3 -I scripts/bench_linux_cdp.py -n 30
```

The Python AT-SPI benchmark only counts accessible nodes and roles. On a local synthetic GTK fixture (139 nodes, 53 actionable nodes, 20 snapshots), it measured median **64.3 ms** and p95 **85.9 ms**. The existing user-provided Wayland capture baseline was approximately **21.3 ms** grab plus **2.0 ms** JPEG encoding. Therefore a naive full AT-SPI tree walk is not automatically faster than capture; its advantage is lower payload and semantic targets, not necessarily lower per-snapshot latency.

### Rust client AT-SPI measurements

```bash
clients/linux/scripts/bench_atspi.sh 31 13  # Sample count, form rows (each 1–100)
TUXDIVE_BENCH_SLOW_PEER=1 clients/linux/scripts/bench_atspi.sh 31 13  # Also launch a synthetic window that pauses responses
```

Requires a Linux graphical session, Cargo, `dbus-run-session`, `gdbus`, `at-spi2-core`, and the system Python GTK 3 bindings (`python3-gi`, `gir1.2-gtk-3.0`). The run briefly displays a synthetic window on the current monitor; do not interact with it. The script uses an isolated session and accessibility bus, reads only the synthetic window, and does not take screenshots, send input, or call a model.

If the target process is known, pass `--private pid:N` (where N is the actual PID) to the command-line client. The client first verifies connection ownership through [D-Bus](https://dbus.freedesktop.org/doc/dbus-specification.html), then requests the [AT-SPI name](https://gnome.pages.gitlab.gnome.org/at-spi2-core/devel-docs/doc-org.a11y.atspi.Accessible.html) only from the target. Name-based selection still checks every candidate; duplicate names do not cause an arbitrary selection. Each tree read rechecks the connection PID and process start time; identity is not cached across frames. PID queries and application-name queries each have a concurrency limit of 16.

- `pid_lookup`: Measures only registry lookup through PID filtering and target-name retrieval; excludes startup, process start-time verification, portal authorization, and tree reading. With `TUXDIVE_BENCH_SLOW_PEER=1`, the second synthetic application pauses for 5 seconds; `all_names_control_ms` is the time for one all-name query on the same connection, not a timing from the old binary. The script requires the second application to be registered and the all-name query to actually time out; otherwise the comparison fails.
- `full`: Release-build `read_tree`, including process ownership validation, attributes, coordinates, text, and tree construction; excludes compilation, window startup, warm-up, and subsequent element-table serialization. After each timed run, the full tree and object order are compared; an empty tree, missing test control, or result drift is an error.
- `hits`: Count and time cases where `AtspiAx::observe` actually returns `None`; misses are not counted, and zero hits are shown as `null`. `change_seen_ms` measures from notifying the synthetic window of a button change to reading the new label; it includes window polling, event delivery, and rereading, not a single D-Bus call.
- `frame_updates_ms`: After the first frame, trigger up to 5 consecutive changes of the selected kind, waiting after each until the in-memory receiver reconstructs the expected element table update before triggering the next. Timing includes synthetic-window polling, AT-SPI notifications, the client task loop, tree reading, serialization, and in-memory message transfer. Uses a fixed test JPEG; does not measure real screenshots, WebSocket, model, or action latency. The first value measures the initial change; the others measure rate limiting under consecutive changes. This is not end-to-end user-command latency.
- Retain [zbus's single connection](https://docs.rs/zbus/5.13.2/zbus/blocking/connection/struct.Connection.html#method.inner), and use [futures-util](https://docs.rs/futures-util/0.3.34/futures_util/future/fn.join_all.html) (MIT or Apache-2.0) to collect each batch of up to 8 sibling nodes in order. Both are already locked in the workspace. Verify ownership first, then read state and role; do not retrieve text from or descend into password nodes. Do not use [Cache.GetItems](https://gnome.pages.gitlab.gnome.org/at-spi2-core/devel-docs/doc-org.a11y.atspi.Cache.html), because it returns names, descriptions, and other attributes for the entire application tree before visibility and password filtering, while still lacking coordinates.

On 2026-12-18, a synthetic 13-row form had 51 nodes and 43 elements; each group ran 31 times. In the first same-window sequential comparison (old → new), full-read median was 128.983 → 12.002 ms and p95 was 237.737 → 29.575 ms. An independent rerun of the new version measured 19.550 / 145.348 ms (median / p95), with 31/31 static hits, 0.700 ms median hit time, and the button update visible after 72.666 ms. In the reverse same-window comparison (new → old), full-read median was 12.202 → 42.486 ms and p95 was 38.953 → 166.539 ms. A subsequent rerun did not read the synthetic text and was treated as a failure, with no valid speed data. Host load varied widely; the ratio from a single comparison is not presented as a stable gain. These measurements exclude screenshots, models, and execution. In these historical results, `change_seen_ms` was measured by active polling in the benchmark, not end-to-end latency to the Brain.

### Incremental Private window reads

Select **Dry run** or **Guide** and describe a task that matches one open app. When an accessible button changes its name, the Linux client can now reread that button rather than asking the app for every control again. The kernel supplies process identity via `/proc`; the app supplies controls via AT-SPI, not through the kernel or a screen parser. The session still sends the authorized image and frame metadata before the element table. Full-screen sharing does not start an accessibility watch. Background mode, queries and actions still read live state.

For a single application root, the client rechecks the connection PID and process start time before reusing a snapshot. Name, description, bounds and visible-data events refresh individual controls; text edits, caret, text selection and enabled/sensitive changes qualify on leaves. The client checks each changed control and its ancestors for visibility and password roles before requesting properties or text. A control that is also an ancestor is checked once per batch. Checks are not reused across batches or frames. Events received during a read stay pending for the next frame.

An ordinary update covers up to eight distinct paths. A column resize can affect many controls at once, so a nonstructural update may cover up to 24 paths in batches of eight if at most eight paths have events other than [bounds changes](https://docs.gtk.org/atk/signal.Component.bounds-changed.html). Structural, membership and cache notifications keep the original eight-path limit. Rather than filtering out events during a flood (see [Orca's event handling](https://github.com/GNOME/orca/blob/main/NEWS)), the existing `zbus` reader coalesces by path and rereads every affected control, including its screen coordinates. A failure in any batch discards the entire patch.

When one known non-root container reports children added or removed, the client verifies the live path from the root and rebuilds that subtree in application order, including nested controls. It also refreshes other dirty controls in the batch. GTK can send child visibility, parent and cache notifications alongside the structural event. A child notification is covered only if the path belongs to the old or new subtree. Unlike the [index-based insertion used by Odilia](https://github.com/odilia-app/odilia/blob/2267d76e/cache/src/event_handlers.rs), this client never inserts a child, index or field value supplied by a signal: [ATK can report an unknown index or a null removed child](https://gnome.pages.gitlab.gnome.org/at-spi2-core/atk/signal.Object.children-changed.html). It follows the [GNOME AT-SPI2 event protocol](https://gnome.pages.gitlab.gnome.org/at-spi2-core/devel-docs/doc-org.a11y.atspi.Event.Object.html) using the existing `zbus` connection. [Rust atspi](https://github.com/odilia-app/atspi) (Apache-2.0) would duplicate the current subscription and batching layer. No external cache implementation or dependency was added.

The client batches state and role checks for previously visible ancestors, then verifies each parent–child link in order from the root. It reads layout changes on those ancestors in the same batch as the container. Other branches still need their own ancestor checks. Unlike the wider fan-out in [gtk-mcp](https://docs.rs/gtk-mcp/latest/src/gtk_mcp/a11y/atspi.rs.html), this keeps content behind the guards and reuses the existing [futures-util](https://docs.rs/futures-util/0.3.34/futures_util/future/fn.join_all.html) batches (MIT or Apache-2.0) without a new runtime. The duplicate-path check borrows the existing tree's paths instead of copying every string.

During a live walk, the client can request `GetChildren` and [screen-coordinate `GetExtents`](https://gnome.pages.gitlab.gnome.org/at-spi2-core/devel-docs/doc-org.a11y.atspi.Component.html) together for a verified container. Unlike a parallel subtree walk (see [Waydriver](https://docs.rs/waydriver/latest/src/waydriver/atspi.rs.html)), it does this for at most one object per batch: the first sibling if depth and node budgets allow, or the container being rebuilt. A removal still requires a live child list even when the reported count drops to zero. The list belongs to that walk only. It does not authorize reading a child or replace process, visibility or password checks.

Ambiguous paths, multiple changed parents, event overflow, unrecognized events, failed guards, an incomplete patch, a different crop or frame size, or a lost subscription require a fresh walk. Local reads never extend the two-second snapshot lifetime. The normal depth and node limits still apply, including the budget spent on hidden and protected objects. An unchanged table can still use the existing `unchanged: true` message.

```bash
clients/linux/scripts/bench_atspi.sh 21 13
# Resize the button column on each label change; requires at least two visible rows.
TUXDIVE_BENCH_UPDATE=label TUXDIVE_BENCH_RESIZE=1 clients/linux/scripts/bench_atspi.sh 8 13
# Add 14 container levels without changing the fields; compare the full-read times.
TUXDIVE_BENCH_NESTED=1 TUXDIVE_BENCH_UPDATE=text clients/linux/scripts/bench_atspi.sh 8 6
for update in text state children reflow; do
  TUXDIVE_BENCH_UPDATE=$update clients/linux/scripts/bench_atspi.sh 10 13 || break
done
```

`label` (default) renames a button, `text` edits an entry, `state` toggles sensitivity, and `children` adds and removes a toolbar button. `reflow` makes the same structural change inside the form grid, where GTK can also invalidate many sibling bounds. `incremental` counts successful local refreshes among `changed_observe.samples`, not static hits or wire deltas. A run with zero local refreshes tests fallback, not incremental performance.

For up to 20 changes per run, `changed_observe` times the read-only path **including any full refreshes**. `changed_full` times the current batched `read_tree` on the same window. The two reads alternate order. GTK can announce a change before layout completes, so the benchmark waits for both an event and GTK `after-paint` before starting either timer. It requires identical trees, including geometry and order, the expected change and no synthetic password value in the table. The production client does not wait for this test marker. `frame_updates_ms` separately measures delivery to the element table receiver without that barrier.

On December 22, 2026, the GTK 3 toolbar and grid cases each used a local subtree update on 10/10 paired changes with `GDK_BACKEND=x11` (13 rows) and 6/6 with `GDK_BACKEND=wayland` (6 rows). On this Ryzen 7 7435H, median observation versus full read took 2.48 vs 9.51 ms (toolbar) and 3.69 vs 10.22 ms (grid) with X11, and 2.54 vs 7.62 ms and 3.09 vs 6.84 ms respectively with Wayland. These are small synthetic samples, not a comparison between display backends or an estimate for arbitrary applications.

A subsequent same-window comparison on December 22 tested the batched ancestor checks against the original incremental reader (`777aeb3`), **not** a full walk. A separate release harness ran two observers on the same GTK fixture, alternated the first reader on each change and compared both trees with a live full read outside the timers. Across 20 pairs per case, median milliseconds before → after were 2.44 → 1.95 (toolbar) and 3.48 → 2.42 (grid) with X11, and 2.20 → 1.74 and 2.94 → 1.94 with Wayland. All 80 pairs used local updates. A separate `dbus-monitor --profile` trace on the isolated X11 bus with six rows showed 65 → 53 method calls for removal and 71 → 59 for insertion, including the same seven `GetChildren` calls in both versions. These figures cover structural edits, not text entry, state changes or end-to-end task time.

On December 22, the same-window harness compared shared checks with `4eed4b2` on 6- and 13-row forms (20 pairs per size, backend and update type). Both readers matched an independent full walk on all 240 changes; the new reader used 230 local updates and 10 full walks. On Wayland, medians fell by 13.6% and 14.8% for labels, 14.9% and 13.5% for state, and 12.8% and 6.6% for text (6 and 13 rows respectively). X11 results varied: the 13-row label median rose from 18.16 to 25.01 ms and p95 from 52.33 to 82.05 ms. In a separate 13-row X11 trace, `GetExtents` was the slowest call in all 38 local label or state reads over 5 ms across both versions. The client still requests current coordinates.

The more repeatable difference was the number of D-Bus calls. On the isolated six-row X11 fixture, a label or state change with ancestor layout events took 35 calls instead of 47: four fewer requests each for `GetState`, `GetRole` and `GetRoleName`. A text edit still took 24 calls, including one `GetText`. The client reuses its existing `zbus` and `futures-util` batches rather than adding a second AT-SPI reader such as [Waydriver](https://docs.rs/waydriver/latest/src/waydriver/atspi.rs.html) or [xa11y-linux](https://docs.rs/xa11y-linux/latest/src/xa11y_linux/atspi.rs.html); the overlap can be resolved from the current event batch alone.

**Overlapping child lists and coordinates (December 22, 2026).** A separate release harness compared `e70f0f0` with the new reader on the same GTK window, balancing which ran first. All 144 paired full reads returned identical trees. The new reader was faster in 120 pairs. With 24 pairs per case, median full-read time fell 4.1–9.8% on regular 6- and 13-row forms. On a 6-row form with 14 extra containers it fell from 10.86 to 9.64 ms on X11 and from 11.26 to 9.58 ms on Wayland. An X11 toolbar trace showed the same number of requests before and after: 33 for removal and 39 for insertion. The list and bounds requests now overlapped on all eight edits. This removes a serial wait, not the window system's own coordinate latency.

On 13-row forms, all 80 paired structural edits used local updates and matched a full walk. Median toolbar update time fell 6.9% on X11 and 7.5% on Wayland. Grid reflow was mixed: 2.50 → 2.39 ms on X11 but 2.12 → 2.20 ms on Wayland (p95 2.87 → 3.69 ms). These results do not measure single-control updates or end-to-end execution.

**Column resizing (December 22, 2026).** With `TUXDIVE_BENCH_RESIZE=1`, the fixture alternates the first button's requested width while renaming it. The benchmark checks that the second row's button actually changes width and compares the entire tree with a live walk. An isolated X11 trace showed 10 affected paths on a 6-row form and 17 on a 13-row form, with only one path reporting anything besides bounds. Local refreshes used 74 rather than 159 D-Bus calls and 128 rather than 292 respectively. No unrelated text fields were read.

A separate same-window release comparison against `581f68d` balanced reader order over 20 resizes per case. Both trees matched the independent walk in all 80 pairs. Local refreshes rose from 0 to 78; the new reader was faster in 74 pairs. Including full fallbacks, median observation times in milliseconds were 26.67 → 10.88 (6 rows) and 65.55 → 28.33 (13 rows) on X11, and 5.64 → 2.08 and 13.54 → 3.30 on Wayland. These results are specific to column resizing. Other cases were mixed: ordinary label changes on Wayland went from 1.39 to 1.41 ms and X11 toolbar edits from 1.65 to 1.85 ms.

For a separate upstream comparison, a local release harness compiled Freefall 0.3.0's unmodified `clients/linux/src/{atspi,atspi_dbus}.rs` from `8fc22dd` beside TuxDive's reader. Both used the same `ProcProbe`, GTK window, PID, 1920 × 1080 coordinate mapping and element-table code. After warming both readers, the harness waited 40 ms after each notification **outside** the timers, alternated which reader ran first, and compared upstream `read_tree` with TuxDive `observe`. The full element tables had to match. So did every tree field and node in order after removing only upstream's non-transmitted protected placeholders. This harness is separate from the two commands above. The upstream comparison includes prior batching improvements; it does not isolate the benefit of incremental reads.

Results on December 20, 2026 (Ryzen 7 7435H, synthetic GTK 3 forms, 20 paired updates per row below). Times are **median / p95 in ms**; each comparison is a separate run, not a common baseline.

| Baseline | Form rows / elements | Baseline read | TuxDive observation | Ratio of medians |
| --- | ---: | ---: | ---: | ---: |
| Current batched full read | 13 / 43 | 9.42 / 13.17 | 1.52 / 2.67 | 6.2× |
| Current batched full read | 6 / 22 | 6.78 / 8.35 | 1.54 / 2.01 | 4.4× |
| Freefall `8fc22dd` | 13 / 43 | 56.45 / 84.91 | 2.00 / 14.26 | 28.2× |
| Freefall `8fc22dd` | 6 / 22 | 33.38 / 46.96 | 1.91 / 7.78 | 17.5× |

In a separate 13-row task-loop run on December 20, the in-memory receiver applied each message to the Rust Brain `ElementStore`, checked for the synthetic password value and waited for the expected title. The first new label arrived after **26.5 ms** and the fifth after **248.3 ms** under the existing rate limit. The six `ax.elements` envelopes were **3255, 234, 1121, 234, 234, 234 bytes** (`ax_elements_bytes`): one full table and five sparse updates (`ax_deltas`). A run without capability negotiation sent 3256 bytes followed by five 3257-byte tables. The five updates totaled 2,057 rather than 16,285 bytes (87.4% less), excluding the initial table, fixed JPEG and metadata. The client sends sparse updates only after the Brain echoes `ax.elements.delta` in `session.created`. Rebuilding a form can still require a full read. Neither test measures real screen capture, network, inference, action completion or Skydive.

### Selecting controls for large windows

The client still filters by owner, protected subtree and frame bounds before ranking controls. For more than 150 candidates, it selects the first 150 with [Rust slice selection](https://doc.rust-lang.org/std/primitive.slice.html#method.select_nth_unstable_by_key) and sorts that prefix. It skips partitioning already ordered input. The last tie-breaker is tree traversal order, so coincident controls keep the same numbers even at the cutoff. Candidates share dialog text until selection, then each transmitted row owns its context. This uses the existing vector rather than a new [itertools](https://github.com/rust-itertools/itertools) dependency.

From `clients/`, run `cargo test --release --locked -j1 -p freefall-client-core --lib element_table_cost -- --ignored --nocapture`. Synthetic nodes already in memory, December 20, 2026, Ryzen 7 7435H. Separate before/after builds with the same fixture, 31 batches of 40 tables. Median / p95 per table in µs, excluding D-Bus and encoding:

| Candidates | Previous full sort | Select then sort |
|---|---:|---:|
| 43 | 2.88 / 4.49 | 2.61 / 3.15 |
| 600 | 28.09 / 31.56 | 15.41 / 18.57 |
| 2,999 ordered | 37.46 / 43.54 | 32.86 / 35.40 |
| 2,999 mixed priority | 138.55 / 149.40 | 47.06 / 53.58 |
| 2,999 in a dialog | 211.64 / 235.67 | 50.77 / 57.17 |

### Structured table encoding

The Rust client and Brain serialize typed payloads directly into the JSON envelope using the existing [serde_json](https://github.com/serde-rs/json) (MIT or Apache-2.0). This avoids building a `Value` tree and requires no change to the [WebSocket transport](https://github.com/snapview/tungstenite-rs). The client borrows the AT-SPI snapshot for observation and borrows rows for encoding, moving the owned table into its bounded history only after sending. Wire fields are unchanged.

From `clients/`, run `cargo test --release --locked -j1 -p freefall-protocol --lib table_encoding_cost -- --ignored --nocapture`. The client benchmark alternates 31 batches of 100 encodes per path, using a one-row delta or a full table. Median / p95 batch time per envelope in nanoseconds:

| Rows | Via `Value` | Direct typed payload | Median speedup |
|---:|---:|---:|---:|
| 1 | 941 / 1,387 | 469 / 725 | 2.01× |
| 43 | 21,964 / 23,403 | 4,952 / 6,015 | 4.44× |
| 150 | 77,254 / 86,900 | 16,363 / 17,901 | 4.72× |

The benchmark checks parsed envelope equality before timing. It measures JSON encoding only, not WebSocket transfer, Brain scheduling, model latency or end-to-end task completion. Rust Brain sparse-table merging also validates all replacement slots before changing the current table, so malformed late rows cannot leave a partial update.

### Early refresh for Private windows

Linux Private mode tracks [AT-SPI events](https://gnome.pages.gitlab.gnome.org/at-spi2-core/devel-docs/doc-org.a11y.atspi.Event.Object.html) from one target application. The first event in a batch wakes the idle task loop. A single buffered hint covers the gap between checking for changes and blocking. The loop checks the actual pending flag again before capture. It keeps the 25 ms timeout for user takeover checks and as a fallback; it does not read the bus or capture on every timeout.

[Crossbeam Channel 0.5.17](https://docs.rs/crossbeam-channel/0.5.17/crossbeam_channel/macro.select_biased.html) (MIT or Apache-2.0) lets both the WebSocket reader and the in-memory benchmark wait on two channels, prioritizing queued Brain data and disconnection over the hint. Unlike a single [standard receiver](https://doc.rust-lang.org/std/sync/mpsc/struct.Receiver.html#method.recv_timeout), this needs neither polling for the second source nor a new event loop. The socket reader still buffers at most 64 chunks. After a hint, WebSocket reception rechecks buffered data and gives the reader up to 1 ms within the original deadline to deliver an already-sent message. The hint carries no content and cannot interrupt handshake, rate limiting or compositor alignment.

After idle, the first change is not rate-limited. Up to three refreshes can occur at least 50 ms apart, measured from completion of the previous capture. Continuous changes replenish one allowance every 250 ms, keeping the long-term average at no more than four per second. After a rejected capture the client waits one second before retrying.

On 2026-12-22, `GDK_BACKEND=wayland TUXDIVE_BENCH_UPDATE=text scripts/bench_atspi.sh 5 6` and the same command with `x11` were run from `clients/linux` with alternating release builds (eight independent windows per build per backend). Median `frame_updates_ms[0]` from trigger to accepted element table fell from **27.09 to 9.49 ms** on Wayland and **26.83 to 18.09 ms** on X11 versus `947a0ec`. The receiver accepted all 80 updates from the new build. The next four intervals had medians around 52, 52, 148 and 250 ms on both builds. The fixture itself checks for a trigger every 20 ms. In a separate diagnostic with only that fixture interval shortened to 1 ms (three runs per build per backend), first-update medians were 26.81 to 1.71 ms and 26.81 to 1.67 ms respectively. These tests use real GTK events, a fixed synthetic image and an in-memory Brain receiver, not live capture, WebSocket timing or model execution.

With no changes, full-screen mode, multiple application roots, no available event stream, or a backend that does not support this notification, refresh remains approximately once per second. Target queries and pre-action checks read live state and do not consume frame notifications. Control mode does not reuse observation cache even when nothing changes. Events do not authorize capture or input; existing sharing authorization, window ownership validation, and emergency-stop checks remain required. The Brain, model scheduling, and protocol are unchanged.

A separate 13-row structural check on Wayland timed out waiting for GTK `after-paint` at revision 6 for both toolbar changes and grid reflow, with an AT-SPI change pending. Reflow passed on retry. In a toolbar trace, the window lost its focused state at revision 10 and no corresponding paint arrived before the deadline; the cause is not established. These failures occurred in the tree comparison after the receiver phase. They are not counted as successful comparisons. Both X11 structural runs completed.

On 2026-12-19, a synthetic 13-row GTK form on the same machine ran `frame_updates_ms` 5 times per group. An intermediate version waited 250 ms before each attempt and polled every 100 ms: the first update took 312.4 ms, and subsequent updates took 309.5–314.6 ms. After removing the initial throttle and waiting only for the remaining interval on consecutive changes, the first update took 119.0 ms and subsequent updates took 264.4–272.5 ms. Finally, reducing idle wait to 25 ms when refresh is allowed brought the first update to **37.7 ms** and subsequent updates to 261.7–262.8 ms. These are three independent runs, not a comparison between upstream original and final versions.

On the same date, with an unresponsive window, the first update took **42.5 ms** and the next 4 took 259.6–263.0 ms. One all-name comparison took 1500.5 ms; 31 specified-PID queries had a median / p95 of **0.459 / 0.630 ms**. The 31 full tree reads measured **11.822 / 16.299 ms**; static cache hits were 31/31 at **0.259 / 0.452 ms**. A separate `change_seen_ms` measurement was 35.6 ms. Each item was sampled separately and must not be added to estimate whole-command latency.

On the same date, after switching to rapid consecutive updates, the 5 single-window times were 35.6, 65.5, 66.2, 172.9, and 225.5 ms. One of the two-window runs did not read the synthetic text; the failure is retained. It did not recur after adding tree and table stage counters, and the cause is still unknown. To avoid disturbing users, the synthetic window now asks the desktop not to focus it. The final two-window run measured **47.5, 82.7, 74.2, 115.4, and 242.4 ms**, about 562 ms total versus about 1088 ms previously. These samples illustrate short-term response and rate limiting; they do not represent sustained frame rate or execution time per action.

The rate limit follows [governor's burst quota](https://docs.rs/governor/latest/governor/struct.Quota.html) (MIT). The client has one synchronous capture loop and uses its existing monotonic clock to calculate the next allowed refresh time; it adds no scheduler or dependency. The upstream `_settle` after execution still relies on pixel changes after an action; receiving an element table earlier does not confirm that the action succeeded.

### Wayland frame timing

An AT-SPI notification may arrive before the compositor. If the client immediately resends the old image and tree reading consumes the only change notification, the new frame may not be sent until the next second. Now, only when a Private target has a pending notification and PipeWire still provides the same buffer frame as the previous capture, the client gives the compositor up to 32 ms. During this wait, `pump` waits at most 4 ms per iteration, with stop and task-end messages taking priority. If the new frame is still not ready, the client sends that frame and its corresponding element table; if a new frame is detected within the next 250 ms, it may send one additional update under the existing rate limit, without relying on a second notification. On-demand captures do not wait. These time limits apply to scheduling waits and exclude reading, encoding, transfer, and system scheduling delays.

Reuse Rust standard library [Weak::ptr_eq](https://doc.rust-lang.org/std/sync/struct.Weak.html#method.ptr_eq) to compare whether two reads came from the same `Arc` publication, without retaining old pixels or creating a thread. A new publication gets a new identity even when its contents are identical; the upstream JPEG comparison still determines whether the image actually changed.

From `clients/`, run `cargo test --locked -j1 -p freefall-client-core --lib runner::tests::stream_frame_follows_an_early_accessibility_event -- --exact`. On 2026-12-19, under a virtual clock, the only notification arrived at 0 ms and a new buffer frame became ready at 16 ms: the old version captured the old frame at 0 ms and did not capture the new frame until 1000 ms; after the fix, the first capture was at **16 ms**. If the frame became ready at 80 ms, the first send was at 32 ms and the follow-up at 82 ms; if the task ended at 8 ms or 16 ms, no capture occurred. This test runs the real client scheduling and capture flow with mock backend and transport; it is not an end-to-end measurement of actual Wayland or a natural-language task.

### Wayland frame memory cost

The client owns its pixels before returning each PipeWire buffer. A reader's pixels never change. An exact repeat can share the previous allocation; a sparse update can reuse the allocation only after the last reader releases it. The client then publishes a read-only [Arc shared frame](https://doc.rust-lang.org/std/sync/struct.Arc.html); querying dimensions no longer copies pixels, and the full frame no longer allocates a separate black canvas and pastes into it. Cropping, out-of-bounds black fill, portal authorization, and target checks remain. From `clients/`, run:

```bash
cargo test --release --locked -j1 -p freefall-linux --lib portal_dbus::tests::portal_frame_cost -- --ignored --exact --nocapture
```

Using synthetic BGRx frames, this compares the old Private read path (four pixel copies, RGB conversion, and canvas paste) with the shared-frame path. It compares outputs first, then alternates 21 measurements per path. It does not connect to a real desktop and excludes system capture, lock contention, scaling, JPEG, models, and network.

On 2026-12-19, release-build synthetic-frame time from read to RGB canvas (median / p95) fell from 6.65 / 8.57 ms to 1.67 / 1.96 ms at 1280×720, and from 16.95 / 20.11 ms to 3.89 / 5.26 ms at 1920×1080. These values cannot be subtracted directly from real desktop capture times.

### Wayland JPEG encoding

The desktop frontend defaults to a maximum width of 1280. At original size, BGR, RGB, BGRx and RGBx rows (including trailing alpha in place of `x`) can have padding or come from an in-bounds crop. They go directly to the locked [jpeg-encoder 0.6.1](https://docs.rs/jpeg-encoder/0.6.1/jpeg_encoder/enum.ColorType.html) (`(MIT OR Apache-2.0) AND IJG`). At 2×, 3× and 4× downscaling, the client averages blocks directly from the source rows, including in-bounds crops and rows with padding. At 3840×2160 this avoids a 23.73 MiB full-resolution RGB buffer. The client still checks window ownership and validates the entire source frame before reading a crop. Regions requiring black borders, other pixel layouts and larger factors use the canvas path.

From `clients/`, run the following commands. The first checks the packed layouts, odd dimensions, misaligned cropping, black padding, row padding, short frames, and ownership. The second compares complete JPEG bytes first, then alternates 21 measurements per path.

```bash
cargo test --release --locked -j1 -p freefall-linux --lib portal_dbus::tests::portal_jpeg_matches_canvas_for_packed_and_fallback_paths -- --exact
cargo test --release --locked -j1 -p freefall-linux --lib portal_dbus::tests::portal_jpeg_cost -- --ignored --exact --nocapture
```

On 2026-12-19, synthetic BGRx, from in-memory frame to JPEG, median / p95 (ms), comparing the canvas path and new path in the same binary. Includes scaling and encoding; excludes real desktop capture, network, models, and execution.

| Input → output | Original canvas | New path |
|---|---:|---:|
| 1280×720 → original size | 14.00 / 15.81 | 13.89 / 15.09 |
| 1920×1080 → original size | 33.28 / 52.86 | 32.78 / 52.94 |
| 1920×1080 → 960×540 | 19.88 / 21.76 | 10.48 / 12.79 |
| 2560×1440 → 1280×720 | 33.66 / 39.54 | 17.79 / 21.02 |

The main gain is at 2× downscaling. Original-size encoding mainly saves memory; no stable tail-latency improvement was observed. We did not add [yuvutils-rs](https://github.com/awxkee/yuvutils-rs) (no separate YUV conversion is needed) or [fast_image_resize](https://github.com/Cykooz/fast_image_resize/) (it would need to reproduce the original integer averages and edge rules exactly). We also did not enable the encoder's optional `simd`: in an AVX2 versus original scalar encoding comparison on this machine, at quality 70 across 69 dimension × 4 layout combinations, 80 of 276 items differed in JPEG bytes. For the same batch of pixels with only the layout changed and scalar encoding retained, all 276 items matched the original RGB encoding byte-for-byte.

### Byte-identical JPEG rows

Both X11 and PipeWire use the encoder's [ImageBuffer](https://docs.rs/jpeg-encoder/0.6.1/jpeg_encoder/trait.ImageBuffer.html) interface. For each requested row, the client extends the three output planes once, then applies the library's [integer RGB conversion](https://docs.rs/jpeg-encoder/0.6.1/jpeg_encoder/fn.rgb_to_ycbcr.html) to disjoint slices. On x86-64 with AVX2 the compiler can vectorize just that loop; other CPUs run the same Rust code without requiring AVX2. The encoder's own `simd` feature stays off. The DCT, sampling, quality 70, entropy coding and complete JPEG framing are unchanged.

The input starts at the crop origin and advances by the source stride, reading only the requested width. The final row needs no trailing padding. A 1280×720 in-bounds crop avoids a 2.64 MiB RGB canvas. This does not bypass the full-frame length check, ownership checks or X11 Private composition. Out-of-bounds crops still go through the black-backed canvas.

From `clients/`, compare against the original `Encoder::encode` API, not just two callers of the new path:

```bash
cargo test --locked -j1 -p freefall-linux --lib -- pixels::jpeg:: portal_jpeg_matches_canvas
cargo test --release --locked -j1 -p freefall-linux --lib -- jpeg_rows_cost jpeg_crop_cost --ignored --nocapture --test-threads=1
```

On 2026-12-21 (Ryzen 7 7435H), the earlier 69-size, four-layout comparison had **0 differences in 276 JPEGs** with the row adapter. The regular unit test covers widths 1–65 and 319×181; the larger comparison also included 960×540, 1280×720 and 1920×1080. Each timing below first checks complete JPEG equality, then alternates 21 measurements per path in one release binary. Median / p95 in ms, synthetic in-memory inputs, excluding capture, network and inference:

| Input | Original | Row adapter |
|---|---:|---:|
| 960×540 BGR | 7.99 / 8.26 | 6.84 / 7.34 |
| 1280×720 RGB | 12.27 / 12.85 | 10.48 / 12.42 |
| 1920×1080 BGRx, high detail | 29.77 / 30.44 | 25.05 / 29.56 |
| 1920×1080 RGBx, color blocks | 17.26 / 17.35 | 12.58 / 13.00 |
| 1280×720 crop of padded 1080p BGRx, including original canvas copy | 13.63 / 13.96 | 11.23 / 11.42 |

Reserving a quarter byte per pixel did not help consistently. [libjpeg-turbo](https://github.com/libjpeg-turbo/libjpeg-turbo) 3.2.0 (IJG/BSD-style licenses), tested separately through Pillow with preconverted RGB, took 7.29 ms median on the detailed 1080p pattern and 3.77 ms on the block pattern. Both JPEGs decoded successfully but differed from the originals at quality 70 with 4:2:0 sampling. It would also add native dependencies to the Rust client. [VA-API](https://github.com/intel/libva) (MIT) failed to initialize on this host's NVIDIA render node; no hardware timing was possible. [NVENC](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.0/nvenc-video-encoder-api-prog-guide/index.html) does not output JPEG, and [nvJPEG](https://docs.nvidia.com/cuda/nvjpeg/index.html) would require an additional proprietary CUDA library. No extra runtime is required for the row adapter.

### Optional TurboJPEG on Linux

The byte-identical Rust encoder remains the default. For faster encoding with **different JPEG bytes**, install the distribution's `libturbojpeg.so.0` (Ubuntu: `sudo apt install libturbojpeg0`) and start a new session:

```bash
TUXDIVE_JPEG=turbo .venv/bin/tuxdive
# Verify selection and the four input layouts with the runtime installed:
TUXDIVE_JPEG=turbo cargo test --locked -j1 --manifest-path clients/Cargo.toml -p freefall-linux --lib turbo_layouts_and_selection -- --ignored --nocapture
```

Unset `TUXDIVE_JPEG` and relaunch to revert. The first quality-70 encode reads the setting. [libloading](https://docs.rs/libloading/0.8.9/libloading/struct.Library.html) (ISC, already in the lockfile) resolves the system [TurboJPEG ABI](https://github.com/libjpeg-turbo/libjpeg-turbo/blob/main/src/turbojpeg.h) without linking or bundling the codec. `tjCompress2` accepts validated RGB, BGR, RGBx or BGRx rows with a pitch and encodes 4:2:0 at quality 70. A missing library or symbol selects Rust; an encoder failure retries that frame in Rust. Each condition warns once on stderr. No raw pixels leave the capture process for encoding.

On 2026-12-21, the release `Canvas::jpeg` API was measured with pre-rendered 1280×720 RGB frames and Ubuntu libturbojpeg 2.1.5 on a Ryzen 7 7435H. Two warm processes alternated 21 calls each; timing includes native buffer transfer but excludes rendering, IPC, decoding and OCR. Values are Rust → TurboJPEG. Pillow decoded both versions. Tesseract found the six expected labels per frame with either encoder, ignoring spaces; it also read some Canvas lines as extra characters in both versions. These four synthetic inputs do not establish general quality parity.

| Input | Median ms | p95 ms | JPEG bytes | RGB PSNR dB |
|---|---:|---:|---:|---:|
| English UI, 17 px | 5.70 → 1.40 | 6.34 → 2.09 | 20,248 → 20,241 | 42.92 → 42.95 |
| Chinese UI, 20 px | 5.82 → 1.38 | 6.51 → 1.94 | 19,971 → 19,929 | 43.03 → 43.03 |
| Colored HUD, 26 px | 5.64 → 1.39 | 6.33 → 1.97 | 23,871 → 23,624 | 38.95 → 39.25 |
| Canvas, 20 px and one-pixel lines | 6.16 → 1.66 | 7.18 → 2.05 | 55,138 → 52,819 | 32.93 → 33.21 |

### Shared Linux scaling path

The X11 private/cropped canvas and the three- and four-channel Wayland paths share fixed 2×2, 3×3 and 4×4 block sizes. A full-screen X11 ZPixmap keeps its source stride and uses the same `RawFrame` direct JPEG/scaling path as PipeWire; private X11 composition and other crops retain the black-backed canvas path. Each output channel is the integer sum divided once by the block area. Incomplete edges are discarded. On x86-64 with SSSE3, the four-channel 2× path sums pairs in 16-bit lanes, with a scalar tail for the last complete block. Other CPUs use portable Rust. The fourth channel and row padding never contribute. This reuses [Rust's x86-64 intrinsics](https://doc.rust-lang.org/std/arch/x86_64/) instead of adding [libyuv](https://github.com/lemenkov/libyuv) (BSD-3-Clause), whose scaling API does not guarantee the required integer rounding. The [JPEG encoder](https://github.com/vstroebel/jpeg-encoder) and quality 70 are unchanged.

From `clients/`, compare with the previous paths using synthetic data, without a desktop session:

```bash
cargo test --release --locked -j1 -p freefall-linux --lib -- pixels:: portal_dbus:: --test-threads=1
cargo test --release --locked -j1 -p freefall-linux --lib scale_cost -- --ignored --nocapture --test-threads=1
```

On 2026-12-20 (Ryzen 7 7435H, release build), each pair was checked for identical output before 21 alternating timed runs per path. The RGB canvas benchmark measures only scaling, excluding cloning and JPEG. Median / p95 in milliseconds:

| RGB canvas | Previous | Fixed block size |
|---|---:|---:|
| 1920×1080 → 960×540 | 8.45 / 9.04 | 1.25 / 1.62 |
| 3840×2160 → 1280×720 | 23.31 / 24.29 | 4.37 / 5.35 |
| 3840×2160 → 960×540 | 17.18 / 18.51 | 3.63 / 4.12 |

The Wayland benchmark includes scaling and JPEG, comparing against the previous direct 2× implementation for packed full frames and the previous RGB canvas elsewhere. The cropped case skips the first row and column of a frame with 16 bytes of padding per row. Median / p95 in milliseconds, with complete JPEG byte equality checked before timing:

| BGRx frame → JPEG | Previous | Direct blocks |
|---|---:|---:|
| 1920×1080 → 960×540 | 8.92 / 9.91 | 7.77 / 8.77 |
| 2560×1440 → 1280×720 | 17.35 / 21.93 | 14.32 / 18.74 |
| 1919×1079 crop → 959×539 | 23.84 / 27.15 | 8.82 / 11.01 |
| 3840×2160 → 1280×720 | 46.90 / 56.90 | 16.98 / 21.51 |
| 3840×2160 → 960×540 | 28.66 / 32.51 | 9.25 / 10.33 |

At four million source pixels or more, the portable scaler can split the output by whole rows. It uses up to four threads including the caller, limited by available parallelism. [Scoped threads](https://doc.rust-lang.org/std/thread/fn.scope.html) let workers borrow frame data without a new [Rayon](https://github.com/rayon-rs/rayon) thread pool. Smaller frames and the SSSE3 path stay serial.

From `clients/`, run `cargo test --release --locked -j1 -p freefall-linux --lib -- stripe_cost portal_jpeg_cost --ignored --test-threads=1 --nocapture`. Each pair must produce identical bytes before 21 alternating runs. On December 20, 2026, scaling alone measured:

| 3840×2160 input | Serial median / p95 (ms) | Split by row median / p95 (ms) |
|---|---:|---:|
| RGB 2× | 5.060 / 5.701 | 2.456 / 3.024 |
| RGB 3× | 3.640 / 3.790 | 1.760 / 2.189 |
| BGRx 3× | 4.657 / 5.117 | 2.382 / 2.765 |
| BGRx 4× | 3.715 / 4.719 | 1.982 / 2.487 |

In the same run, encoding 2560×1440 BGRx to 1280×720 JPEG took **15.10 / 15.80 ms** via the RGB canvas versus **12.05 / 12.60 ms** directly from source rows. This compares the two in-memory paths, not X server reads. To check full-screen capture and Private window isolation on a separate X server, run `GDK_BACKEND=x11 clients/linux/scripts/e2e.sh` from the repository root with Xvfb installed.

These are separate in-memory measurements, not additive savings or end-to-end task times. They exclude compositor delivery, network, inference and actions. To roll back, rebuild and reinstall the previous revision's Linux binaries; no settings or data migration is required.

### Reusing a published frame

Each [PipeWire](https://gitlab.freedesktop.org/pipewire/pipewire-rs) publication gets a fresh identity, even when the display is still. Only the immediately preceding publication in this stream can supply cached pixels. If it has an encoded JPEG, the producer checks dimensions, stride, format and length. It compares rows in one pass. **Only full byte equality** permits sharing, including inter-row padding but excluding unused space after the last pixel. With a scaled result available it records changes up to one eighth of the crop height, stopping at the next changed row. Without one it stops at the first difference. A mapped input is compared before returning the buffer. A linear DMA-BUF is still copied under synchronization first. No comparison runs under the publication lock. Pausing, renegotiating the format or closing the stream clears the slot.

The immutable pixels hold one successful JPEG via [OnceLock](https://doc.rust-lang.org/std/sync/struct.OnceLock.html). Reuse also requires the same pixel region, maximum width and window owner including process start time. A mismatch re-encodes without adding a second cache entry. The old identity is a weak reference, not a frame history. Each capture still checks ownership, sends a complete JPEG and supplies a new sequence, timestamp, metadata and any applicable element table. This keeps the existing [WebSocket transport](https://github.com/snapview/tungstenite-rs) and [pipewire-rs](https://gitlab.freedesktop.org/pipewire/pipewire-rs) (MIT); a separate [bytes](https://github.com/tokio-rs/bytes) buffer would not establish equality or ownership.

From `clients/`, run `cargo test --release --locked -j1 -p freefall-linux --lib portal_dbus::tests::portal_repeat_cost -- --ignored --exact --nocapture`. On 2026-12-19, synthetic 1920×1080 BGRx; each group checked bytes first, then alternated 21 measurements. With a maximum width of 1280, median / p95 for re-encoding versus rereading the same publication were **9.486 / 10.002 ms** and **0.021 / 0.038 ms**, respectively; at original size they were **31.286 / 33.471 ms** and **0.140 / 0.187 ms**. The extra retained JPEGs were 192690 and 1118271 bytes, respectively; actual size depends on content.

A separate measurement released the cache before each first encoding. At maximum width 1280, the uncached control measured 9.755 / 10.950 ms and first encoding measured 9.592 / 12.526 ms; at original size, the results were 30.214 / 31.100 ms and 30.415 / 30.914 ms. First encoding showed no stable gain and requires one JPEG copy. That test measured repeated reads of one publication, not reuse across publications.

`publication_cost` on December 21, 2026 (Ryzen 7 7435H) compared two publication slots, each alternating the same two synthetic BGRx inputs, with no other reader holding the previous frame. It checked JPEG equality before 21 alternating runs per path. The measurement includes publication, scaling and JPEG output, not buffer delivery, GPU synchronization, network or model time. Median / p95 in milliseconds:

| Adjacent buffers → JPEG, width cap 1280 | Always copy and encode | Compare and reuse |
|---|---:|---:|
| 1080p identical | 8.64 / 9.10 | 0.80 / 0.95 |
| 1080p 32×32 patch | 8.82 / 9.73 | 7.88 / 8.10 |
| 1080p full redraw | 8.96 / 9.26 | 8.99 / 9.50 |
| 4K identical | 16.83 / 19.07 | 3.30 / 3.96 |
| 4K first pixel changed | 18.57 / 20.57 | 15.65 / 16.44 |
| 4K last pixel changed | 19.28 / 21.49 | 15.25 / 16.92 |
| 4K penultimate row, one pixel changed | 17.54 / 19.10 | 14.02 / 15.77 |
| 4K 32×32 patch | 16.62 / 19.03 | 14.04 / 14.52 |
| 4K full redraw | 19.37 / 23.53 | 19.67 / 23.36 |

The desktop producer compares borrowed buffers outside the publication lock. For a sparse change it takes the lock briefly to reclaim an exclusively owned publication with [`Arc::try_unwrap`](https://doc.rust-lang.org/std/sync/struct.Arc.html#method.try_unwrap) and checks exclusive access to the pixels with `Arc::get_mut`. It copies only the changed source rows (including any inter-row padding) or verified rectangle spans, resets the JPEG cache and publishes a new identity. If a reader still holds the publication or shares the pixels, it copies the full incoming image outside the lock. That case can cost a scan **and** a copy. A synchronized DMA-BUF copy is already owned and is moved, not copied again. Unencoded intermediate frames skip comparison. The Python portal helper reads raw RGB without populating the desktop JPEG cache.

### Local-change handling

A changed PipeWire publication cannot safely splice JPEG bytes without changing the JPEG stream: the existing encoder has no restart boundaries, and DC predictors and Huffman state cross MCU rows. TuxDive therefore keeps the byte-exact JPEG path. When the previous publication has already produced the same packed 2×, 3× or 4× scaled crop, the exact publication comparison records the changed source rows once. The next frame clones the previous scaled RGB buffer and recomputes only output rows whose source box contains a changed row, then encodes the complete RGB buffer with the existing quality and color layout. This preserves complete-frame delivery, pixel precision and decoder compatibility.

This can retain the previous JPEG and scaled pixels alongside the current result, but it does not hold a chain of old originals. Changed owner (including PID reuse), crop or width limit prevents scaled-row reuse. Full-size PipeWire frames, layouts requiring color conversion and larger changes keep the full scaling or encoding path.

`scaled_local_changes_reuse_unchanged_output_rows_without_changing_jpeg` checks three- and four-byte inputs at all three scale factors, offset crops, multiple changes in the same output row, ignored edges, owner changes and full redraws against fresh encodes. `sparse_publication_reuses_only_exclusive_bytes_and_always_advances` also checks that held readers retain the original bytes and JPEG across publications. Reproduce both benchmarks from `clients/` with:

```bash
cargo test --release --locked -j1 -p freefall-linux --features pipewire --lib -- local_change_cost publication_cost --ignored --test-threads=1 --nocapture
```

`local_change_cost` instead keeps the previous pixels shared on both paths, so both run comparison and a full input copy. The control then scales from scratch; the other path reuses scaled rows and caches the new JPEG. Both return complete JPEG bytes. On December 21, 2026, the same release build measured the following median / p95 times in ms:

| Frame and changed band | Full scale | Changed rows |
|---|---:|---:|
| 1080p, first | 10.27 / 14.38 | 9.96 / 12.73 |
| 1080p, middle | 10.75 / 11.54 | 9.84 / 11.70 |
| 1080p, last | 9.45 / 9.77 | 8.99 / 9.75 |
| 4K, first | 20.10 / 21.82 | 18.12 / 19.80 |
| 4K, middle | 39.66 / 44.35 | 37.20 / 43.20 |
| 4K, last | 39.30 / 58.45 | 36.71 / 59.02 |

Absolute times varied substantially between cases. Compare within a row only: lower medians did not always mean lower p95. Do not add these differences to the publication results above.

The Python Brain also compares each immutable packet's length and JPEG bytes [in place](https://docs.python.org/3/library/stdtypes.html#bytes.startswith) before slicing. On an exact repeat it reuses the validated payload, not the observation or privacy decision. A separate local comparison with `950d04a` alternated 31 prebuilt packets per implementation using the same synthetic 1,149,626-byte JPEG. Median / p95 `Session.media` time fell from 96.2 / 147.0 to 58.1 / 93.1 µs. A separate `tracemalloc` sample during one repeat measured 1,149,803 versus 968 bytes of peak new Python allocations, excluding the incoming packet. Run `PYTHONPATH=src .venv/bin/python -m pytest tests/test_frame_receive.py` from the repository root to check exact matching, fresh metadata, guard behavior and the absence of a repeat payload slice.

### Native damage rectangles

No extra permissions or switches are needed. Both paths still read the entire authorized raw image. A rectangle is a hint, never a reason to skip a privacy check or assume that pixels elsewhere stayed unchanged. The client merges hints into one bounding box, accepts at most one eighth of the source area, and compares **every byte outside it**, including padding. It rounds out to whole box-filter cells relative to the crop or the black canvas, not the window origin. A missing, invalid, overly broad or incomplete hint leaves the ordinary row comparison or full composition available. Changed output is still a complete JPEG at the same quality.

- **PipeWire:** The client requests up to 16 [SPA VideoDamage regions](https://github.com/PipeWire/pipewire/blob/master/spa/include/spa/buffer/meta.h) and stops at the first empty entry or the end. The pinned Rust buffer API exposes data but not metadata, so a scoped dequeue guard returns the original buffer on every exit. Only an exclusive original can be patched in place. The previous scaled crop is reused only for matching packed 2×–4× input. As in [WebRTC's Wayland capture](https://chromium.googlesource.com/external/webrtc/+/5a85bd314e21377c9261b332e75d5adb027e4af4/modules/desktop_capture/linux/wayland/shared_screencast_stream.cc), damage is separate from cropping; these hints never change the share or crop.
- **X11 Private:** The existing XDamage repaint guard stays in charge. Following the [WebRTC X11 region technique](https://webrtc.googlesource.com/src/+/cd09858f4a3f45e2c60508ababac6031986cdf7d/modules/desktop_capture/linux/x11/screen_capturer_x11.cc), the client collects accumulated damage with XFixes, or uses the event box when regions are unavailable. It retains one raw image, output canvas and JPEG for one complete BGRx/RGBx client only. The same target instance, window, geometry, clip, format, stride and width cap must match. A verified patch includes neighboring source pixels and black padding required by the filter. Exact repeats can reuse the JPEG, never the authorization or Canvas observations. Remaps and other structure events invalidate the cache. Partial windows, multiple windows and other layouts still use ordinary black-background composition. A failed Private read never switches to the root window.

The implementation uses the existing x11rb, pipewire-rs and pixel routines; no external capture implementation was imported. Reproduce from `clients/`:

```bash
cargo test --locked -j1 -p freefall-linux --features pipewire --lib -- damage_request tall_damage patch_matches_black_border
FREEFALL_LINUX_E2E=1 xvfb-run -a -s '-screen 0 1280x800x24 -nolisten tcp +extension COMPOSITE +extension RANDR' cargo test --locked -j1 -p freefall-linux --lib xvfb_damage -- --ignored --nocapture
cargo test --release --locked -j1 -p freefall-linux --features pipewire --lib rectangle_cost -- --ignored --test-threads=1 --nocapture
```

December 21, 2026, Ryzen 7 7435H, synthetic 1920×1080 BGRx, width cap 1280. Each benchmark checked JPEG equality before 21 alternating measurements per path. Median / p95 in milliseconds:

| Work through JPEG | Previous path | Verified rectangle or repeat |
|---|---:|---:|
| PipeWire publication, 12×1080 edit | 8.08 / 11.18 | 7.24 / 7.91 |
| X11 Private composition, 12×1080 edit | 9.68 / 9.96 | 7.91 / 8.54 |
| X11 Private composition, unchanged | 9.71 / 10.09 | 1.80 / 2.16 |

PipeWire compares the previous row algorithm with a rectangle, without a concurrent reader. Both X11 paths include an owned input copy and an eight-pixel black border. These are **processing times**, not capture or session latency: they exclude X server reads and region queries, PipeWire delivery, GPU synchronization, transport and inference. Separately, Xvfb exercised two real draws across window listings, a repeat and an unmap. A private PipeWire 1.6.2 daemon with a synthetic 320×180 source delivered four alternating frames with an 8×180 damage strip. This did not test a live Wayland desktop portal.

### X11 shared-memory reads

Every X11 image read (the full-screen root and each Private Composite pixmap) first tries [MIT-SHM](https://www.x.org/releases/X11R7.7/doc/xextproto/shm.html) 1.2. The client creates a close-on-exec `memfd`, maps it, passes the descriptor with `ShmAttachFd`, and asks `ShmGetImage` for the same drawable, rectangle and ZPixmap layout as `GetImage`. The server writes pixels into that segment rather than streaming them through the socket. After the reply arrives, the client copies the reported bytes into its own buffer, so later reads cannot alter a published frame. A reused segment keeps old bytes in row padding, where `GetImage` sends zeros, so the client clears that padding. The segment grows in whole MiB to the largest read size so far, for example about 32 MiB at 4K, and lives as long as the X connection.

No permission, setting or authorization changes. Remote displays, servers without SHM 1.2 and failed attachments use `GetImage` for the rest of the connection. A failed shared read is repeated with `GetImage`, so real errors such as a rectangle outside a window still come from the server and never fall back to other pixels. Following x11rb's [shared-memory example](https://docs.rs/crate/x11rb-async/latest/source/examples/shared_memory_async.rs), the code enables x11rb's existing `shm` feature. Direct `memfd_create`, `ftruncate`, `mmap` and `munmap` calls avoid adding another crate.

`shared_reads_match_get_image` compares shared and ordinary reads byte for byte for full and partial root reads, a window drawable, odd widths and a repeated size. It also checks that an invalid rectangle fails on both paths. It passed on isolated Xvfb servers at depths 24, 16 and 8. `shared_read_cost` alternates both paths 21 times on the root window after checking that the bytes match. December 21, 2026, Ryzen 7 7435H, isolated 3840×2160×24 Xvfb, release build (load average about 3 during the run). Median / p95 in milliseconds:

| Root read into an owned buffer | `GetImage` | MIT-SHM |
|---|---:|---:|
| 1920×1080 | 4.48 / 6.21 | 2.41 / 2.95 |
| 3840×2160 | 19.54 / 23.40 | 7.86 / 8.55 |

Xvfb renders in system memory. On a GPU-backed server, the server may need to read pixels back from the GPU for either path. Reproduce from `clients/`:

```bash
FREEFALL_LINUX_E2E=1 xvfb-run -a -s '-screen 0 1280x800x16 -nolisten tcp' cargo test --locked -j1 -p freefall-linux --lib shared_reads_match_get_image -- --ignored
FREEFALL_LINUX_E2E=1 xvfb-run -a -s '-screen 0 3840x2160x24 -nolisten tcp' cargo test --release --locked -j1 -p freefall-linux --lib shared_read_cost -- --ignored --nocapture
```

### Private window composition

X11 checks Damage after reading the target pixmaps and converts only the authorized intersection of each surviving BGRx/RGBx source directly into the black canvas. The same row conversion handles cropped PipeWire canvases. Unusual layouts keep the original RGB fallback. This reuses the existing SSSE3 and scalar converters rather than adding another [image library](https://github.com/image-rs/image). `private_paste_cost` measures one in-memory window with eight pixels of border, excluding X server reads and JPEG. From `clients/`, run `cargo test --release --locked -j1 -p freefall-linux --features pipewire --lib private_paste_cost -- --ignored --nocapture`. December 20, 2026, median / p95 in ms:

| Source / visible width | Full RGB then paste | Direct composition |
|---|---:|---:|
| 1080p / 1920 | 2.26 / 2.43 | 1.22 / 1.35 |
| 1080p / 480 | 1.14 / 1.79 | 0.42 / 0.66 |
| 4K / 3840 | 10.57 / 11.85 | 6.82 / 7.41 |
| 4K / 960 | 6.92 / 8.20 | 2.36 / 3.24 |

For the isolated integration test, set `FREEFALL_PYTHON="$PWD/.venv/bin/python"` alongside `GDK_BACKEND=x11` when running `clients/linux/scripts/e2e.sh` to include the loopback Python Brain with a scripted model.

### X11 and Python Wayland helper: RGB conversion

X11, `freefall-portal`, and Wayland paths that need a canvas still convert BGRx/RGBx to tightly packed RGB. On x86_64, SSSE3 is detected using the [Rust standard library runtime detection](https://doc.rust-lang.org/std/macro.is_x86_feature_detected.html). When supported, each operation reads 4 pixels from the valid range of the current row and uses `_mm_shuffle_epi8` to select 12 color bytes, without reading row-end padding. The remaining 0–3 pixels, other architectures, and devices without SSSE3 use scalar conversion. This only reorders bytes; it does not enable SIMD arithmetic in the JPEG encoder. We did not add [rgb](https://github.com/kornelski/rust-rgb), because type conversion alone cannot remove the fourth channel. Other masks, byte orders, and 24-bit pixels continue to use the original conversion. The helper program still outputs two big-endian 32-bit dimensions followed by RGB bytes.

From `clients/`, run `cargo test --release --locked -j1 -p freefall-linux --lib portal_dbus::tests::packed_rgb_cost -- --ignored --exact --nocapture`. The benchmark first compares complete RGB output, then alternates 21 measurements per path; each 1919-pixel row has 4 bytes of padding, and the final row has none. Measures in-memory conversion only, excluding desktop reads, process communication, scaling, and encoding.

On 2026-12-19, this machine's Ryzen 7 7435H, original scalar `extend` → runtime-dispatched `rows`, median / p95 (ms):

| Pixel format and size | Scalar | New path |
|---|---:|---:|
| BGRx 1920×1080 | 1.356 / 1.544 | 1.142 / 1.238 |
| BGRx 1919×1080 | 1.436 / 1.613 | 1.204 / 1.352 |
| RGBx 1920×1080 | 1.327 / 1.558 | 1.177 / 1.478 |
| RGBx 1919×1080 | 1.258 / 1.844 | 1.147 / 1.616 |

Another candidate pre-zeroed each row and wrote pixels one at a time. In the earlier 1080p BGRx comparison, it increased time from 1.530 ms to 2.218 ms and was not adopted. Retesting `portal_jpeg_cost` with the accelerated canvas, median canvas → direct-scale encode time at max width 1280 was 16.514 → 8.887 ms at 1080p and 27.923 → 14.720 ms at 1440p. At original size, 720p was 14.876 → 15.433 ms and 1080p was 33.878 → 32.762 ms; original-size encoding still showed no consistent latency advantage.

From `clients/`, the manual Portal benchmarks above can be rerun serially with `cargo test --release --locked -j1 -p freefall-linux --lib portal_dbus::tests -- --ignored --test-threads=1 --nocapture`. First encoding, repeated reads, and RGB conversion are overlapping or mutually exclusive paths; their gains cannot be added.

### Browser comparison

The CDP benchmark launches an isolated synthetic Chromium profile and uses only `127.0.0.1`. On 2026-12-17, with 30 repetitions, three warm-up rounds and 138 AX nodes / 13 form rows, the measured steady-state results were:

| Read path | Payload median | Median | p95 |
| --- | ---: | ---: | ---: |
| `Accessibility.getFullAXTree` | 66,129 B | 3.951 ms | 5.084 ms |
| `DOMSnapshot.captureSnapshot` | 8,384 B | 0.849 ms | 1.021 ms |
| `Page.captureScreenshot` (browser-local JPEG control) | 35,998 B | 34.180 ms | 51.129 ms |

The one-time `Accessibility.enable` setup took 38.327 ms in this run; the Rust adapter now sends it only once per long-lived websocket instead of once per tree read. Its password filtering also pre-indexes protected backend node IDs once per DOM snapshot, avoiding a repeated document scan for every AX node. The high screenshot p95 occurred under a loaded host and is reported rather than discarded. `Page.captureScreenshot` is not the Wayland/PipeWire baseline and is only a browser-local control. No pixels, input or model calls were made. The result supports using a compact DOM snapshot as the browser fast path, while keeping AX for semantics and screenshot fallback for canvas/custom-rendered content.

`clients/linux/src/cdp.rs` is a read-only CDP adapter for a caller that has already selected and PID-bound a browser target. It accepts only a concrete loopback `ws://` endpoint, maps CDP AX nodes plus DOM layout into the existing `AxNode` shape, drops ignored nodes and password values, and never evaluates JavaScript or dispatches browser actions. It is deliberately not an automatic remote-debugging-port scanner or an action backend; production actions remain on the existing AT-SPI path until browser-window coordinate calibration is verified.

### Canvas compositor layers (opt-in)

Canvas drawing commands do not create DOM elements. Chromium's `LayerTree` can still identify the compositor layers associated with a canvas. This standalone reader does not change the normal planner, input executor or screenshot flow:

```bash
make linux-canvas
# PAGE_WS_URL must be copied from the user-selected page target of a
# browser that the user intentionally started with a loopback CDP endpoint.
printf '%s\n' "$PAGE_WS_URL" | .venv/bin/tuxdive-canvas "$BROWSER_PID"
```

The reader accepts only `ws://127.0.0.1:PORT/devtools/page/ID`. It checks the established socket against the browser PID and its start time before the WebSocket handshake. It receives a [DOM snapshot](https://github.com/ChromeDevTools/devtools-protocol/blob/master/pdl/domains/DOMSnapshot.pdl) locally, but does not output DOM text, attributes, form values, URLs or debug labels. It never evaluates JavaScript, forces a redraw, takes a screenshot, sends input or follows redirects.

- `documents` preserves every document in the selected target's snapshot, including wrappers without canvases. `parentDocumentIndex` and `ownerBackendNodeId` come from Chromium's `contentDocumentIndex` links. The reader does not attach to separate iframe targets.
- `canvases` carries `documentIndex`, the resolved `frameId` when available, and `documentXYWH` in that document's coordinates, **not screen coordinates**. Only exact `backendNodeId` matches populate `layerIds`. Equal sizes or positions are not evidence of ownership.
- `layers` contains compositor geometry, parent IDs and paint counters. `painted` contains only `LayerTree.layerPainted` clips whose layer has an exact Canvas owner; each clip is in that layer's local coordinates, with the matching `documentIndex` and `backendNodeId`. It is an incremental hint, not a complete scene description.
- `layerStatus: available` means a tree arrived, not that every canvas has a layer. `not-composited` means Chromium reported no tree; `no-event` means none arrived during the bounded read. Neither displaces pixel/OCR observation.

#### Persistent observations and local vision

For a persistent connection, write the endpoint once and then one blank line per additional sample. Read one JSON line per request. Close stdin to stop. For example, to take three samples:

```bash
printf '%s\n\n\n' "$PAGE_WS_URL" | .venv/bin/tuxdive-canvas "$BROWSER_PID" --stream
```

The reader enables `LayerTree` once. On each request it processes queued events and refreshes DOM ownership; it does not poll or capture frames while idle. A disconnected target requires a new explicit connection. Each reply includes the current tree; after the first, `layerDelta.changed` lists new or changed layer IDs (including owner changes) and `removed` lists vanished IDs. Up to 256 paint events are buffered between samples. Clips are consumed once and discarded on owner changes. Neither an empty delta nor missing clips prove that pixels stayed the same. This follows the replacement-tree semantics of [DevTools' LayerTreeModel](https://github.com/ChromeDevTools/devtools-frontend/blob/main/front_end/panels/layers/LayerTreeModel.ts) without importing its UI or attaching to other targets.

`viewportCSS` reports the visual viewport's page offset and CSS dimensions. `viewportXYWH` is the Canvas content box in that viewport, clipped through its iframe owners and the viewport. It uses Chromium's [root-viewport quads](https://chromium.googlesource.com/chromium/src/+/main/third_party/blink/renderer/core/inspector/inspector_highlight.cc) and [layout metrics](https://github.com/ChromeDevTools/devtools-protocol/blob/master/pdl/domains/Page.pdl), not `documentXYWH`: at 2× device scale Chromium returned 246×90 document units for a 123×45 CSS canvas. Projection checks at most 16 canvases and 32 distinct boxes. Missing owners, non-axis-aligned quads, pinch zoom, changed viewport metrics or offscreen content can leave a canvas without a projection. Boxes do not establish visibility through overlays or CSS masks.

For an **already authorized, matching JPEG**, provide the web content rectangle in final JPEG pixels, excluding tabs, toolbars and scrollbars. For example, if that rectangle begins at (20, 60) and measures 1200×600 pixels:

```bash
printf '%s\n' "$PAGE_WS_URL" | .venv/bin/tuxdive-canvas "$BROWSER_PID" | \
  TUXDIVE_VISUAL=ocr .venv/bin/python -I -m freefall.capture.canvas --viewport 20 60 1200 600 frame.jpg
```

For replay, pass one matching JSON line per JPEG in order, with the same placement, or call `CanvasVision().observe(frame, snapshot, viewport_xywh)` on **one retained instance per page** and supply the current placement each time. The caller must verify the selected tab, timing and content origin. Aspect and bounds checks cannot distinguish a different tab or a shifted window of the same size. The live X11 Private path below checks these independently; replay does not. Unlike [Playwright's screenshot path](https://github.com/microsoft/playwright/blob/main/packages/playwright-core/src/server/chromium/crPage.ts), this uses measured JPEG-to-viewport ratios, not a new capture or inferred device scale.

The output contains estimates in full JPEG pixel coordinates. Each call decodes once and analyzes up to four crops totaling at most one frame of pixels. Identical grayscale crops reuse regions and successful OCR even when other pixels changed. `TUXDIVE_VISUAL=regions` omits text; `ocr` sends only the crop to local Tesseract and prints **untrusted, potentially sensitive screen text** to stdout. Do not log it. An unavailable projection never triggers full-frame OCR. Omit `--stream` for the original single read; omit the Python stage for geometry only.

Run `.venv/bin/python -I scripts/check_linux_canvas.py` with sandboxed Chromium installed. It checks PID rejection, privacy projection, two equal-sized canvases at identical document-local coordinates, nested iframe borders, scrolling, 2× scale, connection reuse and motion in matched **synthetic** JPEGs. On December 21, 2026, seven paired release-build reads of this isolated page took a median **56.16 ms one-shot vs 4.63 ms warm**. The one-shot time includes process startup, connection, subscription and the initial event drain. Both include DOM and box queries; neither includes capture, OCR or model time.

A separate synthetic test alternated motion **outside** a stationary 240×100 button crop on 640×360 JPEGs (`tests/test_visual.py` fixture, English Tesseract, seven samples per path after warm-up). Median times including JPEG decode were **125.90 ms** for full-frame OCR, **106.87 ms** for fresh crop OCR and **0.84 ms** for exact crop reuse. Both OCR paths found `PLAY`; only full-frame OCR saw the external `SCORE`. These paths cover different areas; reuse does not apply to changed crop pixels.

#### Automatic Canvas placement on X11

This opt-in uses **one selected Chromium page** during a Private session. It needs a local browser you control, its page WebSocket URL, XRes local PIDs and a working Chromium AT-SPI bridge. Use a dedicated browser profile. Treat the endpoint like a secret: do not put it on the command line or in logs. In Bash, from the repository root after `make linux-app`:

```bash
(
  endpoint=$(mktemp) || exit 1
  trap 'rm -f -- "$endpoint"' EXIT
  read -rs -p 'Selected ws://127.0.0.1:PORT/devtools/page/ID: ' page || exit 1
  printf '\n'
  printf '%s\n' "$page" > "$endpoint" || exit 1
  unset page
  TUXDIVE_CANVAS_ENDPOINT_FILE="$endpoint" .venv/bin/tuxdive
)
```

Select the browser as the Private app, review the sharing prompt, then focus the chosen page. No viewport coordinates are needed. The client opens the file only on an eligible Private grab after consent. It must be a regular file owned by you, at most 512 bytes and inaccessible to group and others (e.g. mode `0600`). Restart the session to change pages or recover from a disconnected endpoint. To disable, quit and relaunch without `TUXDIVE_CANVAS_ENDPOINT_FILE`.

- The X11 client PID, process start time, accepted loopback socket and AT-SPI application must agree. The [Chromium Linux accessibility implementation](https://chromium.googlesource.com/chromium/src/+/main/ui/accessibility/platform/ax_platform_node_auralinux.cc) supplies the active frame's `EMBEDS` relation, the web document's screen bounds and its `URI` via [AT-SPI Document](https://github.com/GNOME/at-spi2-core/blob/main/xml/Document.xml). The browser window bounds alone include the toolbar.
- The [focused web area](https://chromium.googlesource.com/chromium/src/+/dfbe719aa3f11c5ba130b5aee75bb2b200eb2601/third_party/blink/renderer/modules/accessibility/ax_node_object.cc), page ID, document root, URL, native focus, window geometry and zoom-adjusted viewport are checked around the X11 pixmap read. The client does not enumerate tabs or take a CDP screenshot. It compares URLs locally and discards the raw DOM snapshot. Matching samples are evidence, not an atomic snapshot or proof against occlusion.
- Only a single fully captured client with matching samples supplies `media.frame.meta.canvas_boxes`: at most 16 `[node, x, y, width, height]` estimates in the corresponding JPEG. They are **not** action targets. The Brain analyzes up to four crops, including when an AX table exists. The full authorized JPEG still reaches the model; crop OCR does not cover text outside those boxes.
- Missing or conflicting evidence, multiple windows, unsupported scaling, screen sharing and Wayland use the normal observation policy. Private capture never expands to the whole screen. The two checks add synchronous work; the standalone timings above do not measure this path.

##### Event-driven Canvas discovery

A full [DOM snapshot](https://github.com/ChromeDevTools/devtools-protocol/blob/master/pdl/domains/DOMSnapshot.pdl) with one document and one projected Canvas can seed a candidate for up to two seconds. Only the root ID, Canvas backend ID and discovery time are retained for reuse. Each sample still checks the live root, native window, document and viewport. It rereads the box and uses [DOM.getNodeForLocation](https://github.com/ChromeDevTools/devtools-protocol/blob/master/pdl/domains/DOM.pdl) at the projected center to check the exact node and frame. A hit never selects a new target. A miss, missing box, changed root or expired candidate requires full discovery. An additional Canvas introduced without any event may not be discovered until the two-second refresh. The full JPEG is never skipped.

XDamage and window events invalidate the candidate for the next sample, as do target [AT-SPI object events](https://gnome.pages.gitlab.gnome.org/at-spi2-core/devel-docs/doc-org.a11y.atspi.Event.Object.html) and Chromium layer-tree replacements. A paint clip alone cannot establish a change in ownership. Unlike [WebRTC's desktop region capture](https://chromium.googlesource.com/external/webrtc/stable/webrtc/+/master/modules/desktop_capture/screen_capturer_x11.cc), this uses damage as an invalidation signal, not permission to reuse old screen pixels. It uses the existing X11, D-Bus and CDP clients, not a desktop-wide listener or injected page code. Failed subscriptions, nested documents and multiple canvases keep full discovery. Static pages need not send an initial layer tree; capture never waits for one.

Run `/usr/bin/python3 -I clients/linux/fixtures/canvas_fixture.py` with Cargo, Xvfb, xauth, D-Bus, AT-SPI, Python D-Bus and GI bindings for GTK 3 and Soup 3. This uses a real GTK window and X11 capture with **synthetic** AT-SPI and CDP peers. It checks painted pixels, focus loss, scrolling, a URI mismatch, XDamage, paint versus tree events, silent node replacement and AT-SPI invalidation on one connection.

Run `.venv/bin/python -I scripts/check_linux_canvas.py --discovery 0` and repeat with `--discovery 1000` for a static, single-canvas page with zero or 1,000 text spans in isolated headless Chromium. The release test alternates forced full and event-driven projections on the same socket for 11 pairs. Every pair must agree on the node and CSS box at 2× scale. At least seven event-driven reads must actually reuse the candidate. All 11 count toward the median, including any rediscovery. The test also forces expiry and a mismatched document root. Neither test establishes end-to-end performance or compatibility on a graphical Chromium desktop.

On December 21, 2026, median full vs event-driven projection time was **0.738 vs 0.603 ms** with zero spans and **12.315 vs 1.608 ms** with 1,000 spans (11/11 verified hits in each run). This measures discovery and viewport projection only, not the surrounding focus checks, D-Bus, screenshot, OCR or model. In the separate ten-frame Xvfb test, 18 samples included two early rejections, seven full DOM reads and ten hit checks (one mismatch required rediscovery).

#### Paint diagnostics

Paint diagnostics are off by default. Set the variable on the reader, not on `printf`:

```bash
printf '%s\n' "$PAGE_WS_URL" | TUXDIVE_CDP_PAINT_COMMANDS=1 .venv/bin/tuxdive-canvas "$BROWSER_PID"
TUXDIVE_CDP_PAINT_COMMANDS=1 .venv/bin/python -I scripts/check_linux_canvas.py
```

The reader attempts up to 16 exact Canvas-owned layers. `paintCommands` counts allowlisted compositor operations from [LayerTree.snapshotCommandLog](https://github.com/ChromeDevTools/devtools-protocol/blob/master/pdl/domains/LayerTree.pdl) (`result.commandLog`); unknown names count as `other`. These are not the application's original JavaScript calls. An empty log yields `commands: {}`. A failed attempt appears separately in `paintCommandFailures` with stage `snapshot`, `log`, `format` or `release`. Both lists identify the layer, backend node and document. No raw command arguments, images, text or browser error messages are exported. The reader requests release even on a log error and stops taking snapshots if release fails.

In the isolated Chromium fixture, the animated CSS gradient on the main canvas produced `drawPaint` and `drawRect`, while both 2D content layers rejected `makeSnapshot` (no picture). Ownership identifies the canvas, not which pixels or game objects its application drew. Do not interpret missing commands or paint clips as an unchanged frame.

This benchmark is not a product execution mode yet. The normal path remains: one user sentence → the unchanged Freefall planner/decider/safety/executor chain → Linux client action. Structured observation remains an input-side optimization and does not introduce a new Brain or command protocol.

## Linux `open` command

`open "Name"` can resolve desktop entries (`$XDG_DATA_HOME/applications`, `~/.local/share/flatpak/exports/share/applications`, `/var/lib/flatpak/exports/share/applications`, `$XDG_DATA_DIRS/applications`), folder names or paths (for example, `~/Downloads`, `home`, `desktop`), and validated `http://`, `https://`, and `mailto:` links (as plans only). Launching uses `gio launch`, `gtk-launch`, or `xdg-open`, never a shell. Other schemes, userinfo, malformed escape sequences, and control characters are rejected. Private mode allows only the target application. The Brain decision-chain source (prompts, planner and decider loops, session prompts) remains identical to upstream Freefall; the Linux client implements only the `open` command it receives.

## Local speech

```bash
uv pip install --python .venv/bin/python -e '.[dev,voice,local-stt]'
.venv/bin/freefall speech-model install whisper:small
```

The model is validated and stored in `~/.freefall/models`. Dictation and transcription run locally; speech synthesis uses the system's `spd-say`. The GTK frontend does not yet support live two-way voice conversations.

## Verification status

Verified locally: Rust `freefall-client-core` and `freefall-linux` unit tests, Python Orchestra/provider/desktop/prompt tests, `ruff`, `tuxdive --self-test` (an end-to-end offline demo through the bridge and UI), and `freefall.desktop status` against the local gateway model list.

Not yet verified on real hardware: real Orchestra model turns; real Portal sharing, confirmation, and stop flows in the GTK app; real microphone dictation and Whisper output; `spd-say` playback; and the effect of launching `open` on an actual desktop. Still missing compared with the macOS app: live voice conversations, a screen drawing overlay, image clipboard (`copy X Y W H`), updater UI, shortcut recorder, and model/key management UI.
