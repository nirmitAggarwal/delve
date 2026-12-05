# Build and release Delve

This guide is for developers producing a checked, installable Delve release. It
covers the toolchain, versioning, the release tarball, the Debian package, the
Flatpak bundle, the RPM and Arch packages, checksums, and publishing to GitHub.
For which distributions each artifact supports, see
[Supported Linux distributions](supported-distributions.md).

## Toolchain

Delve is a Rust 2021 project using GTK4 through the `gtk4` crate. It requires:

| Tool | Purpose |
| --- | --- |
| Rust 1.80 or newer | Compiler and Cargo. |
| GTK 4.10 development headers | `gtk4` crate build dependency. |
| `pkg-config` | Finds GTK and GLib. |
| `glib-compile-resources` | `build.rs` compiles `assets/icons` into the binary. |
| `dpkg-deb` | Builds the Debian package. |
| `dpkg-shlibdeps` (dpkg-dev) | Computes the Debian package's runtime dependencies. |
| `desktop-file-validate` | Validates the desktop entry. |
| `appstreamcli` | Validates AppStream metadata. |
| `rsvg-convert` | Regenerates PNG application icons. |
| `sha256sum` | Release checksums. |
| `flatpak`, `flatpak-builder` | Optional; builds the Flatpak bundle. |
| `rpmbuild` | Optional; builds the RPM package. |
| `makepkg` | Optional; builds the Arch package. |

Debian / Ubuntu:

```sh
sudo apt install build-essential pkg-config libgtk-4-dev libglib2.0-dev-bin \
  dpkg-dev desktop-file-utils appstream librsvg2-bin flatpak flatpak-builder
```

Fedora:

```sh
sudo dnf install gcc gcc-c++ make pkgconf-pkg-config gtk4-devel glib2-devel \
  dpkg-dev desktop-file-utils appstream librsvg2-tools flatpak flatpak-builder
```

Arch Linux:

```sh
sudo pacman -S base-devel pkgconf gtk4 glib2 dpkg desktop-file-utils appstream librsvg flatpak flatpak-builder
```

The build reads all icon assets from the checkout. It does not download
anything. The release binary embeds the icon theme as a GResource, so the build
works fully offline once the Rust toolchain and system packages are present.
The Flatpak build is the one exception: Cargo builds offline from
`packaging/flatpak/cargo-sources.json`, but `flatpak-builder` downloads the
runtime and SDK the first time.

## Get the source

Use the project's release source archive or a clone of the repository. The build
needs the whole checkout, including `assets/icons`; a source archive must not
strip assets.

```sh
cd delve
cargo metadata --no-deps --format-version 1 >/dev/null
```

The last command is a quick sanity check that Cargo can read the manifest.

## Development build

```sh
cargo build
./target/debug/delve ~/Downloads
```

Debug builds are unstripped and faster to compile. The current dead-code
warnings are known and do not affect behaviour; do not suppress them with crate
attributes just to obtain a quiet build. Treat any error, and any new warning
category, as a release blocker.

Useful checks while developing:

```sh
cargo fmt --check
cargo check
cargo build --message-format short
```

There is no automated test suite. Do not claim a test suite exists. Manual
runtime verification is part of the release checklist below.

## Release build

Always build with the checked-in lockfile:

```sh
cargo build --release --locked
```

The release profile uses `opt-level = 2`, thin LTO, and symbol stripping. The
result is `target/release/delve`.

The build embeds every file under `assets/icons/Delve/`,
`assets/icons/hicolor/`, and `assets/delve.svg`, plus the bundled icon index and
licensing notice. The generated manifest and GResource live in Cargo's
`OUT_DIR`; they are build artifacts, not source files.

To regenerate application icons after changing the logo:

```sh
./scripts/render-app-icons.sh
cargo build --release --locked
```

The icon script uses `assets/delve.svg` and writes PNGs at 16, 24, 32, 48, 64,
128, 256, and 512 pixels, plus the scalable icon. Review
`assets/icons/README.md` before changing the bundled theme or its licensing.

## Versioning

Delve uses semantic versioning. A release changes:

1. `version` in `Cargo.toml`.
2. The `delve` package version in `Cargo.lock` (Cargo updates it when the
   manifest changes).
3. The new release entry in `packaging/io.github.delve.FileManager.metainfo.xml`
   (`version` and `date`).
4. A new heading in `CHANGELOG.md`.
5. `pkgver` in `PKGBUILD` and `Version` in `delve.spec`.
6. The `tag` of the git source in
   `packaging/flatpak/io.github.delve.FileManager.json` (for example `v1.0.2`).

After changing `Cargo.lock`, regenerate the Flatpak Cargo sources:

