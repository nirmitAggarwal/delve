#!/usr/bin/env bash
# Build Delve from source and package it as a Debian .deb.
#
# Usage:
#   ./scripts/build-deb.sh                 # build the app, then the package
#   ./scripts/build-deb.sh --no-build      # package an existing release binary
#   ./scripts/build-deb.sh --output DIR    # write the package somewhere else
#
# The script needs cargo, a GTK 4.10+ development environment, dpkg-deb, and
# (optionally) dpkg-shlibdeps for computed runtime dependencies. It never needs
# root: the package is assembled in a temporary directory and written to dist/.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

APP_ID="io.github.delve.FileManager"
PKG_NAME="delve"
MAINTAINER="${DEB_MAINTAINER:-Delve contributors <noreply@codebuff.com>}"
HOMEPAGE="https://github.com/nirmitAggarwal/delve"
DIST="${DIST:-$ROOT/dist}"
BUILD=1

die() { echo "ERROR: $*" >&2; exit 1; }
warn() { echo "WARNING: $*" >&2; }

usage() {
  sed -n '2,12p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --no-build) BUILD=0; shift ;;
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

ARCH_RAW="${ARCH:-$(uname -m)}"
case "$ARCH_RAW" in
  x86_64|amd64)
    DEB_ARCH="amd64" ;;
  aarch64|arm64)
    DEB_ARCH="arm64" ;;
  armv7l|armv7hl)
    DEB_ARCH="armhf" ;;
  armv6l)
    DEB_ARCH="armel" ;;
  i686|i386)
    DEB_ARCH="i386" ;;
  riscv64)
    DEB_ARCH="riscv64" ;;
  ppc64le)
    DEB_ARCH="ppc64el" ;;
  s390x)
    DEB_ARCH="s390x" ;;
  *)
    warn "Unknown architecture '$ARCH_RAW'; using it verbatim for the package."
    DEB_ARCH="$ARCH_RAW" ;;
esac

command -v dpkg-deb >/dev/null 2>&1 || die "dpkg-deb is required to build a .deb."

if [[ "$BUILD" -eq 1 ]]; then
  command -v cargo >/dev/null 2>&1 || die "cargo is required to build Delve."

  # Render PNG application icons before compiling: build.rs embeds whichever
  # raster files exist at build time.
  if command -v rsvg-convert >/dev/null 2>&1; then
    "$ROOT/scripts/render-app-icons.sh" >/dev/null
  else
    warn "rsvg-convert not found; bundling the checked-in PNG icons as-is."
  fi

  echo "==> Building release binary (cargo build --release --locked)"
  if [[ -f Cargo.lock ]]; then
    cargo build --release --locked
  else
    cargo build --release
  fi
fi

BINARY="$ROOT/target/release/delve"
[[ -x "$BINARY" ]] || die "Release binary not found at $BINARY. Run without --no-build."

echo "==> Validating desktop entry and AppStream metadata"
if command -v desktop-file-validate >/dev/null 2>&1; then
  desktop-file-validate "packaging/$APP_ID.desktop"
else
  warn "desktop-file-validate not found; skipping desktop entry validation."
fi
if command -v appstreamcli >/dev/null 2>&1; then
  if ! appstreamcli validate --no-net "packaging/$APP_ID.metainfo.xml"; then
    die "AppStream metadata is invalid; fix it before packaging."
  fi
else
  warn "appstreamcli not found; skipping AppStream validation."
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
ROOT_DIR="$WORK/root"
DOC_DIR="$ROOT_DIR/usr/share/doc/$PKG_NAME"
LICENSE_DIR="$ROOT_DIR/usr/share/licenses/$PKG_NAME"

echo "==> Staging package tree"
install -d \
  "$ROOT_DIR/usr/bin" \
  "$ROOT_DIR/usr/share/applications" \
  "$ROOT_DIR/usr/share/metainfo" \
  "$ROOT_DIR/usr/share/icons" \
  "$DOC_DIR" \
  "$DOC_DIR/docs" \
  "$LICENSE_DIR" \
  "$ROOT_DIR/DEBIAN"

install -m 0755 "$BINARY" "$ROOT_DIR/usr/bin/delve"
install -m 0644 "packaging/$APP_ID.desktop" "$ROOT_DIR/usr/share/applications/"
install -m 0644 "packaging/$APP_ID.metainfo.xml" "$ROOT_DIR/usr/share/metainfo/"

