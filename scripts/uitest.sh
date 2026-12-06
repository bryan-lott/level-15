#!/usr/bin/env bash
# Click tests: the real l15-desktop window under a private Xvfb, driven by real X11 input.
# Builds the app with `--features uitest` (never part of a release build) and the API, then runs
# crates/l15-uitest. Needs Xvfb, xdotool and (for failure screenshots) ImageMagick's `import`;
# without Xvfb or xdotool the tests skip with a message. Extra arguments go to `cargo test`.
set -euo pipefail
cd "$(dirname "$0")/.."
run() { if command -v capped >/dev/null; then capped "$@"; else "$@"; fi; }

run cargo build --locked -p l15-api -p l15-desktop --features l15-desktop/uitest
# One test binary at a time is plenty: each test already starts its own Xvfb and window.
run cargo test --locked -p l15-uitest "$@" -- --nocapture --test-threads="${UITEST_THREADS:-2}"
