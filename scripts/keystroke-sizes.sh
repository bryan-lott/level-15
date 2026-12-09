#!/usr/bin/env bash
# Does the native-Wayland paint cost follow the window's area? Same typing, three window sizes.
cd "$(dirname "$0")/.."
if [ -z "$L15_INHIBITED" ]; then export L15_INHIBITED=1; exec systemd-inhibit --what=idle --who=keystroke-sizes --why="measuring the desktop app" "$0" "$@"; fi
O=${1:-target/keystroke-bench}
B="scripts/keystroke-bench.py --out $O"
$B --runs 2 --cells wayland --tag=-640x400 --extra-env L15_SELFTEST_SIZE=640x400
$B --runs 2 --cells wayland --tag=-1280x800
$B --runs 2 --cells wayland --tag=-1920x1200 --extra-env L15_SELFTEST_SIZE=1920x1200
$B --runs 2 --cells xwayland --tag=-640x400 --extra-env L15_SELFTEST_SIZE=640x400
$B --runs 2 --cells xwayland --tag=-1920x1200 --extra-env L15_SELFTEST_SIZE=1920x1200
echo ALL DONE
