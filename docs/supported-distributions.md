# Supported Linux distributions

This page states exactly what Delve supports, which distributions the release
artifacts are built and tested on, and what to do when your distribution is not
listed. It is the authoritative reference for release and support decisions.

Delve is a single GTK4 desktop application. It does not depend on GNOME, KDE,
Hyprland, DMS, a specific icon theme, terminal, fonts, or desktop-shell CSS. It
needs a normal XDG desktop session and a display server that GTK4 supports
(Wayland or X11). Distribution support therefore reduces to three questions:

1. Is GTK 4.10 or newer available?
2. Is the C library (glibc) at least as new as the one the binary was built
   against?
3. Is there a supported way to install it (native package, Flatpak, tarball, or
   a source build)?

## Absolute requirements

| Requirement | Minimum | Notes |
| --- | --- | --- |
| Architecture | `x86_64` or `aarch64` | Release artifacts are built only for these. Other architectures need a source build. |
| C library | glibc 2.39 (official Linux artifacts) | The Flatpak bundle and source builds are not bound to this. |
| GTK | 4.10 | The `gtk4` crate is compiled with only the `v4_10` feature, so the binary never requires a newer GTK at runtime. |
| Display | Wayland or X11 | Whichever GTK4 supports on the distribution. Headless servers are not supported. |
| Desktop | Any XDG-compliant session | A desktop environment is not required, only an XDG data directory and, optionally, a portal. |