cp -a assets/icons/hicolor "$ROOT_DIR/usr/share/icons/"
cp -a assets/icons/Delve "$ROOT_DIR/usr/share/icons/"
install -m 0644 assets/icons/COPYING.ADWAITA "$LICENSE_DIR/COPYING.ADWAITA"

install -m 0644 README.md CHANGELOG.md LICENSE "$DOC_DIR/"
install -m 0644 assets/icons/README.md "$DOC_DIR/icon-theme-README.md" 2>/dev/null || true
install -m 0644 assets/icons/COPYING.ADWAITA "$DOC_DIR/COPYING.ADWAITA"
if [[ -d docs ]]; then
  cp -a docs/. "$DOC_DIR/docs/"
fi

# Debian requires a changelog in Debian changelog format. Generate a minimal,
# honest one from the package version instead of hand-maintaining a second log.
RELEASE_DATE="$(date -u +%Y-%m-%d)"
cat > "$WORK/changelog" <<EOF
$PKG_NAME ($VERSION) unstable; urgency=medium

  * Upstream release $VERSION.

 -- $MAINTAINER  $(date -u -R)
EOF
gzip -9n -c "$WORK/changelog" > "$DOC_DIR/changelog.Debian.gz"
chmod 0644 "$DOC_DIR/changelog.Debian.gz"

# DEP-5 copyright. The bundled Adwaita-derived theme keeps its own terms; the
# full notice is shipped next to this file.
MIT_TEXT="$(cat LICENSE)"
THEME_LICENSE="$(sed -n 's/^License: //p' assets/icons/COPYING.ADWAITA | sort -u | paste -sd ';' -)"
cat > "$DOC_DIR/copyright" <<EOF
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: $PKG_NAME
Upstream-Contact: $MAINTAINER
Source: $HOMEPAGE

Files: *
Copyright: 2026 Delve contributors
License: MIT
$(printf '%s\n' "$MIT_TEXT" | sed 's/^$/./; s/^/ /')

