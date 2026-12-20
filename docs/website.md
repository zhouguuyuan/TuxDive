# Maintaining the TuxDive website

[Browser demo](https://zhouguuyuan.github.io/TuxDive/#demo) · [Project README](../README.md) · [Linux guide](tuxdive-linux.md)

GitHub Pages serves `docs/site/` from `linux-python-adaptation` through the root of `gh-pages`. Never publish the entire `docs/` tree: it also contains upstream installers, articles and release notes. There is no build step, third-party script or remote font.

## What the demo does

The three examples follow the five actions of the [offline provider](../src/freefall/providers/fake.py): explain, move, click, type and finish. The browser renders a simulated window, not a live GTK session. Text changes the note, filters four sample files or adds a to-do. It never becomes an instruction for a model. Keep user text in text nodes and form values, out of HTML, URLs and network requests. Drafts and up to 20 recent runs live only in page memory. Reload to reset everything.

## Preview and test

From the repository root, run `python3 -m http.server 8000 --bind 127.0.0.1 --directory docs/site` and open <http://127.0.0.1:8000/#demo>. Press Ctrl+C to stop the server.

1. At phone and desktop widths, enter a note containing `<b>hello</b>`. Press Ctrl+Enter. Check that the note shows the literal tags, the action log has five entries and no new network requests appear.
2. Choose **Find a file**, run `release` and select **Skip to end**. Expect two matches. Run `zzz` and expect none.
3. Choose **Add a to-do**, edit the draft, start it and press Esc. Verify that the log stops. Search **History** for `Stopped`, expand the entry and select **Load**. The draft should return without running. Run it to completion and check the new item.
4. Clear history, then reload. Confirm the sample text is back. With JavaScript disabled, check that the install instructions are still available. With it enabled, copy the commands and compare them with the README.

The [GTK guide](tuxdive-linux.md#gtk-workbench) explains how to export isolated application windows. The [task](assets/tuxdive-task.png), [result](assets/tuxdive-result.png) and [history](assets/tuxdive-history.png) captures are native UI references, not website assets. The site icon comes from the [GTK launcher SVG](../clients/linux/packaging/tuxdive/tuxdive.svg).

## Publish or roll back

Check the `origin` URL and commit the tested changes on the Linux development line. From the release commit, run:

```bash
git subtree split --prefix=docs/site -b site-preview
git ls-tree -r --name-only site-preview
```

Expect only `.nojekyll`, `index.html`, `site.css`, `demo.js` and `tuxdive.png`. Publish both branches together with `git push --atomic origin HEAD:linux-python-adaptation site-preview:gh-pages`. If rejected, inspect the remote changes instead of force-pushing. Check that Pages built the `site-preview` commit, fetch the live page and its assets over HTTPS and try the demo. To roll back, restore the affected files from the previous release, commit and publish again.

## Design references

[StepShots](https://github.com/hauju/stepshots) and [OpenShowcase](https://github.com/rustrak/openshowcase) are MIT-licensed demo projects. A recorded tour would not let visitors change the search results. [Driver.js](https://github.com/nilbuild/driver.js) (MIT) can highlight existing controls, but it does not supply the simulated applications. Native form controls and a small script let the visitor change the outcome without a tour dependency.
