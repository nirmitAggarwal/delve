#!/usr/bin/env bash
# Build a Flatpak bundle of Delve from the current working tree.
#
# The committed manifest (packaging/flatpak/io.github.delve.FileManager.json)
# builds from the tagged release commit. This script generates a temporary copy
# that builds the local checkout instead, so uncommitted changes are included.
#
# Usage:
#   ./scripts/build-flatpak.sh              # build dist/delve_<ver>_<arch>.flatpak
#   ./scripts/build-flatpak.sh --install    # build, then install for this user
#
# Requirements: flatpak, flatpak-builder, the Flathub remote, and network access
# the first time so flatpak-builder can install the runtime, SDK, and the Rust
# SDK extension. Cargo itself builds offline from packaging/flatpak/cargo-sources.json.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

APP_ID="io.github.delve.FileManager"
DIST="${DIST:-$ROOT/dist}"
INSTALL=0

die() { echo "ERROR: $*" >&2; exit 1; }
warn() { echo "WARNING: $*" >&2; }

usage() { sed -n '2,14p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --install) INSTALL=1; shift ;;
    --output)
      [[ $# -ge 2 ]] || die "--output needs a directory"
      DIST="$2"
      shift 2
      ;;
    -h|--help) usage; exit 0 ;;
    *) die "Unknown option: $1 (try --help)" ;;
  esac
done

VERSION="$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
[[ -n "$VERSION" ]] || die "Could not read the version from Cargo.toml."

case "$(uname -m)" in
  x86_64|amd64) FLATPAK_ARCH="x86_64" ;;
  aarch64|arm64) FLATPAK_ARCH="aarch64" ;;
  *) die "Flatpak release bundles are built for x86_64 and aarch64 only." ;;
esac

command -v flatpak >/dev/null 2>&1 || die "flatpak is required. Install the flatpak package."
command -v flatpak-builder >/dev/null 2>&1 || \
  die "flatpak-builder is required. On Debian: sudo apt install flatpak-builder."
command -v python3 >/dev/null 2>&1 || die "python3 is required to prepare the local manifest."
[[ -f packaging/flatpak/cargo-sources.json ]] || \
  die "packaging/flatpak/cargo-sources.json is missing. Regenerate it from Cargo.lock (see packaging/flatpak/README.md)."

RUNTIME_VERSION="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["runtime-version"])' \
  packaging/flatpak/io.github.delve.FileManager.json)"

if ! flatpak remotes --columns=name 2>/dev/null | grep -qx flathub; then
  warn "The flathub remote is not configured; adding it for this user."
  flatpak remote-add --user --if-not-exists flathub \
    https://dl.flathub.org/repo/flathub.flatpakrepo
fi

WORK="$DIST/flatpak"
STAGE="$WORK/source"
BUILD_DIR="$WORK/build"
REPO="$WORK/repo"
MANIFEST="$WORK/$APP_ID.local.json"

echo "==> Staging the working tree"
rm -rf "$STAGE"
mkdir -p "$STAGE"
# Copy only source inputs; never the build output or VCS data.
tar -C "$ROOT" \
  --exclude='./target' \
  --exclude='./dist' \
  --exclude='./.git' \
  --exclude='./.flatpak-builder' \
  --exclude='./advertisement' \
  --exclude='./references' \
  --exclude='./main.pdf' \
  --exclude='./.freebuff' \
  -cf - . | tar -C "$STAGE" -xf -

cp packaging/flatpak/cargo-sources.json "$WORK/cargo-sources.json"

echo "==> Generating the local manifest"
python3 - "$ROOT" "$STAGE" "$MANIFEST" <<'PY'
import json
import sys

root, stage, out = sys.argv[1:4]
with open(f"{root}/packaging/flatpak/io.github.delve.FileManager.json", encoding="utf-8") as handle:
    manifest = json.load(handle)

module = manifest["modules"][0]
# The committed manifest builds the tagged release from git. For a local build,
# replace that source with the staged working tree (paths are relative to the
# generated manifest).
module["sources"][0] = {"type": "dir", "path": "source"}

with open(out, "w", encoding="utf-8") as handle:
    json.dump(manifest, handle, indent=2)
    handle.write("\n")
PY

echo "==> Building Flatpak (runtime org.gnome.Platform $RUNTIME_VERSION)"
mkdir -p "$WORK"
flatpak-builder \
  --user \
  --disable-rofiles-fuse \
  --force-clean \
  --state-dir="$WORK/.flatpak-builder" \
  --repo="$REPO" \
  --default-branch=stable \
  --arch="$FLATPAK_ARCH" \
  --install-deps-from=flathub \
  "$BUILD_DIR" "$MANIFEST"

OUT="$DIST/delve_${VERSION}_${FLATPAK_ARCH}.flatpak"
echo "==> Exporting $OUT"
flatpak build-bundle "$REPO" "$OUT" "$APP_ID" stable --arch="$FLATPAK_ARCH"

if [[ "$INSTALL" -eq 1 ]]; then
  echo "==> Installing for the current user"
  flatpak install --user --noninteractive "$OUT"
  echo "Run with: flatpak run $APP_ID"
fi

echo
echo "Flatpak bundle written to: $OUT"
echo "Install with:              flatpak install --user ./$(basename "$OUT")"
echo "Checksum:                  $(sha256sum "$OUT" | cut -d' ' -f1)"
