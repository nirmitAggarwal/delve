#!/usr/bin/env bash
# Build native packages (.deb, .rpm, .pkg.tar.zst) from the release tarball.
#
# The release tarball is the single source of truth: it contains the stripped
# binary, desktop entry, AppStream metadata, application icons, bundled icon
# theme and documentation. Packages are assembled from that layout, so this
# script never needs the source tree, Cargo, or a compiler.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

APP_ID="io.github.delve.FileManager"
PKG_NAME="delve"
MAINTAINER="Delve contributors <noreply@codebuff.com>"

die() { echo "ERROR: $*" >&2; exit 1; }
warn() { echo "WARNING: $*" >&2; }

VERSION="$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
[[ -n "$VERSION" ]] || die "Could not read the version from Cargo.toml."

ARCH_RAW="${ARCH:-$(uname -m)}"
case "$ARCH_RAW" in
  x86_64|amd64)
    DEB_ARCH="amd64"; RPM_ARCH="x86_64" ;;
  aarch64|arm64)
    DEB_ARCH="arm64"; RPM_ARCH="aarch64" ;;
  armv7l|armv7hl)
    DEB_ARCH="armhf"; RPM_ARCH="armv7hl" ;;
  i686|i386)
    DEB_ARCH="i386"; RPM_ARCH="i686" ;;
  *)
    warn "Unknown architecture '$ARCH_RAW'; using it verbatim."
    DEB_ARCH="$ARCH_RAW"; RPM_ARCH="$ARCH_RAW" ;;
esac

NAME="delve-${VERSION}-linux-${ARCH_RAW}"
DIST="$ROOT/dist"
TARBALL="${TARBALL:-$DIST/$NAME.tar.gz}"

# One-shot behaviour: build the release tarball when it is missing instead of
# failing and asking the user to run another script first.
if [[ ! -f "$TARBALL" ]]; then
  echo "==> Release tarball not found; building it now"
  "$ROOT/scripts/package-release.sh"
fi
[[ -f "$TARBALL" ]] || die "Release tarball missing after build: $TARBALL"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

echo "==> Extracting $(basename "$TARBALL")"
tar -xzf "$TARBALL" -C "$WORK"
SRC="$WORK/$NAME"
[[ -x "$SRC/delve" ]] || die "Tarball does not contain an executable at $NAME/delve."
[[ -d "$SRC/share/icons" ]] || die "Tarball is missing share/icons."

mkdir -p "$DIST"

install_common_tree() {
  # $1: package root. Populates /usr for one native package.
  local root="$1"
  mkdir -p "$root/usr/bin" "$root/usr/share/applications" \
    "$root/usr/share/metainfo" "$root/usr/share/icons" \
    "$root/usr/share/doc/$PKG_NAME" "$root/usr/share/licenses/$PKG_NAME"
  install -m 0755 "$SRC/delve" "$root/usr/bin/delve"
  cp -a "$SRC/share/applications/." "$root/usr/share/applications/"
  cp -a "$SRC/share/metainfo/." "$root/usr/share/metainfo/"
  cp -a "$SRC/share/icons/." "$root/usr/share/icons/"
  cp -a "$SRC/docs/." "$root/usr/share/doc/$PKG_NAME/"
  install -m 0644 "$SRC/LICENSE" "$root/usr/share/doc/$PKG_NAME/LICENSE"
  install -m 0644 "$SRC/README.md" "$root/usr/share/doc/$PKG_NAME/README.md"
  install -m 0644 "$SRC/CHANGELOG.md" "$root/usr/share/doc/$PKG_NAME/CHANGELOG.md"
  if [[ -d "$SRC/share/licenses/delve" ]]; then
    cp -a "$SRC/share/licenses/delve/." "$root/usr/share/licenses/$PKG_NAME/"
  fi
}

cache_postinst=$(cat <<'POSTINST'
#!/bin/sh
set -e
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor >/dev/null 2>&1 || true
  gtk-update-icon-cache -q -t -f /usr/share/icons/Delve >/dev/null 2>&1 || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications >/dev/null 2>&1 || true
fi
exit 0
POSTINST
)

cache_postrm=$(cat <<'POSTRM'
#!/bin/sh
set -e
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor >/dev/null 2>&1 || true
  gtk-update-icon-cache -q -t -f /usr/share/icons/Delve >/dev/null 2>&1 || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications >/dev/null 2>&1 || true
fi
exit 0
POSTRM
)

build_deb() {
  if ! command -v dpkg-deb >/dev/null 2>&1; then
    warn "dpkg-deb not found; skipping the Debian package."
    return 0
  fi
  echo "==> Building Debian package"
  local root="$WORK/deb"
  install_common_tree "$root"
  mkdir -p "$root/DEBIAN"
  local installed_kb
  installed_kb="$(du -sk "$root/usr" | cut -f1)"

  cat > "$root/DEBIAN/control" <<CTRL
Package: $PKG_NAME
Version: $VERSION
Section: utils
Priority: optional
Architecture: $DEB_ARCH
Depends: libgtk-4-1 (>= 4.10)
Installed-Size: $installed_kb
Maintainer: $MAINTAINER
Description: A fast, adaptable Linux file manager
 Delve is a distribution-neutral GTK4 file manager built for everyday file
 work. It combines five folder views, independent tabs, real file operations,
 archive support, tags, previews, and reusable command sets in one native
 Linux application.
CTRL
  printf '%s\n' "$cache_postinst" > "$root/DEBIAN/postinst"
  printf '%s\n' "$cache_postrm" > "$root/DEBIAN/postrm"
  chmod 0755 "$root/DEBIAN/postinst" "$root/DEBIAN/postrm"

  local out="$DIST/${PKG_NAME}_${VERSION}_${DEB_ARCH}.deb"
  dpkg-deb --root-owner-group --build "$root" "$out" >/dev/null
  echo "    $out"
}

