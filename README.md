# <img src="docs/site/tuxdive.png" width="42" alt=""> TuxDive

**专为 Linux 优化的桌面任务助手。** 在 GTK 4 工作台写下任务，选择共享窗口，先预演操作。TuxDive 的目标是让 Linux 版比其他平台版本响应更快，尤其是从窗口发生变化到助手看到新画面的这段时间。

[浏览真实界面](https://zhouguuyuan.github.io/TuxDive/) · [从源码启动](#从源码启动) · [Linux 使用指南](docs/tuxdive-linux.md) · [English](#english)

[![TuxDive 的工作台：多行任务框、仅预演模式、应用目标和离线示例](docs/site/task.png)](https://zhouguuyuan.github.io/TuxDive/)

TuxDive 是 [Freefall](https://github.com/walidboulanouar/freefall) 的 Linux 移植，沿用上游的规划、决策、调度和安全检查。这个仓库的默认分支是 **Linux 开发预览**，提供源码构建；上游的 macOS 安装包和 Linux AppImage 不包含这里的 TuxDive 工作台。

## Linux 版快在哪里？

- **更早发现窗口变化。** 指定应用后，客户端监听 AT-SPI 事件。遇到通知先于画面到达的情况，会检查 PipeWire 是否已送来新帧，避免一直等到下一轮定时采集。[事件与画面同步](docs/tuxdive-linux.md#wayland结构化事件早于画面)
- **少做一次整帧转换。** Wayland 共享画面可以直接缩放并编码。2026-12-19 的同一程序对照中，1920×1080 合成帧缩到 960×540 并编码为 JPEG，中位耗时从 **19.88 ms 降至 10.48 ms**。原尺寸没有稳定的尾延迟改善。[复测命令和 P95](docs/tuxdive-linux.md#wayland从共享帧到-jpeg)
- **同一帧不重复编码。** 只有同一次 PipeWire 发布、相同窗口归属、裁剪范围和宽度上限才能复用 JPEG。新帧到来就重新编码。[复用条件和成本](docs/tuxdive-linux.md#wayland重复读取同一次发布)

这些是 Linux 端的局部优化，不是跨平台比赛结果。要判断哪个版本更快，需要在相同任务、模型、画面规格和安全条件下，比较从提交到首个有效动作、再到任务完成的耗时，同时报告成功率。

## 从源码启动

在 **Linux x86_64 图形桌面**上运行，已在 Ubuntu / GNOME 下测试。需要 Git、Python 3.11+、较新的稳定版 [Rust 与 Cargo](https://rustup.rs/)（支持 Rust 2024）以及系统 Python 的 GTK 4 绑定。首次构建需联网下载依赖。

Ubuntu 24.04 的系统依赖（Rust 另装）：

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

`make linux-app` 会创建项目虚拟环境，编译并安装会话桥和屏幕共享助手。想从应用菜单打开，再运行 `make linux-desktop`，保留仓库目录。[构建排错、移除桌面入口](docs/tuxdive-linux.md#构建与启动)

## 第一次运行：试试离线演示

1. 在空白工作台点击 **填入离线示例**。确认模式变为「离线演示」，共享目标显示「模拟画面」。
2. 点 **开始任务** 或按 <kbd>Ctrl</kbd> + <kbd>Enter</kbd>。查看助手回复和命令回执。演示使用内置脚本，不需要网关、API 密钥或屏幕授权。
3. 打开 **历史记录**，展开刚才的任务。点 **载入** 只回填文字和选项，不会重新运行。

| 离线演示的回复与命令回执 | 展开本机历史，查看原任务 |
| --- | --- |
| [![离线演示结束，显示模拟命令回执](docs/site/result.png)](docs/site/result.png) | [![展开历史记录，查看原文、回复与回执](docs/site/history.png)](docs/site/history.png) |

任务框内按 <kbd>Enter</kbd> 换行。装好[本地语音模型](docs/tuxdive-linux.md#本地语音)后，可在光标处听写或替换选中文字，按 <kbd>Ctrl</kbd> + <kbd>Z</kbd> 撤销。历史页按 <kbd>Ctrl</kbd> + <kbd>F</kbd> 搜索任务、应用或回复，可同时筛选「仅看失败」。最近 100 条记录保存在本机。

## 什么时候会共享屏幕？

**仅预演不等于离线。** 除离线演示外，GTK 工作台需要可用的本机 Orchestra 网关（`orchestra url` 或 `TUXDIVE_ORCHESTRA_URL=http://127.0.0.1:端口`）。网关可能把任务和共享画面发给远程模型并产生费用。请先核对接收服务、窗口和费用提示。

| 模式 | 使用的画面 | 会操作桌面吗？ |
| --- | --- | --- |
| 离线演示 | 模拟画面 | 不会，不调用模型 |
| 仅预演（默认） | 授权共享的画面 | 不会，成功回执也不表示已经执行 |
| 操作指导 | 授权共享的画面 | 不会，只解释步骤 |
| 后台操作 | 指定应用名或 `pid:N` | 可以，仅限目标应用，要求系统急停可用并通过安全检查 |

运行中在工作台按 <kbd>Esc</kbd> 或点击 **停止**。Wayland 通过系统 Portal 选择共享源，请核对所选窗口。全桌面接管（Drive）未开放。真实模型、授权及急停链路仍需实机验收，详见[已验证与尚未验证](docs/tuxdive-linux.md#已验证与尚未验证)。

## 开发与验证

```bash
.venv/bin/tuxdive --self-test                 # 离线运行 GTK、会话桥和 Brain
/usr/bin/python3 -I scripts/check-tuxdive-ui.py  # 用临时配置检查界面交互
```

- [Linux 指南](docs/tuxdive-linux.md)：网关诊断、语音、桌面集成与观测实验。
- [Rust 客户端](clients/README.md#linux-client) · [通信协议](protocol/README.md) · [贡献要求](CONTRIBUTING.md) · [安全说明](SECURITY.md)
- [项目网站源码及发布流程](docs/website.md) · [Freefall 上游文档](https://github.com/walidboulanouar/freefall#readme) · [MIT 许可证](LICENSE)

<details>
<summary>Python CLI：单独检查 Wayland 屏幕采集</summary>

Linux Python CLI 只支持预演。X11 使用 `mss`；Wayland 上的 `run`、`bench capture` 和本机 MCP 通过 ScreenCast Portal 与 PipeWire 采集。只需要采集助手时可单独运行 `make linux-portal`。

```bash
.venv/bin/freefall doctor
.venv/bin/freefall bench capture -n 10
.venv/bin/freefall run --provider fake:demo --decider local --text hi
```

`doctor` 不打开选择器。后两条命令可能请求真实屏幕，使用默认的 `--capture-backend auto --display 0`，每次在系统对话框中选择一个显示器。上述本机检查不上传画面。撤销共享或更改分辨率后需重新启动会话；不会回退到 XWayland。Linux 不支持 `--exclude-app`，单窗口共享请使用 Rust 客户端。

交互检查：`FREEFALL_TEST_WAYLAND=1 .venv/bin/python -m pytest -s tests/test_portal_capture.py::test_real_wayland`。选择显示器并移动窗口五秒，测试检查非黑画面和变化，不保存或上传帧。

</details>

## English

TuxDive specializes [Freefall](https://github.com/walidboulanouar/freefall) for Linux. It uses AT-SPI events and a PipeWire capture path to reduce observation latency while retaining upstream planning and safety checks. Faster end-to-end performance than other platforms is a goal, not yet a measured result. This is a **source preview** for Linux x86_64. [Build it](#从源码启动) on a graphical desktop, then run `.venv/bin/tuxdive --self-test` for a simulated session without a model or screen capture.

The default dry run does not inject input, but it can send shared frames and tasks through a local Orchestra gateway to a paid remote model. Only the offline demo uses a simulated screen. Background actions require a named target and a working stop shortcut. Full desktop control is disabled.
