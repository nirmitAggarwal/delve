#!/usr/bin/env bash
# One-command release: build the tarball, then every native package that the
# host can produce (.deb, .rpm, .pkg.tar.zst). Artifacts land in dist/.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

./scripts/package-release.sh
./scripts/package-native.sh

echo
echo "Release complete. Publish the contents of dist/ together with SHA256SUMS."