The official `.deb`, tarball, and Flatpak bundle are built in CI on **Ubuntu
24.04 LTS**, which provides glibc 2.39 and GTK 4.14. The `.rpm` and
`.pkg.tar.zst` are not attached to GitHub releases; build them from the release
tarball with `scripts/package-native.sh` on a host with `rpmbuild` or
`makepkg`. A build produced locally inherits the glibc
and GTK of the machine that built it; see
[Reproducibility](build-and-release.md#reproducibility-and-offline-builds).

The **Flatpak** bundle is built against `org.gnome.Platform` and carries its own
GTK, so its only requirements are Flatpak support and a glibc newer than the
runtime's own baseline. It is the recommended option for distributions whose
system GTK is too old or whose package layout is unusual (for example NixOS).

## Support tiers

- **Tier 1 — release-verified.** The distribution is used to build or test a
  release artifact. Native packages are expected to work and are covered by the
  release checklist.
- **Tier 2 — expected to work.** The distribution meets every requirement and
  uses the same package format and library names as a Tier 1 distribution, but
  is not individually tested for each release. Use the matching native package
  or Flatpak.
- **Tier 3 — Flatpak or source only.** Delve runs, but the native artifact or
  the system GTK version does not fit. Use Flatpak or build from source.
- **Unsupported.** A hard requirement is missing; Delve will not run or will not
  be supported.

## Distribution matrix

GTK versions are the ones shipped in each distribution's current stable
release. Check yours with `pkg-config --modversion gtk4` when the development
package is installed, or from **Settings → Advanced → Copy diagnostics** at
runtime.

### Debian family

| Distribution | Release | GTK | Tier | Recommended install |
| --- | --- | --- | --- | --- |
| Debian | 13 "trixie" | 4.18 | **1** | `.deb` (built on trixie and in CI) |
| Debian | testing / unstable | 4.18+ | **2** | `.deb` or Flatpak |
| Ubuntu | 24.04 LTS "noble" | 4.14 | **1** | `.deb` |
| Ubuntu | 25.04, 25.10 | 4.18, 4.20 | **2** | `.deb` |
| Ubuntu | 26.04 LTS and newer | 4.20+ | **2** | `.deb` |
| Ubuntu | 22.04 LTS "jammy" | 4.6 | Unsupported | — (GTK too old) |
| Linux Mint | 22.x | 4.14 | **2** | `.deb` |
| Linux Mint | 21.x | 4.6 | Unsupported | — |
| Pop!_OS | 24.04 | 4.14 | **2** | `.deb` |
| elementary OS | 8 | 4.14 | **2** | `.deb` |
| Zorin OS | 18 | 4.14 | **2** | `.deb` |
| Zorin OS | 17 | 4.6 | Unsupported | — |
| Kali Linux | rolling | 4.18 | **2** | `.deb` |
| Debian | 12 "bookworm" | 4.8 | Unsupported | — (GTK too old; Flatpak works) |

> Debian 12 and Ubuntu 22.04 are close to the requirement but ship GTK older
> than 4.10. On those systems the native binary will fail at startup with a GTK
> symbol or version error. Use the Flatpak bundle instead; it carries its own
> newer GTK from `org.gnome.Platform`.

GitHub releases attach the `.deb`, tarball, Flatpak bundle, and checksums. Where
these tables list `.rpm` or `.pkg.tar.zst`, build that package from the release
tarball with `scripts/package-native.sh`, or use the Flatpak bundle.

### Fedora and RHEL family

| Distribution | Release | GTK | Tier | Recommended install |
| --- | --- | --- | --- | --- |
| Fedora | 43 | 4.20 | **2** | `.rpm` or Flatpak |
| Fedora | 41, 42 | 4.16, 4.18 | **2** | `.rpm` or Flatpak |
| Fedora | 40 and older | 4.14 | **2** for 40, Flatpak for EOL releases | `.rpm` / Flatpak |
| RHEL | 10 | 4.16 | **2** | `.rpm` or Flatpak |
| CentOS Stream | 10 | 4.16 | **2** | `.rpm` |
| AlmaLinux / Rocky Linux | 10 | 4.16 | **2** | `.rpm` |
| RHEL / AlmaLinux / Rocky | 9 | 4.6 | Unsupported | — (GTK too old; Flatpak works) |

### Arch family

| Distribution | Release | GTK | Tier | Recommended install |
| --- | --- | --- | --- | --- |
| Arch Linux | rolling | latest | **2** | `.pkg.tar.zst`, AUR, or Flatpak |
| Manjaro | rolling | latest | **2** | `.pkg.tar.zst` or Flatpak |
| EndeavourOS | rolling | latest | **2** | `.pkg.tar.zst` or Flatpak |

### openSUSE

| Distribution | Release | GTK | Tier | Recommended install |
| --- | --- | --- | --- | --- |
| openSUSE Tumbleweed | rolling | latest | **2** | `.rpm` or Flatpak |
| openSUSE Leap | 16.0 | 4.18 | **2** | `.rpm` or Flatpak |
| openSUSE Leap | 15.6 | 4.12 | **2** | Flatpak or source build |

### Other distributions

| Distribution | Tier | Recommended install | Notes |
| --- | --- | --- | --- |
| Gentoo | **3** | Source build or Flatpak | GTK 4.10+ is available; no native artifact. |
| Void Linux (glibc) | **3** | Flatpak or source build | GTK 4.10+ is available from the repositories. |
| Alpine Linux | **3** | Source build | musl-based: the glibc release artifacts do not run. GTK 4.10+ is in `community`. |
| NixOS | **3** | Flatpak | No FHS layout; the tarball installer is not usable. Use Flatpak. |
| Guix System | **3** | Flatpak or source build | Same FHS limitation as NixOS. |
| Clear Linux, Solus, PCLinuxOS | **3** | Flatpak | Not individually verified. |
| Deepin, UOS | **3** | Flatpak | Not verified; do not assume native package compatibility. |
| WSL2 with WSLg | **3** | Flatpak or source build | GTK works through WSLg. No audio/video preview support is claimed. |

Anything not in the tables above is **unsupported** until it is verified against
the requirements. Support is about the combination of GTK, glibc, and package
format, not about the desktop shell.

## What "supported" means in practice

A Tier 1 or Tier 2 installation is supported when:

- Delve starts, shows a window, and renders its bundled icons.
- The desktop entry appears in the application menu after installing the native
  package or the Flatpak.
- File operations respect the permissions of the user who launched it.
- The application reads and writes its XDG configuration, data, and cache
  directories.

Support does **not** cover:

- Running without an XDG session (for example on a headless server).
- Desktop environments that disable portals and do not grant filesystem access
  to the application.
- Distributions where GTK 4.10+ is only available from third-party
  repositories, unless that is the distribution's own documented setup.
- Architectures other than `x86_64` and `aarch64` beyond a source build.
- Preview codecs. Video and audio previews need `ffmpeg`/`ffprobe`, and PDF
  previews need poppler (`pdftoppm`) or `mutool`; without them the file keeps
  its normal icon. A missing optional decoder is not a distribution problem.

## Choosing an install method

| If you are on… | Use |
| --- | --- |
| Debian 13, Ubuntu 24.04+, Mint 22+, Pop!_OS, Kali | `delve_<version>_<arch>.deb` |
| Fedora 40+, RHEL 10+, CentOS Stream 10, openSUSE Leap 16/Tumbleweed | `delve-<version>-1.<arch>.rpm` |
| Arch, Manjaro, EndeavourOS | `delve-<version>-1-<arch>.pkg.tar.zst` or the AUR |
| Any distribution with GTK 4.10+ and glibc 2.39+ | Release tarball |
| Debian 12, Ubuntu 22.04, RHEL 9, NixOS, or an unlisted distribution | Flatpak |
| No package format or Flatpak available | Build from source |

See [Install Delve on Linux](install-linux.md) for commands and
[Flatpak](install-linux.md#flatpak) for the bundle.

## Flatpak and distribution independence

The Flatpak bundle is the only artifact that does not care about the host GTK or
glibc. It is built against the current `org.gnome.Platform` runtime and runs on
any distribution with a working Flatpak installation, including otherwise
unsupported systems such as Debian 12, Ubuntu 22.04, RHEL 9, and NixOS. Sandbox
permissions are declared in the manifest; see
[Flatpak packaging](../packaging/flatpak/README.md).

Flatpak availability differs by distribution:

| Distribution | Flatpak | Notes |
| --- | --- | --- |
| Debian, Ubuntu, Mint, Pop!_OS, Kali | Yes | `sudo apt install flatpak` |
| Fedora, RHEL, CentOS Stream | Yes | `sudo dnf install flatpak` |
| Arch, Manjaro | Yes | `sudo pacman -S flatpak` |
| openSUSE | Yes | `sudo zypper install flatpak` |
| Alpine | Yes | `sudo apk add flatpak`; needs a Flatpak remote and a compatible kernel setup. |
| NixOS | Yes | `services.flatpak.enable = true;` |

## How this list is maintained

Update this page when:

- A distribution's stable GTK version crosses 4.10.
- A distribution release reaches end of life and is replaced.
- A new architecture or artifact is added.
- A support tier changes after a release test.

The build matrix in `.github/workflows/release.yml` is the executable source of
truth for what CI actually builds. If this page and the workflow disagree, fix
the page, then the workflow, in the same pull request.
