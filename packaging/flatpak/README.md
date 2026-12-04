# Flatpak packaging

Delve ships as a Flatpak so it can run on distributions whose system GTK is
older than 4.10, and so one artifact works across every distribution with
Flatpak installed. The bundle carries its own GTK from `org.gnome.Platform`.

| File | Purpose |
| --- | --- |
| `io.github.delve.FileManager.json` | The release manifest. It builds the tagged commit from GitHub. |
| `cargo-sources.json` | Generated, checksummed crate sources so Cargo builds offline. |
| `../../scripts/build-flatpak.sh` | Builds a `.flatpak` bundle from the current working tree. |

## Build a bundle from your checkout

```sh
./scripts/build-flatpak.sh
# dist/delve_1.0.2_x86_64.flatpak
```

The script stages the working tree (including uncommitted changes), replaces the
manifest's git source with that staging directory, and runs `flatpak-builder`.
It needs `flatpak`, `flatpak-builder`, the Flathub remote, and network access the
first time to install the runtime, SDK, and Rust SDK extension. Cargo itself
builds offline from `cargo-sources.json`.

Install and run the result:

```sh
flatpak install --user ./dist/delve_1.0.2_x86_64.flatpak
flatpak run io.github.delve.FileManager
```

For a one-command build of every artifact, including the Flatpak when the tools
are present, use `./scripts/release.sh`.

## Regenerate the Cargo sources

`cargo-sources.json` must be regenerated whenever `Cargo.lock` changes. This is
the only step that needs network access:

```sh
python3 -m venv /tmp/flatpak-cargo
/tmp/flatpak-cargo/bin/pip install aiohttp tomlkit
curl -fsSL -o /tmp/flatpak-cargo-generator.py \
  https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/master/cargo/flatpak-cargo-generator.py
/tmp/flatpak-cargo/bin/python /tmp/flatpak-cargo-generator.py \
  Cargo.lock -o packaging/flatpak/cargo-sources.json
```

Commit the regenerated file together with `Cargo.lock`. CI does not regenerate
it; a stale file fails the offline Cargo build, which is the intended signal.

## Manifest notes

- `runtime-version` tracks the latest `org.gnome.Platform` branch on Flathub.
  Update it, `sdk-extensions`, and the runtime on a deliberate cadence; the Rust
  SDK extension branch must match.
- `build-options.env.CARGO_HOME` must be `/run/build/delve/cargo`, matching the
  module name, and `CARGO_NET_OFFLINE` must stay `true`. Without both, Cargo
  ignores the vendored sources and tries the network, which Flathub forbids.
- `finish-args` grant whole-home access because Delve is a file manager. It also
  requests network access for the optional LocalSend panel and UDisks2 for
  mounting removable media.
- **Terminal and arbitrary host commands do not work in the sandbox.** Folder
  command sets and "Open Terminal Here" cannot launch host executables. The
  application handles a missing terminal gracefully; this is a documented
  sandbox limitation, not a bug.
- The Flatpak does **not** install the 756-file bundled icon theme. The theme is
  embedded in the executable, so the sandboxed app is still fully themed; only
  the application icon is installed under `/app/share/icons`.

## Flathub submission

The manifest is written to Flathub's requirements, but submission is a separate,
manual step owned by the project maintainer:

1. Regenerate `cargo-sources.json` from the release `Cargo.lock`.
2. Build and run the bundle locally with `./scripts/build-flatpak.sh --install`.
3. Review Flathub's current submission policy and requirements yourself before
   submitting; automated or unreviewed manifests may not be accepted.
4. Fork `flathub/flathub`, add the manifest, `cargo-sources.json`, desktop file,
   and metainfo file at the repository root, and open a pull request against the
   `new-pr` branch.
5. After the Flathub build passes, the app is published at
   `https://flathub.org/apps/io.github.delve.FileManager`.

Flathub builds from its own copy of the manifest, so the committed manifest is a
starting point rather than a live deployment. Updating Flathub after a release
is a manual pull request to that repository (or an automated PR from the same
workflow, if you add one).
