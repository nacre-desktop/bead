#!/bin/bash
# SPDX-License-Identifier: MIT
# Capture the README tour. Each examples/tour-* app runs in its own private headless sway session at output
# scale 2 (2560x1440) over its wallpaper; the hero runs five of them at once, re-themed by one palette.
# Writes OUT_DIR/<name>.png (full frames) and OUT_DIR/<name>.webp (the pictures in docs/images/tour).
#
#   tools/tour/capture.sh OUT_DIR WALLPAPER_DIR
#
# WALLPAPER_DIR holds the wallpapers named below. They belong to their artists and are not in this repository:
# tools/tour/README.md says where each one comes from. ONLY="dock lock" retakes just those pictures.
#
# Run it in a throwaway container or VM, never from a desktop session: it starts its own sway. It needs sway,
# swaybg, grim, dbus-run-session, curl, python3 with Pillow and fontTools, and release builds of the
# CLI and the private pointer (SWAY names another sway binary, e.g. a copy without file capabilities):
#   cargo build --release --locked -p bead-cli
#   cargo build --release --locked -p bead-wayland --example private-pointer
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OUT=$(realpath -m "${1:?usage: tools/tour/capture.sh OUT_DIR WALLPAPER_DIR}")
WALLS=$(realpath "${2:?usage: tools/tour/capture.sh OUT_DIR WALLPAPER_DIR}")
BIN=${CARGO_TARGET_DIR:-$ROOT/target}/release
WORK=$OUT/work
TOUR=$ROOT/tools/tour
mkdir -p "$WORK/art" || exit 2
cd "$ROOT" || exit 2

# Fonts: the faces the examples name, from google/fonts at a fixed revision and checked against fonts.txt,
# plus the Material Symbols subset in crates/bead-test/fonts renamed to `icons`, the kit's icon family.
fonts() {
	local dir=${XDG_DATA_HOME:-$HOME/.local/share}/fonts/bead-tour sum name url
	mkdir -p "$dir" || return 1
	while read -r sum name url; do
		[ -f "$dir/$name" ] || curl -fsSL --retry 3 -o "$dir/$name" "$url" || return 1
		echo "$sum  $dir/$name" | sha256sum -c --quiet - || return 1
	done < <(grep -v '^#' "$TOUR/fonts.txt")
	python3 - crates/bead-test/fonts/FixtureSymbols.ttf "$dir/icons.ttf" <<'PY'
import sys
from fontTools.ttLib import TTFont
font = TTFont(sys.argv[1])
for record in font["name"].names:
    if record.nameID in (1, 4, 6, 16):
        record.string = "icons"
font.save(sys.argv[2])
PY
}

# shot NAME WALLPAPER STEPS APP...: start sway, run each app (2 s apart, so later ones stack on top), run
# STEPS in the driver (`p ARGS` sends one private-pointer command, positions in logical px; `even` waits for
# the bar's cursor), then take one frame with grim. Every process lives inside that sway session and ends with it.
shot() {
	local name=$1 wall=$2 steps=$3 app
	[[ -z ${ONLY:-} || " $ONLY " == *" $name "* ]] || return 0
	shift 3
	local dir=$WORK/$name
	rm -rf "$dir" && mkdir -p "$dir" || return 1
	{
		echo "set -u; exec > '$dir/drive.log' 2>&1; trap 'swaymsg exit' EXIT"
		echo "exec 3> >(BEAD_PRIVATE_INPUT_PROOF=1 '$BIN/examples/private-pointer' > '$dir/pointer.log' 2>&1)"
		echo "p() { if [ \$1 = move ]; then echo \"move \$2 \$3 1280 720\" >&3; else echo \"\$*\" >&3; fi; sleep .2; }"
		# The bar's cursor shows on even seconds: land the shot (1.5 s after the steps) 0.4 s into one.
		echo "even() { python3 -c 'import time; time.sleep((0.9 - time.time()) % 2)'; }"
		for app in "$@"; do
			echo "'$BIN/bead' run '$app' --seconds 60 > '$dir/$(basename "$app").log' 2>&1 &"
			echo "sleep 2"
		done
		echo "sleep 2; $steps"
		echo "sleep 1.5; grim -t png '$dir/shot.png'; echo grim rc=\$?"
		echo "echo stop >&3; sleep .3"
	} > "$dir/drive.sh"
	printf 'output HEADLESS-1 mode 2560x1440@60Hz scale 2 bg %s fill\ndefault_border none\nexec bash %s\n' \
		"$wall" "$dir/drive.sh" > "$dir/sway.conf"
	WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 timeout 90 \
		dbus-run-session -- "${SWAY:-sway}" -c "$dir/sway.conf" > "$dir/sway.log" 2>&1
	[ -s "$dir/shot.png" ] && cp "$dir/shot.png" "$OUT/$name.png"
}

