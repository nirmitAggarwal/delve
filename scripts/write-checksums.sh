#!/usr/bin/env bash
# Write SHA256SUMS for every release artifact in a directory.
#
# Usage: ./scripts/write-checksums.sh [DIST_DIR]
#
# Only final artifacts are listed, never the checksum file itself or the
# intermediate Flatpak build directories.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST="${1:-${DIST:-$ROOT/dist}}"

[[ -d "$DIST" ]] || { echo "ERROR: no such directory: $DIST" >&2; exit 1; }

cd "$DIST"

mapfile -d '' artifacts < <(
  find . -maxdepth 1 -type f \
    \( -name '*.tar.gz' -o -name '*.deb' -o -name '*.rpm' \
       -o -name '*.pkg.tar.zst' -o -name '*.flatpak' \) \
    -printf '%f\0' | sort -z
)

if [[ ${#artifacts[@]} -eq 0 ]]; then
  echo "ERROR: no release artifacts found in $DIST" >&2
  exit 1
fi

sha256sum "${artifacts[@]}" > SHA256SUMS

echo "SHA256SUMS written for ${#artifacts[@]} artifact(s):"
cat SHA256SUMS
