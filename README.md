<p align="center">
  <img src="assets/delve.svg" width="120" height="120" alt="Delve logo">
</p>

<h1 align="center">Delve</h1>

<p align="center">
  A fast, adaptable GTK4 file manager for Linux, written in Rust.
</p>

<p align="center">
  <a href="docs/install-linux.md">Install</a> ·
  <a href="docs/user-guide.md">User guide</a> ·
  <a href="docs/supported-distributions.md">Distributions</a> ·
  <a href="docs/README.md">All docs</a>
</p>

<p align="center">
  <img src="images/home%20page.png" alt="Delve home screen with places, quick access, and pinned folders" width="100%">
</p>

Delve is a daily-driver file browser for any XDG desktop. Five synchronised
views, independent tabs, real file operations, archives, tags, a preview panel,
reusable command sets, and a theme system you can edit while the app is running.
It does not depend on GNOME, KDE, a particular icon pack, terminal, or desktop
shell — only GTK 4.10+ and a Wayland or X11 session.

**Current release: 1.0.2.** The interface icons and theme are embedded in the
binary, so Delve works offline and on minimal systems with no icon package.

## Screenshots

| | |
|:--:|:--:|
| <img src="images/icon%20theme.png" alt="Icon view with thumbnails"><br>**Icon view** | <img src="images/recursive%20theme.png" alt="Recursive tree view"><br>**Recursive view** |
| <img src="images/treemap%20view.png" alt="Treemap of folder sizes"><br>**Treemap view** | <img src="images/graph%20view.png" alt="Radial folder graph"><br>**Graph view** |

<p align="center">
  <img src="images/quick%20spotlight.png" alt="Quick spotlight search palette" width="100%">
</p>
<p align="center"><sub>Quick spotlight: search places, tags, files, folders, and commands from the keyboard.</sub></p>

## Features

- **Five synchronised views** — Icon, Detail, Recursive, Treemap, and Graph
  share selection, sort, filter, and tags. Switching never changes what is
  selected. Scans run on worker threads and can be cancelled.
- **Tabs and navigation** — independent history, view, and scroll position per
  tab; Places, Tags, Recent, Trash, network, and system mounts in the sidebar.
- **Real file operations** — copy/cut/paste with conflict handling, validated
  rename, duplicate, Trash and restore, drag and drop, and an Organise planner
  that previews its move plan before applying it.
- **Preview panel** — images (including animated GIF/APNG/WebP), video clips,
  audio waveforms, font specimens, PDFs, and text, all generated off the UI
  thread. See [Preview panel](docs/preview-panel.md).
- **Archives** — create and extract ZIP, TAR, and TAR.GZ, refusing paths that
  escape the destination.
- **Tags and colours** — keyed to stable file identity where the filesystem
  provides it, with a path fallback.
- **Commands and workflow automation** — an argv-only command library plus a
  visual Workflow Studio for dependency graphs, parallel branches, and live
  status. See [Automation](docs/automation.md).
- **Themes** — Delve Dark, Light, and Ember built in; custom themes are JSON
  plus optional CSS, validated and reloaded live. See
  [Theme format](docs/theme-format.md).
- **Optional LocalSend transfers**, and **no telemetry, analytics, or runtime
  downloads.**

## Install

Delve ships as a `.deb`, a Flatpak bundle, and a portable tarball. RPM and Arch
packages are built from the tarball. Pick the artifact for your distribution in
the support matrix, then follow the commands in the install guide.

| You are on | Use |
| --- | --- |
| Debian 13, Ubuntu 24.04+, Mint 22+, Pop!_OS, Kali | `.deb` |
| Fedora 40+, RHEL 10+, CentOS Stream 10, openSUSE Leap 16 / Tumbleweed | `.rpm` |
| Arch, Manjaro, EndeavourOS | `.pkg.tar.zst` or the AUR |
| Debian 12, Ubuntu 22.04, RHEL 9, NixOS, anything unlisted | Flatpak |
| A distro with GTK 4.10+ and glibc 2.39+ and no package format | Tarball |
| No package or Flatpak available | Source build |

Download commands, checksum verification, per-user and system-wide installs, and
removal are in **[Install on Linux](docs/install-linux.md)**. The
**[distribution matrix](docs/supported-distributions.md)** says which artifact
your system needs; building yourself starts at
[Build from source](docs/install-linux.md#install-from-source).

## Documentation

| Guide | What it covers |
| --- | --- |
| [Documentation index](docs/README.md) | The full documentation map. |
| [User guide](docs/user-guide.md) | Every view, operation, setting, and shortcut. |
| [Install on Linux](docs/install-linux.md) | Tarball, packages, Flatpak, source, removal. |
| [Supported distributions](docs/supported-distributions.md) | Tiers, requirements, matrix. |
| [Preview panel](docs/preview-panel.md) | What is previewed and how it is cached. |
| [Commands & automation](docs/automation.md) | Command library and Workflow Studio. |
| [Theme format](docs/theme-format.md) | Tokens, CSS, validation, live reload. |
| [Build and release](docs/build-and-release.md) | Packaging, publishing, checklist. |
| [Support](docs/support.md) | Diagnostics, logs, recovery, report templates. |

## Requirements

Linux with glibc 2.39+, GTK 4.10+, and a Wayland or X11 desktop session.
Distributions with older GTK (Debian 12, Ubuntu 22.04, RHEL 9) or no FHS layout
(NixOS) should use the Flatpak bundle, which carries its own GTK.

## License

MIT for the source code and original artwork — see [LICENSE](LICENSE). The
bundled icon theme is derived from Adwaita under its own terms; see
[assets/icons/README.md](assets/icons/README.md).
