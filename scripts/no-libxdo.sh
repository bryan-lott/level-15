#!/bin/sh
# For machines without libxdo (CI installs it with apt; see crates/l15-desktop/README.md).
# dioxus-desktop pulls in muda and tray-icon, whose default `libxdo` feature only backs
# text-editing menu items that l15-desktop does not use. This copies both crates from the cargo
# registry with that feature off into target/no-libxdo/ and writes target/no-libxdo/config.toml.
# Then build with:  cargo --config target/no-libxdo/config.toml build -p l15-desktop
# Cargo rewrites Cargo.lock for the patch: `git checkout Cargo.lock` before committing.
set -e
cd "$(dirname "$0")/.."
out=target/no-libxdo
reg=$(ls -d ~/.cargo/registry/src/*/muda-0.17.2 | head -1 | xargs dirname)
rm -rf "$out" && mkdir -p "$out"
cp -r "$reg/muda-0.17.2" "$out/muda"
cp -r "$reg/tray-icon-0.21.3" "$out/tray-icon"
# drop the first `"libxdo",` line (inside muda's `default = [...]`)
sed -i '0,/^    "libxdo",$/{/^    "libxdo",$/d}' "$out/muda/Cargo.toml"
sed -i 's/^default = \["libxdo"\]/default = []/' "$out/tray-icon/Cargo.toml"
cat > "$out/config.toml" <<EOF
[patch.crates-io]
muda = { path = "$PWD/$out/muda" }
tray-icon = { path = "$PWD/$out/tray-icon" }
EOF
echo "wrote $out/config.toml"
