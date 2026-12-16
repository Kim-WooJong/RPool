# RPool

**One encrypted drive across multiple storage accounts, without a central server.** RPool splits files across your rclone `crypt` remotes and can add Reed–Solomon parity to recover missing pieces. Use the desktop app or the CLI on Windows, macOS and Linux.

[Download the latest release](https://github.com/Kim-WooJong/RPool/releases/latest) · [Quick start](https://github.com/Kim-WooJong/RPool/blob/v2.27.0/docs/USAGE.md#quick-start) · [Desktop guide](https://github.com/Kim-WooJong/RPool/blob/v2.27.0/docs/GUI_WORKFLOWS.md) · [Release notes](https://github.com/Kim-WooJong/RPool/blob/v2.27.0/CHANGELOG.md)

## What you can do

- **Mount a shared drive.** Work from several PCs, browse versions and restore deleted files. Check uploads, publication and incoming changes separately.
- **Monitor live performance.** Compare drive reads with network traffic and cache use. Optional smart read adapts prefetch and selects among verified alternatives.
- **Organize files without duplicating them.** Add shared labels and favorites to published versions, or prepare a verified offline copy.
- **Protect and move data.** Back up a folder, verify a snapshot, rehearse a restore and compare data movement before replacing a disk.

## Get started

1. Download the archive for your OS. Check it against `SHA256SUMS.txt`, extract both executables and install [rclone](https://rclone.org/downloads/) on your `PATH`.
2. Open `rpool-gui` or run `rpool`. [Connect storage](https://github.com/Kim-WooJong/RPool/blob/v2.27.0/docs/PROVIDER_SETUP.md), create a `crypt` remote for each location and combine them into a pool. Start with disposable files.
3. Choose **Drive**. Select a persistent workspace and an unused mount point for each connection. Each PC needs its own workspace.

For a mounted drive, install **WinFsp** on Windows or **FUSE** on Linux. On macOS, use **macFUSE** for the native drive or the built-in NFS client through rclone. [Mount setup and troubleshooting](https://github.com/Kim-WooJong/RPool/blob/v2.27.0/docs/MOUNT.md)

To try the CLI with an existing pool named `archive`, no mount is needed:

```sh
rpool put sample.txt --pool archive
rpool get sample.txt.rpool.json restored.txt
rpool --help
```

## Before using important files

- Keep independent backups of your data, manifests, pool configuration and encryption keys. Parity is not a backup.
- A local save or an empty upload queue does **not** prove that another PC has received the file. Check synchronization before switching clients, and upgrade shared PCs together.
- Offline copies are **plaintext**. Shared labels do not pin versions. Keep the original storage until migration and recovery have been verified.

[Detailed usage and builds](https://github.com/Kim-WooJong/RPool/blob/v2.27.0/docs/USAGE.md) · [Folder backups](https://github.com/Kim-WooJong/RPool/blob/v2.27.0/docs/PC_FOLDER_BACKUP.md) · [Offline files](https://github.com/Kim-WooJong/RPool/blob/v2.27.0/docs/OFFLINE.md) · [Disk changes](https://github.com/Kim-WooJong/RPool/blob/v2.27.0/docs/DISK_CHANGE.md) · [MIT license](https://github.com/Kim-WooJong/RPool/blob/v2.27.0/LICENSE)
