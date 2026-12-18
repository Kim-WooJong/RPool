# RPool

**One encrypted drive across multiple storage accounts, without a central server.** RPool splits files across your rclone `crypt` remotes and can add Reed–Solomon parity to recover missing pieces. Use the desktop app or the CLI on Windows, macOS and Linux.

[Download the latest release](https://github.com/Kim-WooJong/RPool/releases/latest) · [Quick start](docs/USAGE.md#quick-start) · [Desktop guide](docs/GUI_WORKFLOWS.md) · [Release notes](CHANGELOG.md)

## What you can do

- **Browse without mounting.** Open a workspace in File Explorer to copy, move or review files and open verified document copies. A drive letter or OS mount is optional.
- **Mount a shared drive.** Work from several PCs, browse versions and restore deleted files. Check uploads, publication and incoming changes separately.
- **Monitor live performance.** Compare drive reads with network traffic and cache use. Optional smart read adapts prefetch and selects among verified alternatives.
- **[Organize a folder](docs/ON_DEMAND_ORGANIZE.md) without moving files.** Review suggestions by type, project or year. Apply shared labels to selected versions only.
- **Protect and move data.** Keep verified offline copies, back up a folder, rehearse a restore and plan a disk replacement.
- **[Inspect local restic backups](docs/RESTIC.md).** List snapshots and check data using external restic 0.20.0. Preview incremental backups on macOS and Linux. No restic writes or uploads.

## Get started

1. Download the archive for your OS. Check it against `SHA256SUMS.txt`, extract both executables and install [rclone](https://rclone.org/downloads/) on your `PATH`.
2. Open `rpool-gui` or run `rpool`. [Connect storage](docs/PROVIDER_SETUP.md), create a `crypt` remote for each location and combine them into a pool. Start with disposable files.
3. Choose **File Explorer → Open workspace…** or use **Drive** for an OS mount. Keep a persistent local workspace on each PC. Close one view before opening the same pool in the other.

For a mounted drive, install **WinFsp** on Windows or **FUSE** on Linux. On macOS, try **Drive → Browse once with macFUSE (read-only)** without changing the saved profile. Check driver detection with `rpool doctor --native-only`. [Mount setup and troubleshooting](docs/MOUNT.md)

To try the CLI with an existing pool named `archive`, no mount is needed:

```sh
rpool put sample.txt --pool archive
rpool get sample.txt.rpool.json restored.txt
rpool --help
```

## Before using important files

- **macOS:** A failed metadata copy on writable macFUSE in older releases can sync an empty revision. Since 2.28.0 RPool refuses that mount instead of switching backends. To add files, use an unmounted, writable primary workspace in **File Explorer**. [Details and recovery](docs/MOUNT.md#macos-copy-warning).
- Keep independent backups of your data, manifests, pool configuration and encryption keys. Parity is not a backup.
- A local save or an empty upload queue does **not** prove that another PC has received the file. Check synchronization before switching clients, and upgrade shared PCs together.
- Offline copies are **plaintext**. Shared labels do not pin versions. Keep the original storage until migration and recovery have been verified.

[Detailed usage and builds](docs/USAGE.md) · [Folder backups](docs/PC_FOLDER_BACKUP.md) · [Offline files](docs/OFFLINE.md) · [Disk changes](docs/DISK_CHANGE.md) · [MIT license](LICENSE)
