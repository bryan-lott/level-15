#!/bin/sh
# libxdo (a Linux default feature of muda/tray-icon, pulled in by dioxus-desktop) is not
# installed here and we may not install system packages. Vendor muda 0.17.2 and tray-icon 0.21.3
# with libxdo off by default (it only backs text-editing menu items, which we do not use);
# [patch.crates-io] in Cargo.toml points at the copies.
set -e
cd "$(dirname "$0")"
reg=$(ls -d ~/.cargo/registry/src/*/muda-0.17.2 | head -1 | xargs dirname)
rm -rf vendor && mkdir -p vendor
cp -r "$reg/muda-0.17.2" vendor/muda
cp -r "$reg/tray-icon-0.21.3" vendor/tray-icon
# drop the first `"libxdo",` line (it is inside muda's `default = [...]`)
sed -i '0,/^    "libxdo",$/{/^    "libxdo",$/d}' vendor/muda/Cargo.toml
sed -i 's/^default = \["libxdo"\]/default = []/' vendor/tray-icon/Cargo.toml
grep -n '^default' -A3 vendor/muda/Cargo.toml vendor/tray-icon/Cargo.toml
