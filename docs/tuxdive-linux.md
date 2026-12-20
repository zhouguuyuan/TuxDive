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

如果编译 `libspa-sys` 时出现 `ar: ... invalid choice: 'cq'`，用 `type -a ar` 检查是否有同名命令。确认 `/usr/bin/ar --version` 为 GNU Binutils 后可用 `AR=/usr/bin/ar make linux-app`，无需修改系统 PATH。

```bash
.venv/bin/python -I -m freefall.desktop status   # local gateway/speech diagnostics, sends nothing
```

## GTK 任务工作台

![TuxDive 深色工作台：任务输入、运行模式、共享目标与离线示例](assets/tuxdive-workbench.png)

首次使用，点 **填入离线示例**，再点 **开始任务**。离线模式只显示“模拟画面”，不会共享屏幕或调用模型。切回真实模式时会重新显示原先填写的目标，请核对目标和费用提示；点击“新任务”右侧的像素数可调整截图宽度。

在任务框中按 `Enter` 换行，`Tab` 移到下一个控件，`Ctrl+Enter` 开始任务。长行自动折行，任务框随内容增高，到达上限后可在框内上下滚动。提交时去除首尾空白，保留段落之间的空行和缩进。运行期间，按 `Esc` 或点击顶栏出现的 **停止** 取消。窄窗或矮窗中，侧栏会折叠成图标，悬停可查看名称。任务为空或后台操作缺少目标时，焦点移到对应输入框；提示只出现在输入区，不启动会话，也不写入运行记录。