```sh
python3 -m venv /tmp/flatpak-cargo
/tmp/flatpak-cargo/bin/pip install aiohttp tomlkit
curl -fsSL -o /tmp/flatpak-cargo-generator.py \
  https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/master/cargo/flatpak-cargo-generator.py
/tmp/flatpak-cargo/bin/python /tmp/flatpak-cargo-generator.py \
  Cargo.lock -o packaging/flatpak/cargo-sources.json
```

Commit the regenerated `cargo-sources.json`. A stale file fails the offline
Flatpak build, which is the intended signal.

Keep the AppStream release date in ISO `YYYY-MM-DD` form and make it the actual
release date, not the date the code was written.

If the settings schema changes, increment `SETTINGS_VERSION` in
`src/settings.rs` and document migration behaviour. If the application ID
changes, update all of these together:

- `Cargo.toml` binary name, if applicable
- `src/main.rs` `application_id`
- `src/app.rs` window icon name
- desktop file name and `Icon=`
- AppStream `<id>` and launchable
- the Flatpak manifest `id` and file names, and `finish-args` if needed
- install, uninstall, and package scripts
- icon file names

Do not change the application ID after publishing without providing a migration
path; desktop environments key application identity, notifications, icon
lookups, and Flatpak upgrades to it.

## Validate metadata

```sh
desktop-file-validate packaging/io.github.delve.FileManager.desktop
appstreamcli validate --no-net packaging/io.github.delve.FileManager.metainfo.xml
```

Both must exit 0. `desktop-file-validate` emits only an optional category hint;
the required categories are present. The AppStream file declares its homepage
and bug tracker, so `appstreamcli` should report a successful validation. Do not
replace the homepage with a dead link.

## Release artifacts

A release produces these files in `dist/`:

| Artifact | Built by | Covers |
| --- | --- | --- |
| `delve-<version>-linux-<arch>.tar.gz` | `scripts/package-release.sh` | Any distribution with GTK 4.10+ and a matching glibc. |
| `delve_<version>_<debarch>.deb` | `scripts/build-deb.sh` | Debian 13, Ubuntu 24.04+, Mint 22+, Pop!_OS 24.04. |
| `delve-<version>-1-<arch>.pkg.tar.zst` | `scripts/package-native.sh` | Arch, Manjaro, EndeavourOS. |
| `delve-<version>-1.<arch>.rpm` | `scripts/package-native.sh` | Fedora 40+, RHEL 10+, CentOS Stream 10, openSUSE. |
| `delve_<version>_<arch>.flatpak` | `scripts/build-flatpak.sh` | Any Flatpak host, independent of system GTK/glibc. |
| `SHA256SUMS` | `scripts/write-checksums.sh` | Every artifact above. |

GitHub releases attach the tarball, both `.deb` architectures, both Flatpak
bundles, and `SHA256SUMS`. RPM and Arch packages are built locally by
`release.sh` or `package-native.sh` and are uploaded only when using
`release.sh --publish` on a host with `rpmbuild` or `makepkg`.

One command builds all of them:

```sh
./scripts/release.sh
```

Artifacts whose optional toolchain is missing are skipped with a warning; the
script fails only when a required build step fails. `SKIP_FLATPAK=1` skips the
Flatpak bundle explicitly.

## The Debian package

`scripts/build-deb.sh` is the only `.deb` builder. It compiles the Cargo app,
then assembles a Debian policy-compliant package:

- `/usr/bin/delve`
- `/usr/share/applications/io.github.delve.FileManager.desktop`
- `/usr/share/metainfo/io.github.delve.FileManager.metainfo.xml`
- `/usr/share/icons/hicolor/...` and `/usr/share/icons/Delve/...`
- `/usr/share/doc/delve/{README.md,CHANGELOG.md,copyright,changelog.Debian.gz}`,
  with the documentation set under `docs/`
- `/usr/share/licenses/delve/COPYING.ADWAITA`
- `DEBIAN/control`, `md5sums`, `postinst`, and `postrm`

```sh
./scripts/build-deb.sh              # cargo build --release --locked, then dpkg-deb
./scripts/build-deb.sh --no-build   # package an existing target/release/delve
./scripts/build-deb.sh --output DIR # write the package elsewhere
```

Two details matter for compatibility:

- **Dependencies are computed with `dpkg-shlibdeps`,** so the package declares
  the libraries the binary actually links. The GTK requirement is then pinned to
  `libgtk-4-1 (>= 4.10)`, because the crate is compiled with only the `v4_10`
  feature and never uses newer symbols, even when built against a newer GTK.
- **The glibc floor is inherited from the build host.** Official packages are
  built in CI on Ubuntu 24.04, so they require glibc 2.39. A package built
  locally on a newer distribution will require that distribution's glibc; do not
  upload such a package as an official artifact. CI is the canonical source of
  released `.deb` files.

