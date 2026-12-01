# herdr-cef: Chromium in a Herdr tab

Two ways:

- **In Herdr (recommended):** build Herdr with `--features cef` and open
  "New Chromium Tab" (the `browser` mod with `engine: "chromium"`). CEF runs in
  Herdr's process; frames stay on the GPU (IOSurface → GPUI surface), so it is
  as smooth as Chrome and menus draw over it. It uses the framework and helper
  apps from the `herdr-cef.app` that `install.sh` puts in
  `~/.local/share/herdr-cef/` (or `$HERDR_CEF_APP`). Code:
  `src/webview/chromium/`.

  ```sh
  CEF_PATH=$HOME/.local/share/cef cargo build --release --features cef
  ```

- **As a mod only** (no Herdr changes, slower: every frame is an image file),
  described below.

The mod-only version has two parts:

- `herdr-cef` (this crate): a small host around the prebuilt CEF (Chromium
  Embedded Framework). Pages render off-screen; each repaint is written as a
  QOI image to the mod's `.frames` folder, which is a symlink to a RAM disk the
  host mounts (frames never touch the SSD). It listens on 127.0.0.1 with a
  token, takes input as JSON lines, and quits after two idle minutes.
- `mod/` (the `cef-browser` mod): draws the newest frame with `image()`, sends
  mouse, wheel and keys back, and has an address bar. Herdr draws everything
  else above it, so menus, the palette and toasts are never hidden.

## Install

Needs Rust, `cmake`, `ninja` (`brew install ninja`) and the prebuilt CEF:

```sh
# CEF 158.0.6 for macOS arm64, laid out as the cef crate expects
export CEF_PATH=$HOME/.local/share/cef
extras/herdr-cef/install.sh          # release build (use this)
extras/herdr-cef/install.sh --debug  # ~50x slower frames, for debugging the host
```

`install.sh` puts `herdr-cef.app` in `~/.local/share/herdr-cef/` and the mod in
`$HERDR_APP_HOME/mods/cef-browser` (default `~/.config/herdr-app`). Open a tab
with "New Chromium Tab" in the palette, or
`herdr-app do tab.new '{"mod":"cef-browser","props":{"url":"https://example.com"}}'`.

If the cef crate's own download fails (TLS errors on some networks), fetch
`cef_binary_<version>_macosarm64_minimal.tar.bz2` from
https://cef-builds.spotifycdn.com, move `Release/*` plus `include`,
`libcef_dll`, `cmake`, `CMakeLists.txt` and `CREDITS.html` into `$CEF_PATH`, and
write `archive.json` (`{"type":"minimal","name":"cef_binary_…","sha1":"…"}`).

## Keys and links

- Cmd+C/X/V/A/Z, Shift+Cmd+Z: edit in the page. Cmd+[ / Cmd+]: back / forward.
  Cmd+R: reload. Cmd+L: address bar. Other Cmd shortcuts stay Herdr's.
- Links that open a new window, and Cmd-clicked ones, open as new tabs.
- Drag a link and let go over the sidebar (left of the page): new tab.
- Profile and cookies: `~/.local/share/herdr-cef/state-*/profile`.

## Limits

- Up to 60 frames a second, each a full image; a large window on a busy page
  costs CPU. Static pages cost nothing.
- No native context menu, file pickers, or IME composition yet.
- No proprietary codecs or DRM (prebuilt CEF).
