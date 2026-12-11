#!/bin/bash
# Builds a Fract release on this Mac, the only place the signing key lives:
#   scripts/release-local.sh X.Y.Z
# 1. The version must match Cargo.toml (bump it and commit first).
# 2. Checks: cargo test, clippy with warnings as errors, rustfmt, shellcheck.
# 3. Builds the Apple Silicon binary, bundles and signs dist/Fract.app with
#    the "Fract Local Signing" identity (scripts/make-signing-identity.sh),
#    and refuses any certificate but the one in release-certificate.sha1:
#    macOS ties every user's Accessibility grant to it, so a new certificate
#    would drop the grant on the next upgrade. Keep a .p12 backup of it.
# 4. Writes dist/Fract-X.Y.Z.zip, dist/SHA256SUMS.txt and dist/fract.rb, the
#    cask for the GitHub release.
# Nothing leaves the machine. Before publishing, install from the local zip:
#   brew tap-new --no-git fract/local    (once)
#   scripts/cask.sh X.Y.Z "file://$PWD/dist" > "$(brew --repo fract/local)/Casks/fract.rb"
#   brew install --cask fract/local/fract
set -euo pipefail

VERSION=${1:?usage: release-local.sh X.Y.Z}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

CARGO_VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[[ $CARGO_VERSION == "$VERSION" ]] || { echo "Cargo.toml says $CARGO_VERSION, not $VERSION" >&2; exit 1; }

echo "== checks"
cargo test --workspace --locked --quiet
cargo clippy --workspace --all-targets --locked --quiet -- -D warnings
cargo fmt --all --check
shellcheck scripts/*.sh

echo "== build"
cargo build --release --locked --quiet --target aarch64-apple-darwin
BIN=target/aarch64-apple-darwin/release/fract
scripts/bundle.sh "$BIN" "$VERSION"
codesign --verify --strict dist/Fract.app
PINNED=$(tr -d '[:space:]' <scripts/release-certificate.sha1 | tr 'a-f' 'A-F')
LEAF=$(codesign -d -r- dist/Fract.app 2>&1 | sed -n 's/.*certificate leaf = H"\([0-9a-fA-F]*\)".*/\1/p' | tr 'a-f' 'A-F')
[[ $LEAF == "$PINNED" ]] || { echo "signed with certificate ${LEAF:-none}, not the release one $PINNED" >&2; exit 1; }
[[ $(dist/Fract.app/Contents/MacOS/fract version) == "fract $VERSION" ]]

echo "== package"
ZIP="Fract-$VERSION.zip"
rm -f "dist/$ZIP"
# ditto keeps the signature's extended attributes, which plain zip drops.
ditto -c -k --keepParent dist/Fract.app "dist/$ZIP"
(cd dist && shasum -a 256 "$ZIP" >SHA256SUMS.txt)
scripts/cask.sh "$VERSION" >dist/fract.rb
echo "release: dist/$ZIP, dist/SHA256SUMS.txt, dist/fract.rb"