运行记录默认显示回复、服务披露、错误和命令回执汇总。勾选 **技术细节** 可查看会话编号、状态和成功命令的逐条回执；上翻阅读时暂停跟随，滚回底部后恢复。回执只说明命令返回结果，预演成功并不意味着已经对桌面执行了操作。记录超过一屏时，可点击 **最近回复** 或 **最近错误** 跳到对应段落；没有相应事件时不显示按钮。定位范围是上次清空显示以来的记录。使用 GTK 原生 [TextMark](https://docs.gtk.org/gtk4/class.TextMark.html) 标记协议事件的起点，与 [TextTag](https://docs.gtk.org/gtk4/class.TextTag.html) 共用一个文本缓冲区。展开技术细节不改变定位目标，也无需从助手正文中搜索错误关键字。

在图形桌面中运行 `/usr/bin/python3 -I scripts/check-tuxdive-ui.py`，用临时配置检查导航、设置、历史载入、快捷键、日志跟随和授权默认拒绝。用 `.venv/bin/tuxdive --self-test` 检查安装后的离线会话，不写入日常设置或历史。可在命令前加 `GTK_THEME=Adwaita`、`GTK_THEME=Adwaita:dark` 或 `GTK_THEME=HighContrast` 复测主题。

历史页按 `Ctrl+F` 搜索本机任务、应用名或已保存的回复，英文不区分大小写。**仅看失败** 显示会话失败或有失败回执的任务，可与关键词组合。展开可查看本次收到的成功和失败回执数；没有计数的旧记录只根据已保存状态筛选，不推断为零失败。切换筛选保留展开状态，**清空历史** 在搜索或筛选期间不可用。复用 GTK 的 [ListBox 筛选](https://docs.gtk.org/gtk4/method.ListBox.set_filter_func.html)，不复制或重排记录。没有任务运行时，搜索框中的 `Esc` 清除搜索；运行时优先停止任务。

要查看安装版的真实窗口，执行 `/usr/bin/python3 -I scripts/check-tuxdive-ui.py --preview /tmp/tuxdive-preview`，指定一个尚不存在的目录。命令使用临时配置和历史运行一次离线演示，输出 `task.png`、`result.png`、展开回复的 `history.png`，以及 `voice.png`、`settings.png`、`diag.png` 和窄窗 `compact.png`。打开语音和诊断页不会启动录音或诊断。只渲染本次创建的 GTK 窗口，不截取桌面。保持窗口可见；Wayland 可能暂停被遮挡窗口的绘制。脚本根据 [GDK 帧时钟](https://docs.gtk.org/gdk4/signal.FrameClock.after-paint.html) 和控件尺寸判断绘制是否完成，超时会报告阶段和帧号。

`make linux-app` 将样式和图标装入 `.venv/share/tuxdive/`。`make linux-desktop` 在 `${XDG_DATA_HOME:-~/.local/share}` 下安装 `applications/io.github.tuxdive.Desktop.desktop` 和 `icons/hicolor/{scalable,symbolic}/apps/` 中同名的彩色及 `-symbolic` 图标。移除这三个文件即可撤销桌面入口，不影响设置和历史。旧版 `tuxdive.desktop` 不会被自动删除。

布局参考 [GNOME 侧栏指南](https://developer.gnome.org/hig/patterns/nav/sidebars.html)，使用 GTK 4 Stack 和分组按钮，不额外依赖 [libadwaita](https://gnome.pages.gitlab.gnome.org/libadwaita/doc/1-latest/class.NavigationSplitView.html)。任务框复用 GTK 的 [TextView](https://docs.gtk.org/gtk4/class.TextView.html) 和 [ScrolledWindow](https://docs.gtk.org/gtk4/class.ScrolledWindow.html)，取代只能显示一行的 Entry，无需另装编辑器。操作图标按名称引用[系统主题](https://github.com/GNOME/adwaita-icon-theme/)，不打包第三方图标。启动器使用原创的 T、D 组合标志，另绘 16 像素单色版。侧栏使用五枚原创线性图标，由 GTK 按主题和选中状态着色。参照 [GNOME 应用图标规范](https://developer.gnome.org/hig/guidelines/app-icons.html)和[界面图标规范](https://developer.gnome.org/hig/guidelines/ui-icons.html)。

### 侧栏页面

- **Task**: pick dry-run, guide, background or the offline demo; width and optional target app/pid; live log; share and per-action confirmation prompts; stop by button, Esc or the session stop shortcut.
- **历史记录**：最近 100 条任务保存在 `${XDG_DATA_HOME:-~/.local/share}/tuxdive/history.json`。展开一条记录可查看完整任务、目标应用和最近保存的最多 5 条回复或错误，文字可选中复制。查看不会启动任务，**载入** 只回填表单。若会覆盖已编辑但未提交的任务文字，会先询问；替换、删除单条和清空全部均默认取消。删除和清空只在成功写入本机历史后更新列表。若新记录保存失败，会保留在当前窗口并停用刷新；检查磁盘空间与目录权限后，在关闭窗口前点击 **重试保存**。使用 GTK 原生 [Expander](https://docs.gtk.org/gtk4/class.Expander.html)，只在展开时创建结果控件。
- **语音与备注**：将光标放到要补充的位置，或选中要替换的文字，再点麦克风听写 8 秒。识别仅在本机进行，不会自动开始任务。取消、失败或没识别到语音时保留原文。听写后按 `Ctrl+Z` 可撤销这次编辑，使用 GTK [TextBuffer 的用户操作分组](https://docs.gtk.org/gtk4/method.TextBuffer.begin_user_action.html)，不另存草稿副本。此页还可下载或移除本地 Whisper 模型，开启 `spd-say` 回复朗读，或管理应用备注（`freefall notes`）。
- **设置**：查看模型角色、费用与隐私说明、急停及快捷键，或恢复默认设置。配置保存在 `${XDG_CONFIG_HOME:-~/.config}/tuxdive/settings.json`。共享目标在离开输入框时保存，其他选项在修改时保存。设置或历史写入失败时，工作区顶部会显示尚未保存的项目。**重试保存** 只重试失败的项目；仍有内容未保存时，关闭窗口默认取消退出。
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
TUXDIVE_BENCH_SLOW_PEER=1 clients/linux/scripts/bench_atspi.sh 31 13  # 另开一个暂停响应的合成窗口
```

需要 Linux 图形会话、Cargo、`dbus-run-session`、`gdbus`、`at-spi2-core` 和系统 Python 的 GTK 3 绑定（`python3-gi`、`gir1.2-gtk-3.0`）。运行时会在当前显示器短暂显示合成窗口，请勿操作。脚本使用独立会话和无障碍总线，只读合成窗口，不截图、不发输入、不调用模型。

若已知目标进程，在 Private 目标栏填 `pid:N`（N 为实际 PID）。客户端先向 [D-Bus](https://dbus.freedesktop.org/doc/dbus-specification.html) 核实连接归属，再只向目标请求 [AT-SPI 名称](https://gnome.pages.gitlab.gnome.org/at-spi2-core/devel-docs/doc-org.a11y.atspi.Accessible.html)。按名称选择仍会检查所有候选，重名不会抢选。每次读树都重新核对连接 PID 和进程启动时间，不跨帧缓存身份。PID 查询和应用名查询各自最多并发 16 个。

- `pid_lookup`：只统计从注册表查询到按 PID 筛选并取得目标名称，不含启动、进程启动时间核验、Portal 授权和读树。开启 `TUXDIVE_BENCH_SLOW_PEER=1` 时，第二个合成应用暂停响应 5 秒；`all_names_control_ms` 是同一连接上对所有名称查询一次的耗时，不是旧版二进制的计时。脚本要求第二个应用已注册且全名称查询实际发生超时，否则对照失败。
- `full`：release 版 `read_tree`，含进程归属验证、属性、坐标、文本和树构建，不含编译、窗口启动、预热和后续元素表序列化。每轮计时后比对整棵树和对象顺序，空树、缺失测试控件或结果漂移会报错。
- `hits`：`AtspiAx::observe` 真正返回 `None` 的次数和耗时，未命中不计入，零命中显示 `null`。`change_seen_ms` 从通知合成窗口修改按钮到读取新标签，包含窗口轮询、事件递送和重新读取；不是单次 D-Bus 耗时。
- `frame_updates_ms`：首帧后连续触发最多 5 次标签修改，每次等内存接收端解析到对应新标签再触发下一次。计时包括合成窗口轮询、AT-SPI 通知、客户端任务循环、读树、序列化和内存消息传输。使用固定测试 JPEG，不测真实截图、WebSocket、模型或动作耗时。第一项看首次变化，其余项看连续变化下的限频；不是用户指令端到端延迟。
- 保留 [zbus 的同一连接](https://docs.rs/zbus/5.13.2/zbus/blocking/connection/struct.Connection.html#method.inner)，用 [futures-util](https://docs.rs/futures-util/0.3.34/futures_util/future/fn.join_all.html)（MIT 或 Apache-2.0）按序收集每批最多 8 个同级节点。两者已在工作区锁定。先验证归属，再读状态和角色，密码节点不取文本、不下钻。不使用 [Cache.GetItems](https://gnome.pages.gitlab.gnome.org/at-spi2-core/devel-docs/doc-org.a11y.atspi.Cache.html)，因为它会在可见性与密码过滤前返回整棵应用树的名称、描述等属性，且仍缺坐标。

2026-12-18，13 行合成表单，51 个节点、43 个元素，每组 31 次。首次同窗顺序对照（旧版 → 新版）全量读取中位数 128.983 → 12.002 ms，P95 237.737 → 29.575 ms。新版从脚本独立复测为 19.550 / 145.348 ms（中位数 / P95），静态命中 31/31，命中中位数 0.700 ms，按钮更新在 72.666 ms 后可见。反向同窗对照（新版 → 旧版）全量读取中位数 12.202 → 42.486 ms，P95 38.953 → 166.539 ms。随后一次复测未读到合成文本，按失败处理，无有效速度数据。主机负载波动很大，不把单次对照的倍数当成稳定收益。以上不含截图、模型或执行耗时。以上历史数据中 `change_seen_ms` 由基准主动轮询测得，不是到达 Brain 的端到端延迟。

### 私有窗口提前刷新

Linux Private 模式在单个目标应用的 [AT-SPI 事件](https://gnome.pages.gitlab.gnome.org/at-spi2-core/devel-docs/doc-org.a11y.atspi.Event.Object.html) 到来时标记变化。任务运行中，首次变化不受限频延迟，处理消息并检查流式帧是否就绪后，仍走原有 `capture_once` 流程。仅在目标事件订阅有效且不处于限频期时，把空闲消息检查间隔从最多 100 ms 缩短到 25 ms。这增加了本地唤醒次数，不会每次检查都截图或读取总线。有变化待发时，现有 `pump` 最多等到允许刷新的时刻，仍先处理停止消息。空闲后最多可连续快速刷新 3 次，两次之间至少间隔 50 ms（从上次采集完成计）。持续变化每 250 ms 补一个名额，长期平均不超过 4 次/秒，短时流量会增加。限频依据变化的时间，不猜测变化是由用户、动作还是动画引起。采集被拒绝后等一秒再试。复用已有的超时接收接口和基准的 [Rust 内存通道](https://doc.rust-lang.org/std/sync/mpsc/struct.Receiver.html#method.recv_timeout)，无需引入 [winit 事件循环](https://docs.rs/winit/latest/winit/event_loop/enum.ControlFlow.html)。

无变化、全屏、多应用根、无可用事件流或不支持该通知的后端仍保留约一秒刷新。目标查询和动作前复核都实时读取，不消费帧通知。控制模式即使无变化也不复用观察缓存。事件不授权采集或输入，仍需原有共享授权、窗口归属校验和急停检查；不改 Brain、模型调度或协议。

2026-12-19，同机 13 行 GTK 合成表单，`frame_updates_ms` 每组 5 次。中间版本每次先等 250 ms、按 100 ms 轮询，首次 312.4 ms，其余 309.5–314.6 ms。改为首次变化不节流、连续变化按剩余时间等待后，首次 119.0 ms，其余 264.4–272.5 ms。最终把可刷新时的空闲等待缩到 25 ms，首次 **37.7 ms**，其余 261.7–262.8 ms。以上是三次独立运行，不是上游原版与最终版的对照。

同日加上无响应窗口，首次更新 **42.5 ms**，后续 4 次 259.6–263.0 ms。全名称对照一次耗时 1500.5 ms；指定 PID 查询 31 次，中位数 / P95 为 **0.459 / 0.630 ms**。全量读树 31 次为 **11.822 / 16.299 ms**；静态缓存命中 31/31，为 **0.259 / 0.452 ms**。单独测得 `change_seen_ms` 为 35.6 ms。各项分开采样，不能相加推算整条指令的耗时。

同日换成短时连发后，单窗口 5 次分别为 35.6、65.5、66.2、172.9、225.5 ms。双窗口有一次未读到合成文本，保留失败；增加树与表阶段计数后未复现，尚不能确定原因。为避免干扰用户，合成窗口现在向桌面请求不获取焦点。最终双窗口 5 次为 **47.5、82.7、74.2、115.4、242.4 ms**，合计约 562 ms，之前约 1088 ms。样本仅展示短时响应与限频，不代表持续帧率或每次动作的执行时间。

限频参考 [governor 的突发额度](https://docs.rs/governor/latest/governor/struct.Quota.html)（MIT）。客户端只有一个同步采集循环，直接用已有单调时钟计算允许刷新时间，不额外引入调度器或依赖。上游执行后的 `_settle` 仍以动作之后的像素变化为准；更早收到元素表不等同于已经确认动作成功。

### Wayland：结构化事件早于画面

AT-SPI 通知可能比合成器先到。若立即重发旧图，读树又消费了唯一的变化通知，新画面就可能等到下一秒才发出。现在只有 Private 目标有待处理通知、且 PipeWire 仍提供上次采集的同一缓冲帧时，才给合成器最多 32 ms。期间通过 `pump` 每次最多等待 4 ms，停止和任务结束消息优先。若仍未等到，先送出这一帧及对应元素表；接下来 250 ms 内若检测到新帧，可按原限频补发一次，不依赖第二个通知。按需截图不等待。这里的时间限制针对调度等待，不包含读取、编码、传输或系统调度延迟。

复用 Rust 标准库的 [Weak::ptr_eq](https://doc.rust-lang.org/std/sync/struct.Weak.html#method.ptr_eq) 比较两次读取是否来自同一次 `Arc` 发布，不需要保留旧像素或新建线程。即使内容相同，新发布也有新标识；是否真的发生画面变化仍由上游比较 JPEG 决定。

在 `clients/` 运行 `cargo test --locked -j1 -p freefall-client-core --lib runner::tests::stream_frame_follows_an_early_accessibility_event -- --exact`。2026-12-19，虚拟时钟下，唯一一次通知在 0 ms、新缓冲帧在 16 ms 就绪：旧版在 0 ms 采到旧帧，1000 ms 才采到新帧；修复后首次采集为 **16 ms**。若 80 ms 才就绪，则 32 ms 首发、82 ms 补发；若任务在 8 ms 或 16 ms 结束，则不采集。该测试运行真实客户端调度和采集流程，使用模拟后端和传输，不是实际 Wayland 或自然语言任务的端到端测速。

### Wayland 帧内存开销

PipeWire 仍在归还系统缓冲区前取得像素副本。随后发布只读的 [Arc 共享帧](https://doc.rust-lang.org/std/sync/struct.Arc.html)，查询尺寸不再复制像素，整帧不再另分配黑色画布并粘贴。裁剪、越界补黑、Portal 授权和目标检查保留。可在 `clients/` 目录运行：

```bash
cargo test --release --locked -j1 -p freefall-linux --lib portal_dbus::tests::portal_frame_cost -- --ignored --exact --nocapture
```

使用合成 BGRx 帧，对比旧 Private 读取方式（四份像素复制、转 RGB、画布粘贴）和共享帧路径，先比对输出，再交替测各 21 次。不连接真实桌面，不含系统取帧、锁竞争、缩放、JPEG、模型或网络。

2026-12-19，release 合成帧从读取到 RGB 画布的耗时（中位数 / P95）：1280×720 从 6.65 / 8.57 ms 降至 1.67 / 1.96 ms；1920×1080 从 16.95 / 20.11 ms 降至 3.89 / 5.26 ms。以上不能直接从真实桌面抓取耗时中扣除。

### Wayland：从共享帧到 JPEG

桌面前端默认最大宽度为 1280。对紧密排列的整帧 BGRx/RGBx，原尺寸直接交给已锁定的 [jpeg-encoder 0.6.1](https://docs.rs/jpeg-encoder/0.6.1/jpeg_encoder/enum.ColorType.html)（`(MIT OR Apache-2.0) AND IJG`）；需要缩小两倍时，直接从四通道源帧计算 2×2 均值，忽略第四通道，保留原通道顺序、向下取整和奇数边缘舍弃规则。两种情况都省去全尺寸 RGB 临时缓冲区（1080p 为 5.93 MiB），不改变 JPEG 质量。裁剪、补黑、行填充及更大缩放倍数继续使用原画布。窗口流归属检查在编码前完成。

在 `clients/` 运行以下命令。首条检查两种格式、奇数尺寸、错位裁剪、补黑、行填充、短帧和归属；第二条先比对完整 JPEG 字节，再交替测两条路径各 21 次。

```bash
cargo test --release --locked -j1 -p freefall-linux --lib portal_dbus::tests::portal_jpeg_matches_canvas_for_packed_and_fallback_paths -- --exact
cargo test --release --locked -j1 -p freefall-linux --lib portal_dbus::tests::portal_jpeg_cost -- --ignored --exact --nocapture
```

2026-12-19，合成 BGRx，从内存帧到 JPEG 的中位数 / P95（ms），同一二进制中的画布对照与新路径。含缩放和编码，不含真实桌面取帧、网络、模型或执行。

| 输入 → 输出 | 原画布 | 新路径 |
|---|---:|---:|
| 1280×720 → 原尺寸 | 14.00 / 15.81 | 13.89 / 15.09 |
| 1920×1080 → 原尺寸 | 33.28 / 52.86 | 32.78 / 52.94 |
| 1920×1080 → 960×540 | 19.88 / 21.76 | 10.48 / 12.79 |
| 2560×1440 → 1280×720 | 33.66 / 39.54 | 17.79 / 21.02 |

主要收益在两倍缩小。原尺寸主要节省内存，未观察到稳定的尾延迟改善。没有引入 [yuvutils-rs](https://github.com/awxkee/yuvutils-rs)（无需独立 YUV 转换）或 [fast_image_resize](https://github.com/Cykooz/fast_image_resize/)（需要严格复现原整数均值和边缘规则）。也未启用编码器可选的 `simd`：本机 AVX2 与原标量编码跨构建对照，质量 70、69 组尺寸 × 4 种布局，276 项中有 80 项 JPEG 字节不同；同批像素只改布局、保留标量编码时，276 项均与原 RGB 编码逐字节一致。

### Wayland：重复读取同一次发布

同一个不可变的 `PublishedFrame` 通过 [OnceLock](https://doc.rust-lang.org/std/sync/struct.OnceLock.html) 只保存第一份成功编码的 JPEG。再次请求时，像素区域、宽度上限及窗口归属（含进程启动时间）都相同才复制该结果。条件变化则重新编码，不积累多个版本。每次 PipeWire 发布都创建新对象，即使像素完全相同也不复用；流关闭或被替换且最后一个读者退出时，JPEG 和源像素一起释放。旧帧标识仍是 [Weak](https://doc.rust-lang.org/std/sync/struct.Weak.html)，不保活任何画面。每次采集仍需取得有效流、核实窗口归属并通过发送前检查，帧序号、时间戳和元素表仍走原流程。

在 `clients/` 运行 `cargo test --release --locked -j1 -p freefall-linux --lib portal_dbus::tests::portal_repeat_cost -- --ignored --exact --nocapture`。2026-12-19，1920×1080 合成 BGRx，每组先核对字节，再交替各测 21 次。宽度上限 1280 时，重新编码与同一发布重读的中位数 / P95 分别为 **9.486 / 10.002 ms** 和 **0.021 / 0.038 ms**；原尺寸为 **31.286 / 33.471 ms** 和 **0.140 / 0.187 ms**。额外保留的 JPEG 分别为 192690 和 1118271 字节，实际大小取决于内容。

另测每次先释放缓存再首次编码。上限 1280 时，无缓存对照 9.755 / 10.950 ms，首次编码 9.592 / 12.526 ms；原尺寸为 30.214 / 31.100 ms 和 30.415 / 30.914 ms。首次编码没有稳定收益，且需要复制一次 JPEG。只测编码与复制，不代表实际命中率或端到端提速；若合成器持续发布新帧，即便窗口看似静止也不会命中。

### X11 与 Python Wayland 辅助程序：RGB 转换

X11、`freefall-portal` 以及需要画布的 Wayland 路径仍会把 BGRx/RGBx 转成紧密排列的 RGB。在 x86_64 上用 [Rust 标准库运行时检测](https://doc.rust-lang.org/std/macro.is_x86_feature_detected.html) SSSE3。支持时每次从当前行的有效范围内读取 4 个像素，通过 `_mm_shuffle_epi8` 选出 12 个颜色字节，不读取行末填充。剩余 0–3 个像素、其他架构及不支持 SSSE3 的设备仍走标量转换。这里仅重排字节，不启用 JPEG 编码器的 SIMD 算术。没有引入 [rgb](https://github.com/kornelski/rust-rgb)：类型转换本身不能去掉第四通道。其他掩码、字节序及 24 位像素仍使用原转换。辅助程序输出依然是两个大端 32 位尺寸和 RGB 字节。

在 `clients/` 运行 `cargo test --release --locked -j1 -p freefall-linux --lib portal_dbus::tests::packed_rgb_cost -- --ignored --exact --nocapture`。基准先比对完整 RGB，再交替各测 21 次；1919 像素行之间有 4 字节填充，最后一行没有填充。仅测内存转换，不含桌面读取、进程通信、缩放和编码。

2026-12-19，本机 Ryzen 7 7435H，原标量 `extend` → 运行时分派 `rows`，中位数 / P95（ms）：

| 像素格式与尺寸 | 标量 | 新路径 |
|---|---:|---:|
| BGRx 1920×1080 | 1.356 / 1.544 | 1.142 / 1.238 |
| BGRx 1919×1080 | 1.436 / 1.613 | 1.204 / 1.352 |
| RGBx 1920×1080 | 1.327 / 1.558 | 1.177 / 1.478 |
| RGBx 1919×1080 | 1.258 / 1.844 | 1.147 / 1.616 |

另一候选按行预先清零、逐像素写入，在此前的 1080p BGRx 对照中从 1.530 ms 增至 2.218 ms，未采用。改用加速后的画布复测 `portal_jpeg_cost`，上限 1280 时，1080p 画布 → 直接缩放编码的中位数为 16.514 → 8.887 ms，1440p 为 27.923 → 14.720 ms。原尺寸 720p 为 14.876 → 15.433 ms，1080p 为 33.878 → 32.762 ms，原尺寸仍无一致的延迟优势。

可在 `clients/` 用 `cargo test --release --locked -j1 -p freefall-linux --lib portal_dbus::tests -- --ignored --test-threads=1 --nocapture` 串行复测上述四项手工基准。首次编码、重读、RGB 转换是有重叠或互斥的路径，不能累加收益。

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