The package refreshes the desktop database and icon caches in `postinst` and
`postrm` when the tools are installed. Install it with:

```sh
sudo apt install ./dist/delve_1.0.2_amd64.deb
```

## Flatpak

The release manifest is
`packaging/flatpak/io.github.delve.FileManager.json`, targeting the current
`org.gnome.Platform` runtime and the matching
`org.freedesktop.Sdk.Extension.rust-stable`. The committed manifest builds the
tagged git commit and uses `cargo-sources.json` for an offline Cargo build.

Build a bundle from the working tree, including uncommitted changes:

```sh
./scripts/build-flatpak.sh
flatpak install --user ./dist/delve_1.0.2_x86_64.flatpak
flatpak run io.github.delve.FileManager
```

The script stages the checkout, rewrites the manifest's git source to that
staging directory, and exports a `.flatpak` bundle. It needs `flatpak`,
`flatpak-builder`, the Flathub remote, and network access for the runtime and
SDK. Cargo itself stays offline.

Flatpak specifics that regularly trip people up:

- `runtime-version` must be a branch that exists on Flathub, and the Rust SDK
  extension branch must match it.
- `CARGO_HOME` must be `/run/build/delve/cargo`; the module is named `delve`.
- The sandbox cannot launch host terminals or arbitrary host binaries. Document
  any new sandbox permission in `packaging/flatpak/README.md` and in
  [Install on Linux](install-linux.md#flatpak).
- Flathub builds from its own copy of the manifest. Publishing there is a manual
  pull request; see `packaging/flatpak/README.md`.

## RPM and Arch packages

`scripts/package-native.sh` builds the RPM and Arch packages from the release
tarball. It does not compile anything; if the tarball is missing it is built
first. `TARBALL=/path/to/archive.tar.gz` overrides the input.

```sh
./scripts/package-native.sh
```

Missing `rpmbuild` or `makepkg` is a warning, not a failure. `makepkg` refuses
to run as root, so build the Arch package as a normal user. Run a package build
on the architecture it targets; do not rename a package to claim a different
architecture than the binary it contains.

## Publishing to GitHub

There are two supported paths. Both create the same release: tag `v<version>`,
the artifacts, `SHA256SUMS`, and the changelog section as the release body.

### Automatic (tag push)

`.github/workflows/release.yml` runs on any tag matching `v*`:

1. `build-linux` builds the tarball and `.deb` on `x86_64` and `aarch64`.
2. `build-flatpak` builds the Flatpak bundle on both architectures.
3. `release` downloads every artifact, writes `SHA256SUMS`, extracts the
   matching `CHANGELOG.md` section, and publishes the GitHub release.

The workflow fails fast if the tag does not match `Cargo.toml`, so a release
cannot silently contain the previous version. `workflow_dispatch` runs the build
jobs without publishing, which is the way to test the pipeline.

Cut a release with:

```sh
# after version, changelog, metadata, and Flatpak tag are committed and pushed
git tag -a v1.0.2 -m "Delve 1.0.2"
git push origin v1.0.2
```

The tag push is the trigger. Do not rebuild or replace artifacts under the same
version afterwards.

### Manual (local build and upload)

```sh
./scripts/release.sh --publish
```

This builds every artifact the host supports, writes `SHA256SUMS`, and uses the
GitHub CLI (`gh`) to create or update the release for `v<version>`, uploading
the tarball, `.deb`, `.rpm`, Arch package, Flatpak bundle, and checksums. It
creates the tag on GitHub from the current commit if it does not exist. It
requires `gh auth login` and a clean, committed tree. `--publish` is the only
path that touches GitHub; without it, `release.sh` is purely local.

Flathub and the AUR are separate distribution channels. A GitHub release does
not update them automatically; see `packaging/flatpak/README.md` for Flathub and
push an updated `PKGBUILD` for the AUR.

## Release checklist

Run these in order. A release is not ready until every item passes or a written
exception is recorded.

### 1. Clean source state

```sh
git status --short
```

Review the diff. The release must include the intended changes and no generated
`target/`, `dist/`, or `.flatpak-builder/` files. Confirm the version was bumped
in every place listed under [Versioning](#versioning), including the Flatpak
manifest tag.

### 2. Compile

```sh
cargo build --release --locked
```

Require exit status 0. Do not release with compiler errors. Inspect warnings;
the known dead-code warnings are acceptable, new behavioural warnings are not.

### 3. Validate metadata

```sh
desktop-file-validate packaging/io.github.delve.FileManager.desktop
appstreamcli validate --no-net packaging/io.github.delve.FileManager.metainfo.xml
```

Both must exit 0. Fix errors; do not ship a dead homepage or bug-tracker URL.

### 4. Verify the bundle contents

```sh
find assets/icons/Delve -type f | wc -l          # expected: 756
find assets/icons/hicolor -type f | wc -l        # expected: 9
test -f assets/icons/Delve/index.theme
test -f assets/icons/COPYING.ADWAITA
```

If you intentionally change the theme, update these counts and the notes in
`assets/icons/README.md`.

### 5. Test a staged install

```sh
rm -rf /tmp/delve-stage
./scripts/install.sh --prefix /usr --destdir /tmp/delve-stage
test -x /tmp/delve-stage/usr/bin/delve
test -f /tmp/delve-stage/usr/share/applications/io.github.delve.FileManager.desktop
test -f /tmp/delve-stage/usr/share/icons/hicolor/512x512/apps/io.github.delve.FileManager.png
test -f /tmp/delve-stage/usr/share/icons/Delve/index.theme
test -f /tmp/delve-stage/usr/share/doc/delve/README.md
test -f /tmp/delve-stage/usr/share/licenses/delve/COPYING.ADWAITA
```

Remove the tree with `./scripts/uninstall.sh --prefix /usr --destdir
/tmp/delve-stage` and confirm the executable and metadata are gone while no user
data was touched.

### 6. Runtime smoke test

Launch the release binary with isolated XDG directories:

```sh
rm -rf /tmp/delve-release-test
mkdir -p /tmp/delve-release-test/{cfg,data,cache,home}
HOME=/tmp/delve-release-test/home \
XDG_CONFIG_HOME=/tmp/delve-release-test/cfg \
XDG_DATA_HOME=/tmp/delve-release-test/data \
XDG_CACHE_HOME=/tmp/delve-release-test/cache \
./target/release/delve /tmp
```

Check, at minimum: the window opens with the Delve icon; toolbar and sidebar
icons render without a host icon theme; Icon, Detail, Recursive, Treemap, and
Graph views switch without losing selection; a tab opens/closes and history
works; Search, Settings, and Quick Spotlight open; a harmless copy and rename
can be undone; closing writes settings under the isolated config directory. Do
not test destructive operations on real data.

### 7. Build every artifact and verify checksums

```sh
./scripts/release.sh
cd dist && sha256sum -c SHA256SUMS
```

Then:

```sh
dpkg-deb --info delve_1.0.2_amd64.deb
dpkg-deb -c delve_1.0.2_amd64.deb | head
dpkg-deb --ctrl-tarfile delve_1.0.2_amd64.deb | tar -xO ./md5sums | head
```

Confirm that `Depends:` includes `libgtk-4-1 (>= 4.10)`, that `md5sums` is not
empty, and that `postinst`/`postrm` are executable. Extract the tarball into a
fresh directory and repeat the staged install and a short launch test from the
extracted copy.

For a Flatpak build, install the bundle and launch it, then confirm the app
renders and that the sandbox limitations listed in
[Install on Linux](install-linux.md#flatpak) behave as documented.

### 8. Archive the evidence

Record in the release notes:

- version, date, architecture, and distribution used
- exact build and validation commands, and the GTK/glibc versions
- any accepted warnings or skipped checks (for example a skipped Flatpak build)
- checksum of every artifact
- known limitations from the README and changelog

## Rollback

If a release is broken:

1. Mark the GitHub release as withdrawn or clearly note the issue.
2. Point users to the last known-good version. Flatpak users can roll back with
   `flatpak update --commit=<previous>` if the old commit is still available.
3. Do not silently replace an artifact under the same version and checksum.
4. Publish a patch release with the fix and a changelog entry describing the
   regression.

Local rollback is reinstalling the previous package; user configuration is
preserved. If a settings schema change is at fault, keep the
`settings.json.invalid` backup created by the loader and report it with the
support bundle.

## Reproducibility and offline builds

- `Cargo.lock` is committed; use `--locked`.
- All icons, metadata, and desktop files are checked in.
- `build.rs` invokes only `glib-compile-resources`.
- Runtime never fetches network assets.
- The release binary embeds its icon theme.
- Flatpak Cargo dependencies are vendored in
  `packaging/flatpak/cargo-sources.json`, so the Flatpak build does not reach
  crates.io.
- The `.deb` is assembled with `SOURCE_DATE_EPOCH` set from the last commit, so
  two builds from the same commit and toolchain produce the same archive.

Build timestamps and toolchain versions can still differ between machines.
Record the Rust, GTK, and runtime versions used for an official build. Official
Linux artifacts are produced in CI on Ubuntu 24.04; that defines the glibc 2.39
baseline stated in
[Supported Linux distributions](supported-distributions.md).
