#!/usr/bin/env bash
# Build a self-contained Linux release tarball and its checksum.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

APP_ID="io.github.delve.FileManager"
VERSION="$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
[[ -n "$VERSION" ]] || { echo "Could not read the version from Cargo.toml." >&2; exit 1; }
ARCH="${ARCH:-$(uname -m)}"
NAME="delve-$VERSION-linux-$ARCH"
DIST="$ROOT/dist"
STAGE="$DIST/$NAME"
TARBALL="$DIST/$NAME.tar.gz"

command -v cargo >/dev/null 2>&1 || {
  echo "cargo is required to build a release." >&2
  exit 1
}
command -v sha256sum >/dev/null 2>&1 || {
  echo "sha256sum is required to write checksums." >&2
  exit 1
}
command -v tar >/dev/null 2>&1 || {
  echo "tar is required to create the release archive." >&2
  exit 1
}

echo "==> Validating packaging metadata"
# The validators are strongly recommended but must not make a release
# impossible on a machine without desktop-file-utils/appstream installed.
if command -v desktop-file-validate >/dev/null 2>&1; then
  desktop-file-validate "packaging/$APP_ID.desktop"
else
  echo "Warning: desktop-file-validate not found; skipping desktop entry validation." >&2
fi

if command -v appstreamcli >/dev/null 2>&1; then
  # appstreamcli exits non-zero for warnings as well as errors. The only
  # accepted warning is the absence of a public project homepage; a release
  # must not invent a URL. Any other warning or error blocks packaging.
  set +e
  appstream_output="$(appstreamcli validate --no-net "packaging/$APP_ID.metainfo.xml" 2>&1)"
  appstream_status=$?
  set -e
  printf '%s\n' "$appstream_output"
  if [[ $appstream_status -ne 0 ]]; then
    unexpected="$(printf '%s\n' "$appstream_output" | grep -E '^[EWP]:' | grep -v 'url-homepage-missing' || true)"
    if printf '%s\n' "$appstream_output" | grep -qE '^E:' || [[ -n "$unexpected" ]]; then
      echo "AppStream validation contains errors or unexpected warnings." >&2
      exit 1
    fi
    echo "Accepted AppStream warning: no public homepage URL is configured."
  fi
else
  echo "Warning: appstreamcli not found; skipping AppStream validation." >&2
fi

# Render the PNG icons before compiling: build.rs embeds the raster files that
# exist at build time, so a logo change must be rendered first or the binary
# keeps the previous artwork.
if command -v rsvg-convert >/dev/null 2>&1; then
  "$ROOT/scripts/render-app-icons.sh"
else
  echo "Warning: rsvg-convert not found; bundled PNG icons may be stale." >&2
fi

echo "==> Building release binary"
if [[ -f Cargo.lock ]]; then
  cargo build --release --locked
else
  cargo build --release
fi

for required in \
  "target/release/delve" \
  "assets/delve.svg" \
  "assets/icons/Delve/index.theme" \
  "assets/icons/hicolor/scalable/apps/$APP_ID.svg" \
  "assets/icons/COPYING.ADWAITA"; do
  [[ -e "$required" ]] || {
    echo "Missing release file: $required" >&2
    exit 1
  }
done

rm -rf "$STAGE"
mkdir -p \
  "$STAGE/share/applications" \
  "$STAGE/share/metainfo" \
  "$STAGE/share/icons" \
  "$STAGE/share/licenses/delve" \
  "$STAGE/docs" \
  "$STAGE/assets/icons"

install -m 0755 target/release/delve "$STAGE/delve"
install -m 0755 scripts/install.sh "$STAGE/install.sh"
install -m 0755 scripts/uninstall.sh "$STAGE/uninstall.sh"
install -m 0644 "packaging/$APP_ID.desktop" "$STAGE/share/applications/"
install -m 0644 "packaging/$APP_ID.metainfo.xml" "$STAGE/share/metainfo/"
install -m 0644 LICENSE CHANGELOG.md README.md "$STAGE/"
install -m 0644 assets/icons/COPYING.ADWAITA "$STAGE/share/licenses/delve/"
install -m 0644 assets/delve.svg "$STAGE/assets/"
install -m 0644 assets/icons/README.md "$STAGE/assets/icons/" 2>/dev/null || true
cp -a assets/icons/COPYING.ADWAITA "$STAGE/assets/icons/"
cp -a assets/icons/hicolor "$STAGE/share/icons/"
cp -a assets/icons/Delve "$STAGE/share/icons/"
cp -a docs/. "$STAGE/docs/"

echo "==> Creating $TARBALL"
mkdir -p "$DIST"
# Fixed ownership and sorted entries keep the archive reproducible on the same
# toolchain and filesystem order.
tar -C "$DIST" --owner=0 --group=0 --numeric-owner --sort=name \
  -czf "$TARBALL" "$NAME" 2>/dev/null || tar -C "$DIST" -czf "$TARBALL" "$NAME"
(
  cd "$DIST"
  sha256sum "$(basename "$TARBALL")" > SHA256SUMS
)

echo
echo "Release artifacts:"
ls -lh "$TARBALL" "$DIST/SHA256SUMS"
echo
echo "Verify with: cd dist && sha256sum -c SHA256SUMS"
