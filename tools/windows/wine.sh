#!/usr/bin/env bash
# Run the unpacked distro Wine ($SZ_WIN/root, default ~/opt/win) without installing it, isolated from the user's
# home: Wine has /usr/share/wine compiled in and links Pictures, Downloads… to the real home
# folders, so a private mount namespace provides the first and hides the home (only $SZ_WIN,
# the cargo registry and ~/sz are visible).
SZ_WIN="${SZ_WIN:-$HOME/opt/win}"
R="$SZ_WIN/root"
export WINEPREFIX="${WINEPREFIX:-$HOME/sz/wineprefix}" WINEDEBUG="${WINEDEBUG:--all}" WINEDLLOVERRIDES="${WINEDLLOVERRIDES:-mscoree,mshtml=;winemenubuilder.exe=d}"
# A plain MinGW DLL that Wine's user32 needs; distro packages put it there themselves.
for z in x86_64:system32 i686:syswow64; do
  d="$WINEPREFIX/drive_c/windows/${z#*:}"
  [[ -e $d/zlib1.dll ]] || { mkdir -p "$HOME/sz" "$d"; cp "$R/usr/${z%:*}-w64-mingw32/lib/zlib1.dll" "$d/"; }
done
a=(--dev-bind / / --tmpfs /usr/share --die-with-parent)
for d in /usr/share/*; do [[ -e $d ]] && a+=(--ro-bind "$d" "$d"); done
a+=(--ro-bind "$R/usr/share/wine" /usr/share/wine
    --tmpfs "$HOME" --ro-bind "$SZ_WIN" "$SZ_WIN" --ro-bind-try "$HOME/.cargo/registry" "$HOME/.cargo/registry"
    --bind "$HOME/sz" "$HOME/sz" --ro-bind-try "${XAUTHORITY:-/nonexistent}" "${XAUTHORITY:-/nonexistent}")
exec bwrap "${a[@]}" "$R/usr/lib/x86_64-linux-gnu/wine/wine" "$@"