build_rpm() {
  if ! command -v rpmbuild >/dev/null 2>&1; then
    warn "rpmbuild not found; skipping the RPM package (install rpm-build)."
    return 0
  fi
  echo "==> Building RPM package"
  local top="$WORK/rpm"
  mkdir -p "$top"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS}
  local spec="$top/SPECS/$PKG_NAME.spec"
  cat > "$spec" <<SPEC
Name: $PKG_NAME
Version: $VERSION
Release: 1
Summary: A fast, adaptable Linux file manager
License: MIT
BuildArch: $RPM_ARCH
Requires: gtk4 >= 4.10

%description
Delve is a distribution-neutral GTK4 file manager built for everyday file
work. It combines five folder views, independent tabs, real file operations,
archive support, tags, previews, and reusable command sets in one native
Linux application.

%install
rm -rf %{buildroot}
mkdir -p %{buildroot}/usr/bin %{buildroot}/usr/share/applications \\
  %{buildroot}/usr/share/metainfo %{buildroot}/usr/share/icons \\
  %{buildroot}/usr/share/doc/$PKG_NAME %{buildroot}/usr/share/licenses/$PKG_NAME
install -m 0755 "$SRC/delve" %{buildroot}/usr/bin/delve
cp -a "$SRC/share/applications/." %{buildroot}/usr/share/applications/
cp -a "$SRC/share/metainfo/." %{buildroot}/usr/share/metainfo/
cp -a "$SRC/share/icons/." %{buildroot}/usr/share/icons/
cp -a "$SRC/docs/." %{buildroot}/usr/share/doc/$PKG_NAME/
install -m 0644 "$SRC/LICENSE" %{buildroot}/usr/share/doc/$PKG_NAME/LICENSE
install -m 0644 "$SRC/README.md" %{buildroot}/usr/share/doc/$PKG_NAME/README.md
install -m 0644 "$SRC/CHANGELOG.md" %{buildroot}/usr/share/doc/$PKG_NAME/CHANGELOG.md
if [ -d "$SRC/share/licenses/delve" ]; then
  cp -a "$SRC/share/licenses/delve/." %{buildroot}/usr/share/licenses/$PKG_NAME/
fi

%files
/usr/bin/delve
/usr/share/applications/$APP_ID.desktop
/usr/share/metainfo/$APP_ID.metainfo.xml
/usr/share/icons/Delve
/usr/share/icons/hicolor/*/apps/$APP_ID.png
/usr/share/icons/hicolor/scalable/apps/$APP_ID.svg
/usr/share/doc/$PKG_NAME
%license /usr/share/licenses/$PKG_NAME/COPYING.ADWAITA

%changelog
* Mon Nov 30 2026 $MAINTAINER - $VERSION-1
- Delve $VERSION
SPEC
  rpmbuild -bb --quiet --define "_topdir $top" "$spec"
  local rpm
  rpm="$(find "$top/RPMS" -name '*.rpm' -print -quit)"
  [[ -n "$rpm" ]] || die "rpmbuild did not produce a package."
  cp "$rpm" "$DIST/"
  echo "    $DIST/$(basename "$rpm")"
}

build_arch() {
  if ! command -v makepkg >/dev/null 2>&1; then
    warn "makepkg not found; skipping the Arch package (install pacman)."
    return 0
  fi
  if [[ "$(id -u)" -eq 0 ]]; then
    warn "makepkg refuses to run as root; skipping the Arch package."
    return 0
  fi
  echo "==> Building Arch package"
  local dir="$WORK/arch"
  mkdir -p "$dir"
  cat > "$dir/PKGBUILD" <<PKGBUILD
pkgname=$PKG_NAME
pkgver=$VERSION
pkgrel=1
pkgdesc="A fast, adaptable Linux file manager built for everyday file work"
arch=('$ARCH_RAW')
url=""
license=('MIT')
depends=('gtk4')
options=('!strip')
source=()

package() {
  install -Dm755 "$SRC/delve" "\$pkgdir/usr/bin/delve"
  cp -a "$SRC/share/." "\$pkgdir/usr/"
  install -d "\$pkgdir/usr/share/doc/$PKG_NAME" "\$pkgdir/usr/share/licenses/$PKG_NAME"
  cp -a "$SRC/docs/." "\$pkgdir/usr/share/doc/$PKG_NAME/"
  install -m 0644 "$SRC/LICENSE" "\$pkgdir/usr/share/doc/$PKG_NAME/LICENSE"
  install -m 0644 "$SRC/README.md" "\$pkgdir/usr/share/doc/$PKG_NAME/README.md"
  install -m 0644 "$SRC/CHANGELOG.md" "\$pkgdir/usr/share/doc/$PKG_NAME/CHANGELOG.md"
  if [ -d "$SRC/share/licenses/delve" ]; then
    cp -a "$SRC/share/licenses/delve/." "\$pkgdir/usr/share/licenses/$PKG_NAME/"
  fi
}
PKGBUILD
  ( cd "$dir" && PKGDEST="$DIST" makepkg -f --nodeps --noconfirm >/dev/null )
  echo "    $(find "$DIST" -maxdepth 1 -name "$PKG_NAME-$VERSION-1-*.pkg.tar.zst" -print -quit)"
}

build_deb
build_rpm
build_arch

echo
echo "Native packages in $DIST:"
shopt -s nullglob
artifacts=("$DIST"/*.deb "$DIST"/*.rpm "$DIST"/*.pkg.tar.zst)
if [[ ${#artifacts[@]} -eq 0 ]]; then
  echo "  (none built; install dpkg-deb, rpm-build, or pacman)"
else
  ls -lh "${artifacts[@]}"
fi
