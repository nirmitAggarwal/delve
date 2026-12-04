#!/usr/bin/env bash
# Build every Delve release artifact, and optionally publish it to GitHub.
#
# Usage:
#   ./scripts/release.sh               # build tarball, .deb, .rpm/.pkg.tar.zst,
#                                      # Flatpak bundle, and SHA256SUMS in dist/
#   ./scripts/release.sh --publish     # build, then create or update the GitHub
#                                      # release for v<version> with the artifacts
#
# Environment:
#   SKIP_FLATPAK=1    Skip the Flatpak bundle even when the tools are present.
#   DIST=DIR          Write artifacts somewhere other than dist/.
#
# Publishing needs the GitHub CLI (gh) authenticated for the repository, and it
# creates the git tag on GitHub from the current commit if the tag is absent.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

DIST="${DIST:-$ROOT/dist}"
PUBLISH=0

die() { echo "ERROR: $*" >&2; exit 1; }
warn() { echo "WARNING: $*" >&2; }

usage() { sed -n '2,18p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --publish) PUBLISH=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "Unknown option: $1 (try --help)" ;;
  esac
done

VERSION="$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
[[ -n "$VERSION" ]] || die "Could not read the version from Cargo.toml."
TAG="v$VERSION"

echo "==> 1/5 Release tarball"
./scripts/package-release.sh

echo
echo "==> 2/5 Debian package (built from the Cargo app)"
./scripts/build-deb.sh --no-build

echo
echo "==> 3/5 RPM and Arch packages (optional; skipped tools are warnings)"
./scripts/package-native.sh || warn "Native RPM/Arch packaging reported a problem."

echo
echo "==> 4/5 Flatpak bundle"
if [[ "${SKIP_FLATPAK:-0}" == "1" ]]; then
  echo "Skipped: SKIP_FLATPAK=1"
elif command -v flatpak-builder >/dev/null 2>&1; then
  ./scripts/build-flatpak.sh --output "$DIST"
else
  warn "flatpak-builder not found; skipping the Flatpak bundle."
  warn "Install flatpak-builder to include it, then run ./scripts/build-flatpak.sh."
fi

echo
echo "==> 5/5 Checksums"
./scripts/write-checksums.sh "$DIST"

if [[ "$PUBLISH" -eq 0 ]]; then
  echo
  echo "Release artifacts are in $DIST."
  echo "Publish them with: ./scripts/release.sh --publish"
  echo "Or upload dist/* manually to the GitHub release for $TAG."
  exit 0
fi

echo
echo "==> Publishing $TAG to GitHub"
command -v gh >/dev/null 2>&1 || die "gh (GitHub CLI) is required for --publish."
command -v git >/dev/null 2>&1 || die "git is required for --publish."
git rev-parse --git-dir >/dev/null 2>&1 || die "--publish must run inside the git checkout."
gh auth status >/dev/null 2>&1 || die "gh is not authenticated. Run: gh auth login"

# Release notes from the matching CHANGELOG section, falling back to generated
# notes when the version has no section yet.
NOTES="$(mktemp)"
trap 'rm -f "$NOTES"' EXIT
awk -v version="$VERSION" '
  $0 ~ "^## \\[" version "\\]" { capture = 1; next }
  capture && /^## \[/ { exit }
  capture { print }
' CHANGELOG.md | sed -e '/./,$!d' > "$NOTES"

assets=()
for pattern in "*.tar.gz" "*.deb" "*.rpm" "*.pkg.tar.zst" "*.flatpak"; do
  for file in "$DIST"/$pattern; do
    [[ -f "$file" ]] && assets+=("$file")
  done
done
assets+=("$DIST/SHA256SUMS")
[[ ${#assets[@]} -gt 0 ]] || die "No artifacts found in $DIST."

if gh release view "$TAG" >/dev/null 2>&1; then
  echo "Updating the existing release $TAG"
  gh release upload "$TAG" "${assets[@]}" --clobber
else
  echo "Creating release $TAG from $(git rev-parse --short HEAD)"
  if [[ -s "$NOTES" ]]; then
    gh release create "$TAG" --title "Delve $VERSION" --notes-file "$NOTES" \
      --target "$(git rev-parse HEAD)" "${assets[@]}"
  else
    gh release create "$TAG" --title "Delve $VERSION" --generate-notes \
      --target "$(git rev-parse HEAD)" "${assets[@]}"
  fi
fi

echo
echo "Published: $(gh release view "$TAG" --json url --jq .url 2>/dev/null || echo "$TAG")"
