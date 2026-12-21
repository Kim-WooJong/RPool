# RPool

RPool combines cloud accounts, NAS storage and local disks into one encrypted drive without a central server. Browse files in the desktop app, mount a drive or use the CLI on Windows, macOS and Linux.

[Download RPool](https://github.com/Kim-WooJong/RPool/releases/latest) · [Storage setup](docs/PROVIDER_SETUP.md) · [Release notes](https://github.com/Kim-WooJong/RPool/releases) · [MIT license](LICENSE)

## Get started

1. Install [rclone](https://rclone.org/downloads/). Download the archive for your system, verify it against `SHA256SUMS.txt` and extract the complete folder. [Automatic updates](docs/UPDATES.md) are optional.
2. Open `rpool-gui`, connect your storage using rclone `crypt` remotes and create a pool. In **File Explorer**, browse without mounting a drive or [link one file from multiple folders](docs/FILE_LINKS.md).
3. Use `rpool --help` for commands or `rpool assistant capabilities` for machine-readable output. No AI service is required.

Optional parity cannot replace a backup. Keep independent copies of your files, settings and keys. On macOS and Linux, you can [schedule local backups and rehearse a restore](docs/RESTIC_ASSURANCE.md) with a separately installed restic executable.
