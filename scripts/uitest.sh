#!/usr/bin/env bash
# Click tests: the real l15-desktop window under a private Xvfb, driven by real X11 input.
# Builds the app with `--features uitest` (never part of a release build) and the API, copies
# both to target/uitest/ (a later plain build must not replace them) and runs crates/l15-uitest.
# Needs Xvfb, xdotool and (for failure screenshots) ImageMagick's `import`; without Xvfb or
# xdotool the tests skip with a message. Extra arguments go to `cargo test`.
#   UITEST_THREADS=1   run the tests one at a time (default 2)
#   UITEST_RELEASE=1   build and test the optimised binaries: the debug build of the window is
#                      several times slower than a release one, which matters for timing tests
#                      (tests/perf.rs, which also needs L15_PERF=1).
set -euo pipefail
cd "$(dirname "$0")/.."
run() { if command -v capped >/dev/null; then capped "$@"; else "$@"; fi; }

profile=debug
build=(cargo build --locked)
if [ -n "${UITEST_RELEASE:-}" ]; then
    profile=release
    build+=(--release)
fi
run "${build[@]}" -p l15-api -p l15-desktop --features l15-desktop/uitest
mkdir -p target/uitest
cp "target/$profile/l15-api" "target/$profile/l15-desktop" target/uitest/
# Every click test must run: a missing tool or binary fails instead of skipping.
export L15_UITEST_REQUIRE=1
export L15_API_BIN="$PWD/target/uitest/l15-api" L15_DESKTOP_BIN="$PWD/target/uitest/l15-desktop"
# Each test starts its own Xvfb and window; two at a time is plenty.
run cargo test --locked -p l15-uitest "$@" -- --nocapture --test-threads="${UITEST_THREADS:-2}"
