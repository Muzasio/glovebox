# glovebox

**Handle untrusted links without touching them: a throwaway browser, locked in a sandbox and deleted when you close it.**

![Status](https://img.shields.io/badge/status-beta-yellow)
![Rust](https://img.shields.io/badge/rust-2024%20edition-orange)
![Platform](https://img.shields.io/badge/platform-Linux-lightgrey)
![Sandbox](https://img.shields.io/badge/sandbox-gVisor%20%7C%20Firecracker-2f7d5b)
![License](https://img.shields.io/badge/license-MIT-green)

![glovebox window and doctor check](docs/images/glovebox.png)

## What is glovebox?

Opening a phishing link in your normal browser puts your logins, files and home network at risk.
glovebox opens it in a **fresh browser inside an isolated box** instead. The box cannot see your files or your network, and is deleted when you close it.

| Mode | Isolation | Needs |
|---|---|---|
| **A** | Rootless podman container on **gVisor** (a user-space kernel) | podman, user namespaces |
| **B** | A **Firecracker microVM** inside that box: its own Linux kernel | Mode A + KVM |

Browsers: **Tor Browser**, **Mullvad Browser**, **LibreWolf**.

## Features

- **One window**: pick a browser and a mode; **Stop all** removes every box.
- **No access to your system**: no home folder, no devices, read-only image, all capabilities dropped, `no-new-privileges`.
- **Network lockdown**: your LAN, the host, localhost, CGNAT and multicast are blocked; only the internet is reachable.
- **Nothing leaks out**: clipboard, file transfer, printing, sound, mic, webcam and notifications are off.
- **Throwaway**: fresh profile every time, home folder in RAM, box deleted on close, leftover check on every start.
- **Limits**: memory, process count and an auto-stop timer.
- **Encrypted settings**: stored with `systemd-creds` (host key + TPM when present), never as plain text.
- **Doctor and setup**: `doctor` shows what is missing and the fix; `setup` installs it after asking.

## How it works

```mermaid
flowchart LR
    U[You click a browser] --> G[glovebox]
    G --> P[Rootless podman]
    P --> A[Mode A: gVisor box]
    P --> B[Mode B: Firecracker microVM]
    A --> W[Browser]
    B --> W
    W -- xpra, private socket --> D[Window on your desktop]
    W -- internet only --> N((Internet))
    W -. LAN / host blocked .-x L[Your network]
```

## Quick start

**Requirements:** Linux with systemd 256+, rootless podman, user namespaces, cgroups v2, a Wayland or X11 desktop, Rust 1.85+ (2024 edition) to build. Mode B also needs `/dev/kvm`.

**1. System packages**

| Distro | Command |
|---|---|
| Arch | `sudo pacman -S --needed podman shadow xpra passt zstd gtk4 rust` |
| Debian / Ubuntu / Kali | `sudo apt update && sudo apt install extrepo && sudo extrepo enable xpra && sudo apt update`<br>`sudo apt install podman uidmap passt zstd xpra libgtk-4-dev cargo` |
| Fedora | `sudo dnf install podman shadow-utils passt zstd gtk4-devel cargo`, plus xpra 6 from the xpra.org repo |
| openSUSE | `sudo zypper install podman shadow xpra passt zstd gtk4-devel cargo` |

xpra must be version 6 or newer. If your distro's `cargo` is older than 1.85, install Rust with rustup.

**2. Build and add the command**

```sh
git clone https://github.com/Muzasio/glovebox.git
cd glovebox
cargo build --release
./target/release/glovebox install       # adds ~/.local/bin/glovebox, the icon and an app-menu entry
```

**3. First run**

```sh
glovebox doctor    # what is ready, what is missing, how to fix it
glovebox setup     # downloads gVisor (sha512 checked), builds the browser image; asks before each step
glovebox gui       # or open "Glovebox" from the app menu
```

From the terminal: `glovebox start tor --mode b`, `glovebox status`, `glovebox stop`.

**Remove it**

```sh
glovebox stop
glovebox uninstall                  # removes the command, icon and menu entry
podman rmi localhost/glovebox:latest # the browser image
rm -rf ~/.local/share/glovebox ~/.config/glovebox
```

## Settings

Show: `glovebox config` · Change: `glovebox config set <key> <value>` · Reset: `glovebox config reset`
One run only: `GLOVEBOX_MEMORY=2G` or `--memory 2G`.

| Setting | Default | Meaning |
|---|---|---|
| `browser` | `tor` | Browser for `start` without a name: `tor`, `mullvad` or `librewolf` |
| `mode` | `a` | `a` = gVisor box, `b` = Firecracker microVM |
| `memory` | `4G` | Memory limit for the whole box (512M to 64G) |
| `tasks` | `1024` | Process and thread limit (64 to 65536) |
| `timeout` | `7200` | Seconds until the box stops by itself (60 to 86400) |
| `home` | `1G` | RAM size of the browser's home folder (64M to 16G) |

## Threat model

| Protects against | Does not protect against |
|---|---|
| A malicious page or exploit reaching your files, home folder or devices | You typing passwords or personal data into the sandboxed browser |
| A page scanning or attacking your LAN, router or local services | A website tracking what you do inside the browser |
| Leftovers: cookies, cache or downloads staying after you close it | Bugs in gVisor, Firecracker or the Linux kernel itself |
| A page reading or writing your clipboard | A compromised host: the sandbox trusts the system it runs on |
| A page using your mic, webcam or sound | Your IP address being seen (use Tor Browser for that) |

A sandbox lowers the risk, it does not remove it. Do not log in to real accounts inside the box.

## Known limits

- No GPU and no audio in the box, so video-heavy sites are slow.
- Downloads cannot leave the box; files are deleted with it.
- Fedora: `setup` does not add the xpra.org repo yet.
- Ubuntu 24.04 has systemd 255, which is too old for encrypted settings.

## Troubleshooting

| Problem | Fix |
|---|---|
| `doctor` shows `[MISS]` | Run `glovebox setup`, or the fix command `doctor` prints |
| `xpra ... is too old (need 6 or newer)` | Install xpra 6 from xpra.org (Debian family: `extrepo enable xpra`) |
| `browser image ... older than this program` | Run `glovebox setup` to rebuild it |
| `rootless podman needs a normal user` | Run it as your normal user, not root |
| Mode B: `KVM` not usable | Turn on virtualization in the BIOS and add your user to the `kvm` group |
| `glovebox: command not found` | Add `~/.local/bin` to your `PATH` |

## Status

- **Tested**: Mode A with all 3 browsers; Mode B with LibreWolf; LAN and clipboard blocked; nothing left after closing; the GUI. On Arch Linux (KDE Plasma, Wayland), plus `setup` on Kali in a container.
- **Not tested yet**: Mode B with Tor Browser and Mullvad; Fedora, openSUSE and Ubuntu hosts; X11 desktops.
- **Planned**: Fedora xpra repo in `setup`.

## License

[MIT](LICENSE)
