#!/usr/bin/env bash
# Cross-build the ShareZone desktop app for Windows (x86_64) on Linux, and its installer
# (DESIGN.md §12.6): dist/windows/sharezone.exe and dist/windows/ShareZone-Setup-<version>.exe.
#
# Needs, without root (SZ_WIN, default ~/opt/win):
#   root/   the distro packages gcc-mingw-w64-x86-64-win32, its -runtime, gcc-mingw-w64-base,
#           g++-mingw-w64-x86-64-win32, binutils-mingw-w64-x86-64, mingw-w64-x86-64-dev,
#           mingw-w64-common, libz-mingw-w64, nsis, nsis-common, wine, wine64, wine-common, libwine
#           (apt-get download … && dpkg-deb -x … root), with x86_64-w64-mingw32-gcc etc. linked to
#           their -win32 variants
#   fxc/d3dcompiler_47.dll   Microsoft's shader compiler (signed; Mozilla keeps a copy for cross
#           builds in github.com/mozilla/fxc2). Wine's own can't compile GPUI's shaders. Only used
#           here, never shipped: the shaders end up in the program.
#   rustup target add x86_64-pc-windows-gnu
# With those packages installed for real (the release pipeline does that), set SZ_WINE=wine and
# NSISDIR=/usr/share/nsis; then only fxc/ is needed below SZ_WIN.
# Usage: tools/build-windows.sh [--debug]   (--debug: no installer, opens a console)
set -euo pipefail
[[ -f "$HOME/.sharezone-env" ]] && source "$HOME/.sharezone-env"
REPO="$(cd "$(dirname "$0")/.." && pwd)"
SZ_WIN="${SZ_WIN:-$HOME/opt/win}"
T=x86_64-pc-windows-gnu
PROFILE=release
case "${1:-}" in
  "") ;;
  --debug) PROFILE=debug ;;
  *) echo "unknown option $1" >&2; exit 2 ;;
esac
# The Linux desktop build's link workarounds don't belong here.
unset LIBRARY_PATH RUST_FONTCONFIG_DLOPEN
export PATH="$SZ_WIN/root/usr/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/sz/target-windows}"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
export SZ_WIN WINEPREFIX="${WINEPREFIX:-$HOME/sz/wineprefix}"
WINE="${SZ_WINE:-$REPO/tools/windows/wine.sh}"
cd "$REPO"

# GPUI's shaders, compiled once per GPUI version.
HLSL="$(cargo metadata --format-version 1 --locked --filter-platform $T | python3 -I -c '
import json, os, sys
p = [p for p in json.load(sys.stdin)["packages"] if p["name"] == "gpui_renderer_d3d11"]
print(os.path.join(os.path.dirname(p[0]["manifest_path"]), "src/shaders.hlsl"))')"
export GPUI_SHADERS_DIR="$CARGO_TARGET_DIR/shaders-$(sha256sum "$HLSL" | cut -c1-16)"
if [[ ! -f "$GPUI_SHADERS_DIR/done" ]]; then
  B="$CARGO_TARGET_DIR/shaderc"
  mkdir -p "$GPUI_SHADERS_DIR" "$B"
  cp "$SZ_WIN/fxc/d3dcompiler_47.dll" "$HLSL" "$B/"
  x86_64-w64-mingw32-gcc -municode -O2 tools/windows/shaderc.c -o "$B/shaderc.exe" -ld3dcompiler_47
  for m in quad opaque_quad shadow path_tile underline monochrome_sprite subpixel_sprite polychrome_sprite; do
    for s in vertex:vs fragment:ps; do
      o="${m}_${s#*:}.cso"
      (cd "$B" && WINEDLLOVERRIDES="d3dcompiler_47=n;mscoree,mshtml=" "$WINE" shaderc.exe shaders.hlsl "${m}_${s%:*}" "${s#*:}_4_1" "$o")
      mv "$B/$o" "$GPUI_SHADERS_DIR/"
    done
  done
  touch "$GPUI_SHADERS_DIR/done"
fi

if [[ $PROFILE == debug ]]; then
  cargo build --locked --target $T -p sharezone-desktop --bin sharezone
  ls -la "$CARGO_TARGET_DIR/$T/debug/sharezone.exe"
  exit 0
fi
cargo build --locked --target $T -p sharezone-desktop --bin sharezone --release
VERSION="$(cargo metadata --format-version 1 --no-deps --locked | python3 -I -c '
import json, sys
print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "sharezone-desktop"))')"
mkdir -p dist/windows
cp "$CARGO_TARGET_DIR/$T/release/sharezone.exe" dist/windows/
# The newest one: cargo keeps the output folders of older builds.
ICO="$(find "$CARGO_TARGET_DIR/$T/release/build" -name sharezone.ico -printf '%T@ %p\n' | sort -rn | head -n1 | cut -d' ' -f2-)"
NSISDIR="${NSISDIR:-$SZ_WIN/root/usr/share/nsis}" makensis -V2 -DVERSION="$VERSION" -DEXE="$REPO/dist/windows/sharezone.exe" -DICON="$ICO" \
  -DOUT="$REPO/dist/windows/ShareZone-Setup-$VERSION.exe" tools/windows/installer.nsi
ls -la dist/windows