fonts || { echo "fonts failed" >&2; exit 1; }
python3 "$TOUR/art.py" "$WORK/art" || exit 1
A=$WORK/art E=examples
rc=0
# wall NAME: the wallpaper as a 2560x1440 picture without spaces in its path, filled and centred.
wall() {
	python3 - "$WALLS" "$1" "$A" <<'PY'
import sys
from pathlib import Path
from PIL import Image, ImageOps
found = sorted(Path(sys.argv[1]).glob(sys.argv[2] + ".*"))
if not found:
    sys.exit(f"no wallpaper named {sys.argv[2]} in {sys.argv[1]}")
target = Path(sys.argv[3]) / (sys.argv[2].lower().replace(" ", "-") + ".png")
ImageOps.fit(Image.open(found[0]).convert("RGB"), (2560, 1440), Image.LANCZOS).save(target, compress_level=1)
PY
}
for name in "Fisheye Rooftop" "Autumn Gate" "Kronii" "Aquarium Room" "Pastel Bloom" "Lantern Sky"; do wall "$name" || exit 1; done
shot bar "$A/topo.jpg" "p move 1237 17; p click; sleep 1; p move 640 420; even" $E/tour-bar || rc=1
shot dock "$A/fisheye-rooftop.png" "p move 534 668" $E/tour-dock || rc=1
shot launcher "$A/bauhaus.png" "p move 640 34; p click; sleep 1; p move 1000 650" $E/tour-launcher || rc=1
shot notifications "$A/autumn-gate.png" "p move 1210 154; p click; sleep 1; p move 300 420" $E/tour-notifications || rc=1
shot now-playing "$A/synthwave.jpg" "" $E/tour-now-playing || rc=1
shot monitor "$A/kronii.png" "" $E/tour-monitor || rc=1
# The lock screen draws its own background: a copy of the app gets the wallpaper in place of its photo,
# small enough for the 1 MiB limit on a package's files.
rm -rf "$WORK/lock-app" && mkdir -p "$WORK/lock-app" && cp -r "$E/tour-lock" "$WORK/lock-app/" &&
	python3 -c 'import sys; from PIL import Image; Image.open(sys.argv[1]).resize((1920, 1080), Image.LANCZOS).save(sys.argv[2], quality=85)' \
		"$A/aquarium-room.png" "$WORK/lock-app/tour-lock/view/aurora.jpg" || rc=1
shot lock "$A/topo.jpg" "" "$WORK/lock-app/tour-lock" || rc=1
shot control-centre "$A/pastel-bloom.png" "p move 1186 27; p click; sleep 1; p move 300 420" $E/tour-control-centre || rc=1
# The hero: five apps at once, each a copy with the hero palette in place of its own.
mkdir -p "$WORK/hero-apps"
for app in monitor now-playing notifications dock bar; do
	rm -rf "$WORK/hero-apps/tour-$app" && cp -r "$E/tour-$app" "$WORK/hero-apps/" &&
		cp "$TOUR/hero-palette.json" "$WORK/hero-apps/tour-$app/palette.json" || rc=1
done
H=$WORK/hero-apps
shot hero "$A/lantern-sky.png" "even" $H/tour-monitor $H/tour-now-playing $H/tour-notifications $H/tour-dock $H/tour-bar || rc=1

# WebP: the hero at 1920x1080, each tour picture cropped to its piece (16:9 boxes in physical px) at 1280x720.
# The launcher's box starts below its strip, so the picture shows the panel without the strip's search button.
python3 - "$OUT" <<'PY' || rc=1
import sys
from pathlib import Path
from PIL import Image
out = Path(sys.argv[1])
boxes = {"hero": None, "bar": None, "dock": (320, 360, 2240, 1440), "launcher": (302, 136, 2258, 1236),
         "notifications": None, "now-playing": (853, 300, 2560, 1260), "monitor": (0, 0, 2240, 1260),
         "lock": None, "control-centre": (320, 0, 2560, 1260)}
for name, box in boxes.items():
    shot = out / f"{name}.png"
    if not shot.exists():
        print(f"missing {shot}")
        continue
    image = Image.open(shot).convert("RGB")
    image = image.crop(box) if box else image
    image.resize((1920, 1080) if name == "hero" else (1280, 720), Image.LANCZOS).save(out / f"{name}.webp", quality=84, method=6)
    print(f"{name}.webp {(out / f'{name}.webp').stat().st_size} bytes")
PY
exit $rc
