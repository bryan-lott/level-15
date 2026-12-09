#!/usr/bin/env bash
# The measurement sets for the card: hop traces, quiet control, profiles, GDK_SCALE=1.
cd "$(dirname "$0")/.."
# Keep the session from idling into screen blanking while this runs (see keystroke-bench.py).
if [ -z "$L15_INHIBITED" ]; then export L15_INHIBITED=1; exec systemd-inhibit --what=idle --who=keystroke-matrix --why="measuring the desktop app" "$0" "$@"; fi
O=${1:-target/keystroke-bench}
B="scripts/keystroke-bench.py --out $O"
$B --runs 3 --cells wayland,xwayland --shot
L15_SELFTEST_QUIET=1 $B --runs 3 --cells wayland,xwayland --tag=-quiet
$B --runs 3 --cells wayland --tag=-scale1 --extra-env GDK_SCALE=1
$B --runs 2 --cells wayland,xwayland --tag=-prof --sample --profile
$B --runs 1 --cells wayland --tag=-wl --extra-env WAYLAND_DEBUG=1
echo ALL DONE
