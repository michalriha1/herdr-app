#!/bin/sh
# Builds herdr-cef and installs it with the cef-browser mod.
#   extras/herdr-cef/install.sh [--debug]
# HERDR_APP_HOME picks the Herdr home (default ~/.config/herdr-app).
# Needs: Rust, cmake, ninja, and the prebuilt CEF (CEF_PATH, or the cef crate downloads it).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
home_dir=${HERDR_APP_HOME:-$HOME/.config/herdr-app}
dest=$HOME/.local/share/herdr-cef
cd "$here"
# Debug builds are ~50x slower at frames (encoding is CPU work): release by default.
profile=release
if [ "${1:-}" = "--debug" ]; then profile=debug; fi
cargo build --bin herdr-cef-bundle
if [ "$profile" = release ]; then
  cargo build --release --bin herdr-cef --bin herdr-cef-helper
fi
cargo run -q --bin herdr-cef-bundle -- target/bundle
mkdir -p "$dest"
rm -rf "$dest/herdr-cef.app"
cp -R target/bundle/herdr-cef.app "$dest/"
if [ "$profile" = release ]; then
  cp target/release/herdr-cef "$dest/herdr-cef.app/Contents/MacOS/herdr-cef"
  for h in "$dest"/herdr-cef.app/Contents/Frameworks/herdr-cef\ Helper*.app; do
    name=$(basename "$h" .app)
    cp target/release/herdr-cef-helper "$h/Contents/MacOS/$name"
  done
fi
mkdir -p "$home_dir/mods/cef-browser"
cp mod/mod.json mod/main.js mod/host.js "$home_dir/mods/cef-browser/"
echo "installed: $dest/herdr-cef.app and $home_dir/mods/cef-browser"
