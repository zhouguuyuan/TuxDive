# 维护 TuxDive 项目网站

[线上站点](https://zhouguuyuan.github.io/TuxDive/) · [项目首页](../README.md) · [Linux 指南](tuxdive-linux.md)

源码在 `linux-python-adaptation` 的 `docs/site/`。Pages 只发布 `gh-pages` 根目录，不要把存有上游安装器和旧版发布说明的整个 `docs/` 设为发布源。网页无需构建工具或第三方脚本。

## 本地预览

在仓库根目录运行 `python3 -m http.server 8000 --bind 127.0.0.1 --directory docs/site`，打开 <http://127.0.0.1:8000/>。窄屏和桌面都应能切换三张截图、打开原图、跳转安装步骤、复制完整命令和展开共享说明。用 Tab 聚焦截图选择器，方向键切换。用 Ctrl+C 停止本地服务器。

更新截图时，先按 [Linux 指南](tuxdive-linux.md#gtk-任务工作台)安装工作台，再用临时配置导出离线演示。以下命令只生成预览，不替换线上资源：

```bash
preview=$(mktemp -d)
GTK_THEME=Adwaita:dark /usr/bin/python3 -I scripts/check-tuxdive-ui.py --preview "$preview/gtk"
```

确认导出的 `task.png`、`result.png`、`history.png` 仅含演示内容，再将这三张图复制到 `docs/site/`。README 和网页共用原图。图标来源是 [GTK 启动器 SVG](../clients/linux/packaging/tuxdive/tuxdive.svg)。性能文案应链接到可复测的条件，不把单项基准写成整机或跨平台结论。

## 发布与回退

确认 `origin` 是自己的 TuxDive 仓库。将已验证的源码提交并推送到 `linux-python-adaptation` 后，在该分支的仓库根目录执行：

```bash
git subtree split --prefix=docs/site -b site-preview
git ls-tree -r --name-only site-preview
```

确认列表只含 `.nojekyll`、HTML、CSS、图标和公开截图。用 `git push origin site-preview:gh-pages` 发布，检查 GitHub Pages 构建和线上链接。之后本地的 `site-preview` 可保留供下次增量发布；若推送被拒绝，先检查远端差异，不要强推。回退时从上一版恢复受影响的站点文件，提交后按相同步骤重新发布。

## 参考

[Rnote](https://github.com/flxzt/rnote)（GPL-3.0）用真实窗口说明操作，适合桌面应用；这里只参考组织方式，未复制代码或素材。沿用原生 HTML 和 CSS，不引入 [GitHub Pages 的 Jekyll 工具链](https://github.com/github/pages-gem)（MIT）：当前只有一个页面，无需模板生成或 Ruby 依赖。
