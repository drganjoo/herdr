#!/usr/bin/env bash
# Build the release binary. On macOS, re-sign it with a stable identity.
#
# Cargo signs Apple binaries with an ad-hoc signature whose identifier
# changes on every build. macOS ties privacy permissions (Screen Recording,
# Accessibility, ...) to the signature, so each rebuild silently loses them.
# Signing with a real certificate and a fixed identifier keeps them.
#
# HERDR_CODESIGN_IDENTITY  certificate to sign with (default: the first
#                          "Apple Development" identity in the keychain)
# HERDR_CODESIGN_ID        bundle identifier to use (default: dev.herdr)
set -euo pipefail

cd "$(dirname "$0")/.."
cargo build --release --locked "$@"

[[ "$(uname -s)" == Darwin ]] || exit 0

bin="${CARGO_TARGET_DIR:-target}/release/herdr"
identity="${HERDR_CODESIGN_IDENTITY:-}"
if [[ -z "$identity" ]]; then
    identity="$(security find-identity -v -p codesigning 2>/dev/null \
        | sed -n 's/.*"\(Apple Development:[^"]*\)".*/\1/p' | head -n1)"
fi
if [[ -z "$identity" ]]; then
    echo "warning: no code-signing identity found; $bin keeps its ad-hoc signature" >&2
    echo "         (macOS permissions will reset on every rebuild)" >&2
    exit 0
fi

if ! codesign --force --sign "$identity" --identifier "${HERDR_CODESIGN_ID:-dev.herdr}" "$bin"; then
    echo "error: codesign failed. errSecInternalComponent means the keychain is locked;" >&2
    echo "       run: security unlock-keychain ~/Library/Keychains/login.keychain-db" >&2
    exit 1
fi
echo "signed $bin with \"$identity\""
scripts/macos_app.sh "$bin" "$identity"
