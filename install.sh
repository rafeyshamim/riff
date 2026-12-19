#!/bin/sh
# riff installer: downloads the latest release binary and checks its SHA-256.
#
#   curl -fsSL https://raw.githubusercontent.com/rafeyshamim/riff/main/install.sh | sh
#
# Options (environment variables):
#   RIFF_INSTALL_DIR   where to put `riff` (default: ~/.local/bin)
#   RIFF_VERSION       a release tag like v0.2.0 (default: the latest release)
#
# Nothing runs as root. To uninstall: `riff stop`, then delete the binary and
# ~/.local/share/riff, ~/.config/riff, ~/.local/state/riff.

set -eu

REPO="rafeyshamim/riff"
INSTALL_DIR="${RIFF_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${RIFF_VERSION:-latest}"
# Testing only: download from another place (for example a local folder).
BASE_URL="${RIFF_BASE_URL:-}"

say() { printf 'riff: %s\n' "$*"; }
fail() { printf 'riff: error: %s\n' "$*" >&2; exit 1; }

[ "$(uname -s)" = "Linux" ] || fail "riff runs on Linux only"
case "$(uname -m)" in
    x86_64 | amd64) ARCH=x86_64 ;;
    aarch64 | arm64) ARCH=aarch64 ;;
    *) fail "unsupported CPU: $(uname -m) (x86_64 and aarch64 are available)" ;;
esac
command -v curl >/dev/null 2>&1 || fail "curl is needed"
command -v tar >/dev/null 2>&1 || fail "tar is needed"
if command -v sha256sum >/dev/null 2>&1; then
    SHA="sha256sum"
elif command -v shasum >/dev/null 2>&1; then
    SHA="shasum -a 256"
else
    fail "sha256sum is needed to check the download"
fi

if [ -z "$BASE_URL" ]; then
    if [ "$VERSION" = "latest" ]; then
        BASE_URL="https://github.com/$REPO/releases/latest/download"
    else
        BASE_URL="https://github.com/$REPO/releases/download/$VERSION"
    fi
    # HTTPS only, also after redirects.
    CURL="curl -fsSL --proto =https --tlsv1.2"
else
    CURL="curl -fsSL"
fi

FILE="riff-$ARCH-linux.tar.gz"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT INT TERM

say "downloading $FILE ($VERSION)…"
$CURL -o "$TMP/$FILE" "$BASE_URL/$FILE" || fail "download failed: $BASE_URL/$FILE"
$CURL -o "$TMP/SHA256SUMS" "$BASE_URL/SHA256SUMS" || fail "could not download SHA256SUMS"

say "checking the SHA-256 checksum…"
EXPECTED="$(grep " $FILE\$" "$TMP/SHA256SUMS" | cut -d' ' -f1)"
[ -n "$EXPECTED" ] || fail "$FILE is missing from SHA256SUMS"
ACTUAL="$(cd "$TMP" && $SHA "$FILE" | cut -d' ' -f1)"
[ "$EXPECTED" = "$ACTUAL" ] || fail "checksum mismatch: the download is damaged or was changed"

tar -xzf "$TMP/$FILE" -C "$TMP" riff
mkdir -p "$INSTALL_DIR"
# Install next to the old binary, then rename: a running riff keeps working.
install -m 755 "$TMP/riff" "$INSTALL_DIR/.riff.new"
mv -f "$INSTALL_DIR/.riff.new" "$INSTALL_DIR/riff"
say "installed $("$INSTALL_DIR/riff" --version) to $INSTALL_DIR/riff"

# riff needs a Chromium-based browser for Apple's DRM (Widevine).
FOUND=""
for browser in brave brave-browser google-chrome-stable google-chrome chromium; do
    if command -v "$browser" >/dev/null 2>&1; then FOUND="$browser"; break; fi
done
if [ -z "$FOUND" ] && [ -z "${RIFF_BROWSER:-}" ]; then
    say "note: no Brave, Chrome or Chromium found. Install one (riff plays music through it)."
fi

case ":$PATH:" in
    *":$INSTALL_DIR:"*) ;;
    *) say "note: $INSTALL_DIR is not in your PATH. Add it, for example:"
       say "      echo 'export PATH=\"$INSTALL_DIR:\$PATH\"' >> ~/.profile" ;;
esac

say "next: run 'riff login' once to sign in, then 'riff'."