Files: usr/share/icons/Delve/*
Copyright: 2002-2014 Adwaita icon theme contributors
License: $THEME_LICENSE
 The bundled icon theme is derived from Adwaita. The complete upstream
 copyright and licensing notice is installed at
 /usr/share/doc/$PKG_NAME/COPYING.ADWAITA and /usr/share/licenses/$PKG_NAME/COPYING.ADWAITA.
 . \\
 On Debian systems the GNU LGPL version 3 text is in
 /usr/share/common-licenses/LGPL-3.
EOF
chmod 0644 "$DOC_DIR/copyright"

echo "==> Computing runtime dependencies"
DEPENDS=""
if command -v dpkg-shlibdeps >/dev/null 2>&1; then
  # dpkg-shlibdeps reads debian/control from the working directory to map the
  # binary to a package, so give it a throwaway one.
  install -d "$WORK/debian"
  printf 'Source: %s\n\nPackage: %s\nArchitecture: %s\n' \
    "$PKG_NAME" "$PKG_NAME" "$DEB_ARCH" > "$WORK/debian/control"
  if shlibs="$(cd "$WORK" && dpkg-shlibdeps -O "$ROOT_DIR/usr/bin/delve" 2>"$WORK/shlibdeps.err")"; then
    DEPENDS="${shlibs#shlibs:Depends=}"
    # The binary is compiled with only the GTK 4.10 API. dpkg-shlibdeps reports
    # the build host's GTK version; relaxing it keeps the package installable on
    # any GTK 4.10+ distribution.
    DEPENDS="$(printf '%s' "$DEPENDS" | sed -E 's/libgtk-4-1 \(>= [0-9.]+\)/libgtk-4-1 (>= 4.10)/')"
  else
    warn "dpkg-shlibdeps could not resolve dependencies; using the static list."
    sed 's/^/    /' "$WORK/shlibdeps.err" >&2 || true
  fi
fi
if [[ -z "$DEPENDS" ]]; then
  DEPENDS="libc6 (>= 2.39), libgtk-4-1 (>= 4.10), libglib2.0-0t64 | libglib2.0-0, libcairo2, libpango-1.0-0, libgdk-pixbuf-2.0-0"
fi
# The GTK dependency is the contract stated in the documentation, so make sure
# it is present even if shlibdeps resolved only a loose symbol set.
case "$DEPENDS" in
  *libgtk-4-1*) ;;
  *) DEPENDS="libgtk-4-1 (>= 4.10), $DEPENDS" ;;
esac

INSTALLED_KB="$(du -sk "$ROOT_DIR/usr" | cut -f1)"

cat > "$ROOT_DIR/DEBIAN/control" <<EOF
Package: $PKG_NAME
Version: $VERSION
Section: utils
Priority: optional
Architecture: $DEB_ARCH
Depends: $DEPENDS
Recommends: desktop-file-utils, gtk-update-icon-cache
Installed-Size: $INSTALLED_KB
Maintainer: $MAINTAINER
Homepage: $HOMEPAGE
Description: fast, adaptable GTK4 file manager
 Delve is a distribution-neutral GTK4 file manager built for everyday file
 work. It combines five folder views, independent tabs, real file operations,
 archive support, tags, previews, and reusable command sets in one native
 Linux application.
 .
 The interface icon theme is embedded in the executable, so Delve is fully
 themed without any desktop-specific icon package.
EOF
chmod 0644 "$ROOT_DIR/DEBIAN/control"

write_maintainer_script() {
  local path="$1" mode="$2"
  cat > "$path"
  chmod "$mode" "$path"
}

write_maintainer_script "$ROOT_DIR/DEBIAN/postinst" 0755 <<'POSTINST'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications >/dev/null 2>&1 || true
fi
for tool in gtk4-update-icon-cache gtk-update-icon-cache; do
  if command -v "$tool" >/dev/null 2>&1; then
    "$tool" -q -t -f /usr/share/icons/hicolor >/dev/null 2>&1 || true
    "$tool" -q -t -f /usr/share/icons/Delve >/dev/null 2>&1 || true
    break
  fi
done
exit 0
POSTINST

write_maintainer_script "$ROOT_DIR/DEBIAN/postrm" 0755 <<'POSTRM'
#!/bin/sh
set -e
if [ "$1" = "remove" ] || [ "$1" = "purge" ]; then
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications >/dev/null 2>&1 || true
  fi
  for tool in gtk4-update-icon-cache gtk-update-icon-cache; do
    if command -v "$tool" >/dev/null 2>&1; then
      "$tool" -q -t -f /usr/share/icons/hicolor >/dev/null 2>&1 || true
      [ -d /usr/share/icons/Delve ] && "$tool" -q -t -f /usr/share/icons/Delve >/dev/null 2>&1 || true
      break
    fi
  done
fi
exit 0
POSTRM

# Normalise modes: Debian expects readable files and traversable directories,
# while the checked-out icons are group-writable.
find "$ROOT_DIR/usr" -type d -exec chmod 0755 {} +
find "$ROOT_DIR/usr" -type f -exec chmod 0644 {} +
chmod 0755 "$ROOT_DIR/usr/bin/delve"

# md5sums for every shipped file, in package-relative form.
(
  cd "$ROOT_DIR"
  find usr -type f -print0 | sort -z | xargs -0 md5sum > DEBIAN/md5sums
)
chmod 0644 "$ROOT_DIR/DEBIAN/md5sums"

mkdir -p "$DIST"
OUT="$DIST/${PKG_NAME}_${VERSION}_${DEB_ARCH}.deb"

# Reproducible timestamps when the package is built from a git checkout.
if [[ -z "${SOURCE_DATE_EPOCH:-}" ]] && git rev-parse --git-dir >/dev/null 2>&1; then
  SOURCE_DATE_EPOCH="$(git log -1 --format=%ct 2>/dev/null || true)"
fi
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-}"

echo "==> Building $OUT"
dpkg-deb --root-owner-group -Zxz --build "$ROOT_DIR" "$OUT" >/dev/null

if ! dpkg-deb --info "$OUT" >/dev/null 2>&1; then
  die "The package failed dpkg-deb integrity checks."
fi

echo
dpkg-deb --info "$OUT" | sed -n '1,20p'
echo
echo "Package written to: $OUT"
echo "Install with:       sudo apt install ./$(basename "$OUT")"
echo "Inspect with:       dpkg-deb -c $(basename "$OUT")"
echo "Checksum:           $(sha256sum "$OUT" | cut -d' ' -f1)"
