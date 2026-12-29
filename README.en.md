<p align="center">
  <img src="assets/pudu.png" width="140" alt="Pudu mascot: a pixel art pudu deer">
</p>

<h1 align="center">Pudu</h1>

<p align="center"><a href="README.md">Español</a> · <b>English</b></p>

<p align="center">
  <a href="https://www.rust-lang.org/"><img alt="Rust" src="https://img.shields.io/badge/Rust-000000?style=for-the-badge&logo=rust&logoColor=white"></a>
  <a href="https://www.gpui.rs/"><img alt="GPUI" src="https://img.shields.io/badge/GPUI-e28743?style=for-the-badge"></a>
  <a href="https://tokio.rs/"><img alt="Tokio" src="https://img.shields.io/badge/Tokio-463103?style=for-the-badge"></a>
  <a href="https://github.com/Eugeny/russh"><img alt="russh" src="https://img.shields.io/badge/SSH-russh-2f6f5e?style=for-the-badge"></a>
  <a href="https://github.com/Devolutions/IronRDP"><img alt="IronRDP" src="https://img.shields.io/badge/RDP-IronRDP-35618f?style=for-the-badge"></a>
  <a href="https://github.com/HsuJv/vnc-rs"><img alt="vnc-rs" src="https://img.shields.io/badge/VNC-vnc--rs-7a4b8c?style=for-the-badge"></a>
  <a href="https://sqlite.org/"><img alt="SQLite" src="https://img.shields.io/badge/SQLite-003B57?style=for-the-badge&logo=sqlite&logoColor=white"></a>
</p>

<p align="center">
  <a href="https://github.com/sponsors/athomo001"><img alt="Sponsor" src="https://img.shields.io/badge/Sponsor-db2777?style=for-the-badge&logo=githubsponsors&logoColor=white"></a>
</p>


