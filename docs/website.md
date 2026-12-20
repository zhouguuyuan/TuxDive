# Maintaining the TuxDive website

[Live site](https://zhouguuyuan.github.io/TuxDive/) · [Project README](../README.md) · [Linux guide](tuxdive-linux.md)

The source lives in `docs/site/` on `linux-python-adaptation`. GitHub Pages publishes only the root of `gh-pages`. Never publish the entire `docs/` tree: it also contains upstream installers, articles and release notes. The site has no build step, third-party scripts or remote fonts.

## Preview and test

From the repository root, run `python3 -m http.server 8000 --bind 127.0.0.1 --directory docs/site` and open <http://127.0.0.1:8000/>. Press Ctrl+C to stop the server.

- Check at phone and desktop widths. No text or controls should run off the page.
- Tab to the screenshot selector and use the arrow keys to switch between Workbench, Run log and History. Open an image, then press Escape to close it. With JavaScript disabled, the link should open the original PNG.
- Follow **Build from source**, copy the commands, compare them with the README and expand the sharing and stop instructions.

## Refresh the screenshots

[Install the workbench](tuxdive-linux.md#build-and-run) first. This runs an isolated offline demo and exports only the application window, not the desktop:

```bash
preview=$(mktemp -d)
GTK_IM_MODULE=gtk-im-context-simple GTK_THEME=Adwaita:dark \
  /usr/bin/python3 -I scripts/check-tuxdive-ui.py --preview "$preview/gtk"
```

Inspect `task.png`, `result.png` and `history.png` for clipping and private content before copying just those files to `docs/site/`. The README and website share the images. The icon comes from the [GTK launcher SVG](../clients/linux/packaging/tuxdive/tuxdive.svg). Link performance claims to their test conditions and distinguish component measurements from end-to-end results.

## Publish or roll back

Check that `origin` points to your TuxDive repository. Commit and push the tested changes to `linux-python-adaptation`, then from that branch run:

```bash
git subtree split --prefix=docs/site -b site-preview
git ls-tree -r --name-only site-preview
```

The tree should contain only `.nojekyll`, HTML, CSS, the icon and public screenshots. Publish with `git push origin site-preview:gh-pages`. Check the Pages build and fetch the live site and its assets over HTTPS. Keep `site-preview` for subsequent updates. If a push is rejected, inspect the remote changes instead of force-pushing. To roll back, restore the affected files from the previous release, commit and publish again.

## Design references

[Rnote](https://github.com/flxzt/rnote) (GPL-3.0) illustrates how to document a desktop application using real windows. No code or assets were copied. The gallery uses native radio buttons and a dialog rather than [PhotoSwipe](https://github.com/dimsemenov/PhotoSwipe) (MIT): three screenshots need no gallery dependency. System fonts keep the page usable offline without distributing an extra font such as [Mona Sans](https://github.com/github/mona-sans) (OFL-1.1). Plain HTML also avoids a [Jekyll toolchain](https://github.com/github/pages-gem) (MIT) for a single page.
