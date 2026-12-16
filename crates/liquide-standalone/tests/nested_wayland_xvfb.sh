#!/usr/bin/env bash
# Run with xvfb-run on Linux, after building the normal standalone binary.
set -euo pipefail

temp=$(mktemp -d)
host=
guest=
cleanup() {
  if [[ -n "$guest" ]]; then kill "$guest" 2>/dev/null || true; fi
  if [[ -n "$host" ]]; then kill "$host" 2>/dev/null || true; fi
  if [[ -n "$guest" ]]; then wait "$guest" 2>/dev/null || true; fi
  if [[ -n "$host" ]]; then wait "$host" 2>/dev/null || true; fi
  rm -rf "$temp"
}
trap cleanup EXIT
trap 'cat "$temp/host.log" "$temp/guest.log" 2>/dev/null | tail -100' ERR

xdg="$(pkg-config --variable=pkgdatadir wayland-protocols)/stable/xdg-shell/xdg-shell.xml"
wayland-scanner client-header "$xdg" "$temp/xdg-shell-client.h"
wayland-scanner private-code "$xdg" "$temp/xdg-shell-client.c"
cc -O2 -Wall -Wextra -Werror -I"$temp" crates/liquide-standalone/tests/nested_wayland_guest.c \
  "$temp/xdg-shell-client.c" $(pkg-config --cflags --libs wayland-client) -o "$temp/guest"

./target/debug/liquid-standalone --dev-mode --width 800 --height 620 \
  --dev-wayland-socket "$temp/liquide" >"$temp/host.log" 2>&1 &
host=$!
for _ in $(seq 1 200); do
  [[ -S "$temp/liquide" ]] && break
  kill -0 "$host"
  sleep 0.05
done
[[ -S "$temp/liquide" ]]
WAYLAND_DISPLAY="$temp/liquide" timeout 30s "$temp/guest" "$temp/unmap" >"$temp/guest.log" 2>&1 &
guest=$!

/usr/bin/python3 - "$temp" <<'PY2'
import collections
import pathlib
import sys
import time
from PIL import ImageGrab

root = pathlib.Path(sys.argv[1])
colors = [(19, 231, 123), (241, 35, 157)]
for seeing in (True, False):
    deadline = time.monotonic() + 10
    while True:
        counts = collections.Counter(ImageGrab.grab().convert("RGB").getdata())
        hits = [counts[color] for color in colors]
        ready = "guest frame presented" in (root / "guest.log").read_text()
        if ready and (all(n >= 4096 for n in hits) if seeing else not any(hits)):
            break
        if time.monotonic() > deadline:
            raise SystemExit(f"expected guest pixels present={seeing}, got {hits}; callback={ready}")
        time.sleep(0.06)
    print(f"X11 host guest pixels present={seeing}: {hits}")
    if seeing:
        (root / "unmap").touch()
PY2
wait "$guest"
guest=
