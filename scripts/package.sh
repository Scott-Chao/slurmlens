#!/usr/bin/env bash
# Usage: bash scripts/package.sh [vMAJOR.MINOR.PATCH]
# Build and smoke-test a local archive. No tags, repository credentials or uploads.
set -euo pipefail
cd "$(dirname "$0")/.."

target=x86_64-unknown-linux-gnu
version=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' Cargo.toml)
if [[ ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo 'Expected a stable MAJOR.MINOR.PATCH version in Cargo.toml' >&2
    exit 1
fi
if [[ $# -gt 1 || ( $# -eq 1 && $1 != "v$version" ) ]]; then
    echo "Expected tag v$version to match Cargo.toml" >&2
    exit 1
fi

# Rust embeds paths in panic messages. Keep local build and registry paths private.
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$PWD=slurmlens"
CARGO_ENCODED_RUSTFLAGS+=$'\x1f'"--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo"
export CARGO_PROFILE_RELEASE_STRIP=symbols
cargo build --locked --release --target "$target" --target-dir target

name="slurmlens-v$version-$target"
dist="$PWD/target/dist"
mkdir -p "$dist"
stage=$(mktemp -d "$PWD/target/package.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
mkdir -p "$stage/$name/docs/images"
install -m 755 "target/$target/release/slurmlens" "$stage/$name/"
install -m 644 LICENSE README.md "$stage/$name/"
install -m 644 docs/usage.md "$stage/$name/docs/"
install -m 644 docs/images/{activity,jobs,resources}.png "$stage/$name/docs/images/"

cd "$stage"
tar --owner=0 --group=0 --numeric-owner -czf "$name.tar.gz" "$name"
sha256sum "$name.tar.gz" > SHA256SUMS
sha256sum -c SHA256SUMS
mkdir check
tar -xzf "$name.tar.gz" -C check
cd "check/$name"
./slurmlens --help | grep -F -- '--demo'
# A real pseudo-terminal lets Crossterm enter raw mode. Quit after the first frame.
printf q | timeout 10s script -qec 'stty rows 24 cols 94; exec ./slurmlens --demo' /dev/null > ../screen
grep -qF 'DEMO' ../screen
grep -qF 'eval-retrieval' ../screen

cd "$stage"
install -m 644 "$name.tar.gz" SHA256SUMS "$dist/"
echo "Verified $dist/$name.tar.gz"
