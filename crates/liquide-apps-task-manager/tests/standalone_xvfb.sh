#!/usr/bin/env bash
# Run with xvfb-run after the normal Task Manager binary has been built.
set -euo pipefail

temp=$(mktemp -d)
app=
cleanup() {
  if [[ -n "$app" ]]; then kill "$app" 2>/dev/null || true; wait "$app" 2>/dev/null || true; fi
  rm -rf "$temp"
}
trap cleanup EXIT
trap 'cat "$temp/app.log" 2>/dev/null | tail -70' ERR

for mode in window widget; do
  args=()
  title="Task Manager"
  width=1240
  height=820
  if [[ "$mode" == widget ]]; then
    args+=(--widget)
    title+=" Widget"
    width=420
    height=260
  fi
  env -u WAYLAND_DISPLAY ./target/debug/liquid-taskmanager "${args[@]}" >"$temp/app.log" 2>&1 &
  app=$!
  /usr/bin/python3 - "$title" "$width" "$height" <<'PY'
import re
import subprocess
import sys
import time
from PIL import ImageGrab

title, width, height = sys.argv[1:]
width, height = int(width), int(height)
end = time.monotonic() + 10
while time.monotonic() < end:
    info = subprocess.run(["xwininfo", "-name", title], capture_output=True, text=True)
    if info.returncode == 0:
        data = info.stdout
        def number(label):
            return int(re.search(rf"{label}:\s*(-?\d+)", data).group(1))
        assert (number("Width"), number("Height")) == (width, height)
        x, y = number("Absolute upper-left X"), number("Absolute upper-left Y")
        shot = ImageGrab.grab().crop((x, y, x + width, y + height)).convert("RGB")
        rows = shot.crop((7, 45, 205, 120))
        # Under the actual header and status line, require several glyph
        # clusters in the table region. A border or blank framebuffer fails.
        glyphs = sum(min(rgb) > 165 for rgb in rows.getdata())
        active_bands = sum(
            sum(min(rgb) > 165 for rgb in rows.crop((0, offset, rows.width, offset + 10)).getdata()) > 10
            for offset in range(0, 70, 10)
        )
        if glyphs > 100 and active_bands >= 3:
            print(f"{title}: native screenshot shows {glyphs} bright row pixels across {active_bands} bands")
            break
    time.sleep(0.08)
else:
    raise SystemExit(f"{title}: no visible native process rows")
PY
  kill "$app"
  wait "$app" || [[ $? == 143 ]]
  app=
done