One program to reach your servers: SSH terminal, remote desktop, files and databases. Written in Rust with [GPUI](https://www.gpui.rs/). Local, no account, no telemetry: hosts and secrets are stored encrypted on your machine.

> **Work in progress.** Tried by hand only on Windows 11. Check [the status](#status) before trusting it with anything important. The user interface is currently in Spanish only.

![Hosts organized in folders by group](docs/img/hosts.png)

## Features

| | |
|---|---|
| **Terminal** | SSH with host key verification, password, private key and jump hosts (ProxyJump). Local terminal. Monitor, processes, Docker, port forwarding, history, snippets and notes in a side panel. |
| **Tunnels** | Saved local, remote and SOCKS5 tunnels, switched on without opening a terminal, with automatic reconnection. |
| **Remote desktop** | RDP and VNC inside the window, with keyboard, mouse and **shared text clipboard**. |
| **Files** | Two panes: SFTP, SCP, FTP/FTPS, WebDAV and this computer, with `sudo` when you need it. |
| **Databases** | PostgreSQL, MySQL/MariaDB, SQL Server and SQLite, read-only until you turn writing on. |
| **Security** | Encrypted vaults (Argon2id + XChaCha20-Poly1305), manual and idle lock. |

### Groups as folders

![An open group showing its machines](docs/img/grupos.png)

- A group with several machines shows as a single thumbnail. Opening it brings them to the center; click outside or press `Esc` to close.
- A group with a single machine shows the machine itself.
- Prefer everything in view? Switch to **Secciones** (sections), next to the search box. The choice is remembered.
- Drag a machine onto a group to move it there.
- Type a new name in "Grupo" while creating or editing a host and the group is created.
- "CDC", "cdc" and "Cdc" are the same group; accents don't count either.

### Two-pane file transfer

![Copying as administrator between two panes](docs/img/archivos.png)

- Drag from one pane to the other (or from Windows Explorer). Whole folders, a queue with progress and cancel.
- **As administrator** ("Como administrador") reopens the pane with `sudo`, without `chmod`-ing anything. New files take the owner of their folder.
- Falls back to SCP when the server has no SFTP (routers, Dropbear).
- Never overwrites.

### Terminal and hosts

| Edit without losing sight of your hosts | Terminal with monitor |
|---|---|
| ![Side editing panel](docs/img/editar.png) | ![Local terminal and monitor](docs/img/monitor.png) |

## Install (x86_64)

Everything is on [**Releases**](https://github.com/athomo001/pudu/releases).

| System | File |
|---|---|
| Windows | `.msi` (installer) or `.exe` (portable) |
| Debian, Ubuntu 22.04 or later | `sudo apt install ./pudu-<version>-amd64.deb` |
| Fedora and derivatives | `sudo dnf install ./pudu-<version>-x86_64.rpm` |
| Any Linux | `chmod +x pudu-<version>-x86_64.AppImage` and run it |

Linux needs Vulkan. Nothing is signed yet: Windows SmartScreen will warn you.

Pudu looks for new versions in Releases, downloads them, checks their SHA-256 and asks before installing. You can turn this off in **Settings** (**Ajustes**).

## Usage

1. Create a vault (with a master password, or with a key kept by Windows).
2. Add a host ("Nuevo host") or import the ones you already have.
3. Double-click or connect. For one-off sessions, quick connect accepts `user@host`, `rdp://user@host` and `vnc://host`.

**Terminal:** selected text is copied when you release the mouse. Copy `Ctrl+Shift+C`, paste with right-click, `Ctrl+V`, `Ctrl+Shift+V` or `Shift+Insert`.

**RDP and VNC clipboard:** what you copy here reaches the remote when you use its tab, and what you copy there reaches your computer. Text only. Keep in mind that the remote machine can read it.

**Sudo:** a password that worked is remembered in memory, per host, until you lock or close Pudu. It is never written to disk.

### Importing connections

JSON, CSV and `~/.ssh/config` imports show a preview before saving.

- CSV with headers (`,`, `;` or tab): `name,host,port,username,password,protocol,notes`. Only `host` (or `url`) is required.
- JSON: a list of objects with those fields, or an object with `connections` or `hosts`.
- Folders, tags and snippets are not imported; the preview says what was skipped. Encrypted backups cannot be opened.

## Status

| Area | Status |
|---|---|
| SSH, terminal, vaults, hosts, import | Works on Windows |
| RDP, VNC, FTP/FTPS, WebDAV, SCP, databases, port forwarding | Tested against containerised servers (not against Windows Server or macOS) |
| RDP | No audio, drives or Kerberos; text-only clipboard; resolution selectable in the tab (changing it reconnects) |
| VNC | VNC password or no authentication; no VeNCrypt (use an SSH jump). Accented characters may arrive garbled in the clipboard, depending on the server |
| SQL Server read-only | Not enforced by the server: Pudu only allows `SELECT`/`WITH`. Use a read-only user |
| Files | Overwrites after asking; an interrupted copy continues with **Reintentar** (WebDAV uploads start over; server-to-server downloads again); `chmod` one item at a time; up to 3 copies at once. `sudo` tested on Alpine only |
| Remote monitor, Docker and processes | Not tested against a real server |
| Split views | Up to 4 panes, all side by side or all stacked |
| Persistent sessions | Need `tmux` on the (Linux) host; scrollback then goes through its shortcuts |
| Distro icons | Initials and colour per system, no logos; detected on connect |
| Sync | Through a shared folder (OneDrive, Dropbox…), no merging: if two machines save at once, the folder service decides |
| Linux | Builds and packages (x86_64); the window has not been tried |
| macOS | Not built or tested |

## Building

Requires Rust (version pinned in `rust-toolchain.toml`).

```sh
cargo run --release -p pudu
cargo test
```

Tests against real servers (SSH, FTP, WebDAV, VNC, RDP and databases) need Docker:

```sh
docker compose -f crates/pudu-core/tests/servers/compose.yml up -d --build
cargo test -p pudu-core --test servers -- --ignored
docker compose -f crates/pudu-core/tests/servers/compose.yml down -v
```

For the MSI, with [WiX 3](https://github.com/wixtoolset/wix3/releases) installed: `pwsh installer/build-msi.ps1`.

`PUDU_DATA_DIR` changes the data folder (handy for testing).

For the Linux packages (on Ubuntu 22.04): `sudo sh installer/linux-deps.sh`, then `sh installer/build-linux.sh`.

### Versions

Every code push to `main` publishes a version on its own, adding 1 to the last number. Documentation-only changes (`.md`, `docs/`) publish nothing. To jump a major or minor version, write it in `crates/pudu/Cargo.toml`.

## Provisional decisions

- Argon2id with 64 MiB and 3 iterations; each vault has its own random key.
- Accepted host keys are stored inside the vault.
- Passwordless mode requires an OS credential store: there is no file fallback.
- Passwords typed into the UI are not guaranteed to be wiped from memory.

## Support the project

Pudu is fully functional without paying. If it helps you, you can support its development:

<p>
  <a href="https://github.com/sponsors/athomo001"><img alt="Sponsor" src="https://img.shields.io/badge/Sponsor-db2777?style=for-the-badge&logo=githubsponsors&logoColor=white"></a>
</p>

## License

No license yet: all rights reserved.
