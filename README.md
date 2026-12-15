# RPool v2.26.0-rc.1

**Development prerelease.** Use a disposable pool and the same RC on every test PC. [v2.25.1](https://github.com/Kim-WooJong/RPool/releases/tag/v2.25.1) remains the stable release. This RC adds a [task-oriented GUI](docs/GUI_WORKFLOWS.md), independent manual mount sessions, reception and publication diagnostics, shared collections, offline copies and disk-change planning. Offline copies are plaintext. [Resumable backup](docs/PC_FOLDER_BACKUP.md) is opt-in for qualified pinned SFTP destinations on macOS and Linux only; it is not a qualification of any particular provider. See the [RC release notes](https://github.com/Kim-WooJong/RPool/releases/tag/v2.26.0-rc.1).

**RPool v2.25.1** avoids false WebDAV read conflicts when the exact local bytes already read are published under a new ID. It distinguishes genuinely changed revisions from storage failures and does not automatically reopen a changed file through rclone/NFS. See [WebDAV revision reads](docs/MOUNT.md#webdav-revision-reads).

**RPool v2.25.0** adds manual encrypted incremental PC folder backups, the File Explorer, and explicit shared-drive conflict resolution. Upgrade all PCs sharing a drive together before using the new drive features. Keep experimental move lineage off in production. See the [release notes](https://github.com/Kim-WooJong/RPool/releases/tag/v2.25.0) and [mount guide](docs/MOUNT.md#upgrade-a-shared-pool-to-2250).

Choose **Drive → Mount at login** to connect selected pools automatically after desktop login. It is off by default and applies only to this PC. RPool keeps the saved mount location and access mode, and does not replace existing mounts. See [mount setup](docs/MOUNT.md#mount-selected-pools-at-login) and the [v2.24.0 release notes](CHANGELOG.md#2240--2026-12-01).

The automatic cleanup added in v2.23.1 still reclaims only verified local write-spool images after upload and metadata publication. Pending writes, open-reader images, and the separate read cache are preserved.

### Compatibility notes from v2.23.0

v2.23.0 repairs migration loss decisions and empty-archive relocation. Listing/probe failures, unavailable configuration and authentication/permission errors remain **Unknown**, regardless of whether the source remote is still in the target pool. Only confirmed absence, bad size or corruption counts as loss. Unconfirmed legacy `RemoteRemoved` losses are not re-recorded or accepted as lost; status remains incomplete and a fresh plan is required. Original data and immutable journal history are retained. Upgrade every PC that runs migrations before resuming them.

Validated uncoded empty archives retain their frozen layout when target shard size or parity policy changes. No new CLI flags, reset commands, schemas or experimental folder-adoption features are included. CLI and GUI share the repaired backend. Publication requires the exact commit to pass native Windows/Linux/macOS verification, including disposable local-crypt tests and Windows WinFsp mounted I/O. These gates are not a guarantee for every cloud provider, a macFUSE kernel qualification, an SMB signing/server repair or proof that every possible issue is fixed. Missing physical zero-byte extents are not silently recreated or borrowed outside a frozen contract. Older incomplete plans and previously accepted losses are not automatically rewritten; create fresh plans instead. See [release notes](CHANGELOG.md#2230--2026-11-26).

`rpool` is a Rust storage layer that stripes files across several
**explicitly supplied rclone `crypt` remotes**, optionally with
**Reed-Solomon erasure coding**, and mounts a pool as a read/write online drive
shared by several PCs. It has a CLI and a native GUI (eframe/egui).

```text
rpool CLI / GUI
   ↓
rclone crypt remotes (or RPool's own crypt-format encryption, per pool)
   ├─ Google Drive
   ├─ MEGA
   ├─ Box
   ├─ Koofr
   └─ ...
```

Every remote write goes through an rclone `crypt` remote with data encryption
enabled. Direct writes to plain provider, union or chunker remotes are rejected.
rpool does not use rclone `chunker`; it shards and adds parity itself.

Contents: [Build](#build) · [Quick start](#quick-start) ·
[Online drive](#online-drive) · [Pools](#pools) · [Archives](#archives-put-get-verify-status) ·
[Placement](#placement-and-provider-failure) · [Providers](#providers) ·
[Maintenance](#maintenance) · [Monitoring](#monitoring-mounted-pools) ·
[Portable configuration](#portable-configuration-and-crypt-secrets) ·
[GUI](#gui) · [CLI reference](#cli-reference) · [Limitations](#current-limitations) ·
[Development](#development)

## Build

```text
cargo build --release
```

The binary is `target/release/rpool`; put it in `PATH` together with `rclone`
(v1.64.0 or newer, v1.74.3 recommended). The GUI dependencies need Rust 1.95 or
later (egui 0.36).

On Windows the default `winfsp` feature builds the native WinFsp frontend; the
build machine needs the MSVC toolchain and WinFsp with its developer files
(import library under `lib\`). Without them, build with
`cargo build --release --no-default-features` (WebDAV only). The WinFsp DLL is
delay-loaded, so a PC without WinFsp still runs the binary: `--frontend auto`
uses WebDAV and `--frontend winfsp` reports that WinFsp must be installed.

On macOS install [macFUSE](https://macfuse.github.io/) for the native drive
(`--frontend auto` then uses it; without it, WebDAV over `rclone nfsmount`).
RPool tries macFUSE's kernel backend first, which needs the macFUSE kernel
extension allowed in System Settings › Privacy & Security (on Apple silicon
also reduced security in Startup Security Utility). The FSKit backend is used
only when the kernel backend fails and macFUSE's file system extension is
turned on under System Settings › General › Login Items & Extensions.

## Recommended rclone layout

Create one `crypt` remote per provider, for example `gdrive-crypt:`,
`mega-crypt:`, `box-crypt:`, `koofr-crypt:`. Each can point at its
provider-specific storage directory. Do not place rclone `chunker` between
rpool and these remotes. The GUI can connect providers and create crypt
remotes for you; see [Provider setup](docs/PROVIDER_SETUP.md).

## Quick start

```text
rpool pool set archive \
  --remote gdrive-crypt:rpool --remote mega-crypt:rpool \
  --remote box-crypt:rpool --remote koofr-crypt:rpool \
  --data-shards 6 --parity-shards 2 --placement free-ratio

rpool put large.iso --pool archive            # one archive
rpool get large.iso.rpool.json restored.iso   # restore it

rpool mount --pool archive --workspace ~/rpool/ws --mountpoint ~/rpool/mnt   # online drive
rpool                                          # GUI
```

## Incremental PC folder backup

Run `rpool backup --pool POOL --name NAME create ABSOLUTE_SOURCE`, then use `list` and `restore SNAPSHOT_ID --to ABSOLUTE_NEW_FOLDER` with the same pool and name. Unchanged file contents are reused; earlier snapshots retain deleted files independently of the shared drive's retention. Recovery needs the pool configuration and crypt keys. This is a manual CLI feature; nothing runs at install time. See the [backup guide](https://github.com/Kim-WooJong/RPool/blob/v2.25.0/docs/PC_FOLDER_BACKUP.md).

## Online drive

```text
rpool mount --pool P --workspace W --mountpoint M [--pool-worker NAME] [--frontend auto|dav|fuse|winfsp]
```

There is one drive mode: a virtual drive with automatic pool sync. The file
list comes from metadata replicated to every pool destination; bytes are
downloaded and verified on demand; writes go to a local spool and are uploaded
as verified archives in the background. Each PC uses its own workspace; no
coordinator or extra metadata service is needed. Concurrent edits keep the
original and both edited versions as named conflict copies. Close and `fsync`
are local durability points; cloud replication is asynchronous.

- Frontends: native FUSE (Linux; macOS with macFUSE, kernel backend first,
  FSKit when its extension is enabled) and WinFsp (Windows, not yet run on Windows) over
  RPool's filesystem core, or rclone mount over RPool's loopback WebDAV server
  (`dav`; on macOS via `rclone nfsmount`, used when macFUSE is missing).
- Without mounting: `--sync-only`, `--capacity-only`, `--recover-spool`,
  `--cleanup-cache`, `--apply-pool-changes` (after removing pool accounts),
  `--account-recovery-from` (copy into a new pool after losing an account),
  `--import-from REMOTE:PATH` (import files stored with plain rclone),
  `--manifest FILE` (add `put` archives to the drive).
- Local limits: `--cache-gib`, `--vfs-cache-gib`, `--cache-min-free-gib`,
  `--spool-gib`.
- Several pools can be mounted at once; a pool, workspace or mountpoint is used
  by one mount at a time.
- **Adding accounts needs only a normal mount.** When the pool only gained
  accounts (`pool set` with every old remote kept, native crypt unchanged),
  the next mount copies the drive metadata to the new accounts, verifies it,
  and then uses them for placement and metadata; file data stays where it is.
  An interrupted copy resumes on the next mount, and until it succeeds the
  mount uses the previous accounts. A new account holding another drive's
  metadata is refused. Removing accounts still needs `--apply-pool-changes`
  or a pool migration.
- An account that does not answer makes the mount fail with its name instead
  of hanging: the pre-mount migration check gives each account 45 s per call,
  drive metadata listings and reads 120 s.
- Every account keeps 1/64 of its space (at most 1 GiB) free for the drive
  metadata, which goes to every account; shards and capacity figures leave it
  out, so a full pool keeps syncing.
- **After a pool migration, mount as usual.** A workspace still on the drive
  generation a migration replaced is switched by its next mount (as
  `pool migrate adopt --workspace` does): the old workspace stays next to it
  as `.<name>.migration-backup-<epoch>`, writes that existed only on this PC
  are exported into its `recovered-writes/`, and a fresh workspace opens the
  migrated drive.
- **Workspace backups** left by such switches and by `--apply-pool-changes`
  (`.<name>.pool-backup-<epoch>`) are listed and deleted with
  `rpool drive backups list|remove --workspace W [--backup B] [--include-recovered]`
  or in Drive › Maintenance › Workspace backups. A backup holding exported
  local-only writes needs `--include-recovered`; one in use or still needed
  by an unfinished transition is kept.
- Stopping a mount by signal (SIGTERM/SIGINT/SIGHUP, or closing its Windows
  console) unmounts cleanly like the GUI's Stop. On Windows the mount's
  rclone ends with RPool even when RPool is killed; on macOS/Linux the next
  mount of the workspace stops an rclone a killed RPool left behind (only
  one proven to be that workspace's orphan).
- Ejecting the drive in Finder (or `umount`) stops the mount normally; local
  data and caches stay. A mount that ended abruptly (crash, killed process,
  reboot) needs no manual cleanup: the next mount reopens the workspace once
  nothing of the old mount is left, removes a disconnected volume it left
  (macFUSE, or a macOS NFS volume whose server is gone; never a live or
  unrelated volume) and recovers unsent saves from the cache.
- macFUSE mounts use `daemon_timeout=600`: macFUSE ejects a drive when one
  request stays unanswered past it (60 s by default), which one slow cloud
  download could cause. A read or write still waiting after 480 s gets
  `ETIMEDOUT` while the download continues; open the file again later. Other
  files and folders answer meanwhile.
- macOS WebDAV mounts (`rclone nfsmount`) disable the NFS client's negative
  name cache, so a name looked up at the drive root before another PC created
  it is found once it syncs, and keep file locks local (`locallocks`).
  rclone's NFS server answers one request at a time, so a file that is not
  cached yet can stall the whole volume while it downloads; prefer macFUSE.
- On Windows a workspace folder cannot be renamed while a program has a file
  in it open (os error 32). Switches retry for up to a minute; if it stays
  held, stop every mount of the drive, close Explorer windows and leftover
  `rpool.exe`/`rclone.exe` processes (Resource Monitor › CPU › Associated
  Handles shows which program), then retry. Nothing is changed meanwhile.

Full description, recovery and limits: [docs/MOUNT.md](docs/MOUNT.md).

### Small-file packing

`rpool provider limits small-file-packing on` (GUI: Settings › Network &
transfers › "Pack small files"; a setting of this PC, applied by running
mounts within 30 s; the older per-pool `pool set --small-file-packing` is
still honoured) makes the drive upload files of up to 1 MiB together: an upload round
batches ready small writes (waiting up to 1 s for more) into one archive
`virtual-pack-<id>` of up to 16 MiB / 500 files. Each file keeps its own
event, whose content names the pack manifest plus the file's byte offset
(event version 3), so a pack costs one set of shard uploads, manifest
replicas and capacity checks instead of one per file, and small files no
longer pay the 64 KiB-per-shard minimum each. The pack is an ordinary
archive: scrub, repair, verify, versions and cleanup work unchanged (a pack
stays while any member is kept). Before upload every member's slice is
re-hashed against its sealed image; a failed pack upload leaves every member
pending. **Every PC using the pool needs RPool 2.10 or later**: older versions
refuse version-3 events and stop syncing the pool (loudly, never misreading
a pack). Pool migration moves each pack as one unit (relocated or
re-encoded once; every member keeps its offset in the new pack, and a lost
pack drops all its members, only with `--accept-lost`); account recovery
copies packed files correctly.

### Trash, versions and rollback

```text
rpool drive trash list|restore|purge|empty --pool P [--workspace W]
rpool drive versions list|restore --pool P ...
rpool drive rollback --pool P --at "2h ago" [--path /folder] [--confirm]
rpool drive retention show|set --pool P ...
```

Deleted files, earlier versions and rollbacks of the drive; restores and
rollbacks publish new revisions, so nothing is destroyed. Works on a mounted
drive (the mount carries out the request), an unmounted workspace, or from the
cloud without a workspace. Rollback previews unless `--confirm`. GUI: Files ›
Library (Files/Trash toggle, Versions panel, Roll back…) and Storage › Pools ›
Trash & versions. Design: [docs/DRIVE_HISTORY_DESIGN.md](docs/DRIVE_HISTORY_DESIGN.md).

### Drive metadata checkpoints

```text
rpool pool compact <POOL> [--dry-run] [--enable-deletion] [--json]
```

Checkpoints let a new PC open a drive from a few objects instead of every
metadata record. The mount maintenance loop compacts automatically. Records a
checkpoint covers are deleted only after a one-time `--enable-deletion` (older
RPool versions then stop on that pool with an error) and a grace period.
Design: [docs/METADATA_COMPACTION_DESIGN.md](docs/METADATA_COMPACTION_DESIGN.md).

## Pools

A pool stores reusable remotes and upload policy:

```text
rpool pool set NAME --remote R... [--data-shards K --parity-shards M] [--shard-mib N] \
  [--placement round-robin|free-ratio|free-ratio-unbounded|resilient|proportional|capacity-first] [--outage-protection] \
  [--native-crypt] [--max-object-bytes N]
rpool pool list | show NAME | remove NAME
rpool pool capacity [NAME]          # capacity with saved or unsaved options; no mount
rpool pool browse NAME              # list the drive read-only from cloud metadata
```

`put --pool` uses the pool's remotes, shard size, worker/retry settings,
placement and coding. Explicit put flags override pool defaults; `--pool` and
`--remote` are mutually exclusive. Removing a pool definition does not touch
stored shards. Capacity: [docs/POOL_CAPACITY.md](docs/POOL_CAPACITY.md).

### Pool change migration

After removing an account or changing K/M, shard size or native crypt with
`pool set`:

```text
rpool pool migrate plan <POOL>            # what moves, bytes, ETA, unrecoverable files
rpool pool migrate run <POOL> --id <ID> [--parallel N] [--transfers N] [--bwlimit RATE] [--stop-file PATH] [--control-dir DIR]
rpool pool migrate tune <POOL> --id <ID> [--control-dir DIR] [--parallel N] [--transfers N] [--bwlimit RATE|off]
rpool pool migrate status|lost|abandon <POOL> --id <ID>
rpool pool migrate adopt <POOL> --id <ID>  # publish the migrated drive as a new generation
rpool pool migrate retire <POOL> --id <ID> [--dry-run|--confirm]   # clean up, with quarantine
rpool pool migrate restore <POOL> --id <ID> ...                    # take items out of quarantine
```

To spread existing data onto a newly added account, plan with `--rebalance`
(GUI: "Rebalance existing data"). A run can be slow and gentle:
`--transfers N` moves N shards at once (archives one at a time), and
`--bwlimit` caps the whole run in rclone syntax with timetables, e.g.
`--bwlimit "01:00,20M 08:00,2M"`; both are in the GUI run step.
While a run goes on, the three values can change without a restart (GUI run
step "Change while running", or `migrate tune`); the run confirms or rejects
each change and invalid values never replace the ones in force. Archives at
once apply when the next archive starts (lowering never cancels archives in
progress), shard transfers apply to archives that start afterwards, and the
bandwidth limit reaches RPool's own transfers within about a second (open
streams too) and rclone's own copies between accounts from their next copy.
Runs started by an older RPool cannot be changed this way.
`--rebalance` moves shards for account limits; with the even-spread method it
then spreads each coding group's data shards evenly over the accounts (reads
fetch data shards first, so this is what makes them parallel); last it closes
sufficiently large free-space-ratio gaps without undoing that spread. Changing
placement alone can produce zero moves. The plan notes list every account's
data and parity shards and free share before and after the moves.
To apply the saved placement as a **fresh upload** to all existing files, use
`--reapply-placement` instead (GUI: "Reapply placement (re-upload all files)").
It restores and re-uploads every nonempty file, including visible drive files
when the drive is included, even if coding and shard size did not change.
Review its full transfer and new-storage estimates before running; the local
work directory also needs room to restore each file. Originals remain until
the migration is verified and retired. The two options are mutually exclusive.
Planning prints how long each phase took (`[plan] …: N s`) and reuses the
drive records this PC already read.

Progress lives in the cloud; rerun on any PC to resume. Kept shards are copied
server-side where the provider supports it; shards of an unreadable account are
rebuilt from K others. Nothing is deleted before `retire --confirm`, which
re-checks every reference and keeps a grace period. Design:
[docs/POOL_MIGRATION_DESIGN.md](docs/POOL_MIGRATION_DESIGN.md).

`rpool pool plan-reprocess` / `rpool pool reprocess --plan` is the older
copy-only alternative: it writes independent replacement archives and keeps
every original.

### Storage speed test

```text
rpool pool speed-test <POOL> [--size-mib N] [--files N] [--tune-uploads] [--tune-downloads] [--json]
rpool provider speed-test --remote c1:rpool --remote c2:rpool [--size-mib N] [--files N] [--tune-uploads] [--tune-downloads] [--json]
```

Shows which account limits a pool. Each remote gets `--size-mib` (default 16,
max 4096) of random data split into `--files` files (default one per 4 MiB;
each file at least 4 KiB), written under `<remote>/.rpool-speedtest/<run id>/`
with the pool's write path (rclone crypt, or RPool encryption for
`--native-crypt` pools), read back through rclone crypt, BLAKE3-compared and
deleted. Remotes are tested **one after another**, each with
`min(pool workers or 4, files)` parallel transfers. Reported per remote: first
operation (includes provider cold start), median latency, upload and download
rate, backend type. For a pool, the bottleneck is the account with the largest
share-to-speed ratio under its placement; the estimate is
`k/(k+m) / max(share_i / up_i)` for writes and `1 / max(data_share_i / down_i)`
for reads. A failed remote is reported and the test continues; a remote with too
little free space fails before writing. Ctrl-C (or the GUI's Stop) on
macOS/Linux stops promptly and still deletes the test files; leftovers are
listed. Data is streamed, never staged locally.

`--tune-uploads` (GUI: "Find the best number of simultaneous shard uploads")
then uploads **1 MiB shards** (or the pool's shard size when smaller) to
every remote that passed at 1, 2, 4, … 32 at once, each level in its own
folder, deleted right after. Small shards on purpose: the simultaneous
count an account needs is `c*(s) = B·(L/s + 1/b)` (B its bandwidth, L the
fixed cost per request, b one stream's rate), largest for small shards
where L dominates. A count that suits them also suits large shards, which a
lower count already fills with bandwidth, so a higher cap costs them
nothing; the count measured with 64 MiB shards would starve many small
files. Every level is **time-boxed**: shards started in the first 5 s
(process start, TLS, first answer) are not rated; after 15 s more no
further shard starts, but the ones in flight finish, so every started upload
also commits and a provider that rejects concurrent commits (Dropbox) still
shows an error. The rate is `level × shard / mean duration` of the shards
started in the window (Little's law: every slot stays busy), which does not
jump by a whole shard at low levels. The process caps are lifted
meanwhile, and an account's requests per second are split as a cap of that
level would split them, so throttling (a rate that stops rising) or refused
concurrent writes (an error; uploads run without rclone retries) show. A
failed level is run once more before it counts (a reset connection is not
a limit). Climbing stops at a failed level or after two levels without a
10% gain. The recommendation is the smallest tested count within 5% of the
best rate (a cap errs high: a level too low throttles small files); the table prints the
`provider limits set --max-uploads` command, and the GUI's Apply sets the
account's Simultaneous shard uploads. `--tune-downloads` (GUI: "Find the
best number of simultaneous shard downloads") writes a read set of 64 such
shards per remote (under the account's normal caps) and reads it back, verified, at the same time-boxed
levels; its recommendation is applied as `--max-downloads` / Simultaneous
shard downloads.
While it runs, stderr carries `Remaining at most N s` at every remote and
tuning step: an upper bound (tuning steps at most 30 s each, the read set
60 s, a normal test as long as the slowest so far). The GUI shows it in
place of the rate-based remaining time.

### Object size limits and native crypt

The default `64 MiB` is the plaintext **data-shard** size. rclone crypt framing
adds a 32-byte header plus 16 bytes per 64 KiB block (64 MiB → 67,125,280
bytes; 220 MiB → 230,743,072 bytes), which leaves headroom below Box Free's
250 MB file limit; up to 238 MiB still fits. Parity objects use the same size.
Pools saved with an explicit `shard_mib` keep it, and archives keep the
`shard_size` in their manifests. Shard sizes are limited to 1–4096 MiB; local
staging grows roughly with `(workers + 2·M) × shard_size`.

`--max-object-bytes 250000000` (GUI: "Provider object limit") makes pool
validation, `put --pool`, mount uploads and reprocess targets reject shard sizes
whose encrypted object would not fit. Manual `put --remote` has no pool and is
not checked.

`--native-crypt` (GUI: "Encrypt in RPool") encrypts shards inside RPool, in
rclone crypt format, and uploads them to the crypt remote's base remote; each
upload is read back through the rclone crypt remote before it counts. The crypt
remote must not use `base32768` names, `no_data_encryption` or
`pass_bad_blocks`, and its base must be a plain remote. Objects are
interchangeable with rclone crypt writes. See
[docs/NATIVE_MOUNT_CRYPT_PLAN.md](docs/NATIVE_MOUNT_CRYPT_PLAN.md).

## Archives: put, get, verify, status

```text
rpool put large.iso --remote gdrive-crypt:rpool --remote mega-crypt:rpool \
  --remote box-crypt:rpool --remote koofr-crypt:rpool --data-shards 6 --parity-shards 2 --workers 8
rpool get large.iso.rpool.json restored.iso --workers 8
rpool get "gdrive-crypt:rpool/<archive-id>/manifest.json" restored.iso
rpool verify large.iso.rpool.json [--full --workers 8]
rpool status large.iso.rpool.json [--usage]
rpool usage [--remote R ... | --manifest FILE] [--json]
```

Without `--parity-shards` an archive is plain striping (no parity). Default
placement is round-robin. Every destination receives a complete
`manifest.json` replica, so any surviving remote can restore.

- **Restore** fetches each data shard and BLAKE3-validates it. Only for missing
  or corrupt data shards does it fetch as many parity shards as needed and
  reconstruct in small stripes; a healthy restore downloads no parity.
- **Verify** checks existence and size, or with `--full` reads and hashes every
  data and parity shard. It reports missing parity as a failure even when the
  archive is still recoverable.
- **Status** reports coding, degraded/unrecoverable groups, shard health per
  remote and single-provider failure safety, for example
  `single_provider_failure_safe=true max_group_shards_on_one_provider=2 parity_budget=2`.
- **Usage** queries `rclone about --json`; with no arguments every remote from
  `rclone listremotes`. `union`, `crypt` and `chunker` layers are resolved to
  their physical backing remote; values a provider does not expose show `n/a`.

Storage overhead is `M / K`. The GF(256) backend requires `K + M <= 255`.

| Layout | Overhead | Missing shards recoverable per group | Min. balanced providers for whole-provider loss* |
|---|---:|---:|---:|
| 6+2 | 33.3% | 2 | 4 |
| 8+1 | 12.5% | 1 | 9 |
| 8+2 | 25% | 2 | 5 |
| 10+2 | 20% | 2 | 6 |
| 12+3 | 25% | 3 | 5 |

\* Assumes each group's shards are spread as evenly as possible and one provider
is the failure domain. rpool reports the actual result rather than assuming it.

### Resume

Upload writes `<source>.rpool.upload.json` (frozen placement) and
`<source>.rpool.upload.state.json` (completed shards). On resume, recorded
shards are re-checked against remote size and BLAKE3 before they are trusted.
After success the permanent manifest is `<source>.rpool.json`. Download writes
`<output>.rpool.resume.json`; only BLAKE3-validated (also reconstructed) shards
are marked complete.

### Erasure-coding notes

- Reed-Solomon over GF(256); 4 MiB encode/decode stripes by default.
- Parity shards are one full plaintext shard. A final partial data shard is
  zero-padded only for the parity math; stored data and restored length stay
  unpadded. Missing slots of a final short group are all-zero virtual shards
  and are not uploaded.
- Parity is generated one coding group at a time in temporary local files.

## Placement and provider failure

The GUI (and `--placement` plus `--outage-protection` on the CLI) picks a
**method** and one **provider-outage protection** switch (off by default):

| Method | Off | On |
|---|---|---|
| Round robin | `round-robin` | `round-robin` + `--outage-protection` |
| Free-space ratio | `free-ratio-unbounded` | `free-ratio` (strict per outage group: `resilient`) |
| Even spread (read speed first) | `proportional` (alias `spread`) | `proportional` + `--outage-protection` |
| Capacity first | `capacity-first` | `capacity-first` + `--outage-protection` |

Protection keeps at most `max(M, ceil((K+M)/accounts))` shards of a coding
group on one backing account (aliases of one account count together); it only
survives losing an account when there are at least `ceil((K+M)/M)` accounts
(9+3: four), and the GUI warns otherwise. Pool files keep the pre-2.21 policy
name in `placement` plus `outage_protection: true`, so older RPool still opens
the pool and uses the unprotected method for its own uploads.

- **round-robin** (default): each coding group is balanced across configured
  remote names; separate aliases are not resolved and outage tolerance is not
  enforced.
- **free-ratio**: queries `rclone about --json`, accounts for data and parity
  bytes, prefers accounts with the highest remaining free-space percentage,
  and limits each account to at most `max(M, ceil((K+M)/accounts))` shards of a
  coding group. Accounts with similar percentages share a group for parallelism.
  Quota pressure fails planning rather than relaxing the group limit.
- **free-ratio-unbounded** (GUI: "Free-space ratio (no provider-outage guarantee)"):
  uses the same free-percentage priority and similar-percentage sharing, but
  has no built-in `M`-shard account limit. It may put more than `M` shards of a
  group on one account, so losing that account can make the file unrecoverable.
  An explicitly configured per-account shard limit still applies. It does not
  allocate exact byte shares proportional to each account's free capacity.
- **resilient** (GUI: "Resilient (provider-outage bound)"): crypt/alias/chunker
  chains are resolved to backing sections, and a coding group places **at most
  M shards in one declared failure domain**. Among eligible quota domains the
  planner samples two and picks the lower projected utilization; if that
  strands later shards, deterministic greedy fallbacks retry without weakening
  the bound. If no safe plan exists, planning fails before any write. 8+2 needs
  at least five distinct resolved targets. Distinct account names are not proof
  of independent providers; unknown mappings fail closed. This protects against
  one target's loss within the coding budget, not two cloud outages.
- **proportional** (GUI: "Proportional fill (no provider-outage guarantee)"):
  spreads each coding group across **every account with free space** (for read
  parallelism), then lets larger accounts take the remainder once smaller ones
  fill. No per-account cap for durability, so losing one account may make a
  file unrecoverable; use it when read speed matters more than surviving an
  account loss. Uploads never fail for lack of an even spread — placement falls
  back to filling by free space. `pool migrate plan --rebalance` evens out
  groups that an earlier version had concentrated (e.g. 9,3,0,0 → spread).
- **capacity-first** (GUI: "Capacity-first (no provider-outage guarantee)"):
  spends the largest remaining independent account budget first. K+M coding and
  quota checks remain, but a group may have more than M shards on one provider,
  so a whole-provider outage can make an archive unrecoverable.

`put` warns when a plan places more than M shards of a group on one provider.
Changing a pool's placement affects new uploads; use pool migration with
`--reapply-placement` to move existing archives. Declare shared quotas and outage groups with
`--capacity-domain`/`--failure-domain` or Storage › Pools (stored in
`provider_domains.json`). See [Pool capacity](docs/POOL_CAPACITY.md).
Upgrade every PC using a shared pool before saving the new
`free-ratio-unbounded` value: older binaries cannot read that policy name.
An active drive may defer a changed placement until pending uploads finish and
the drive is reopened.

Resilient and free-ratio put at most a fixed share of each coding group on
one group/account, so one account much larger than the rest keeps space no
placement can use (with 9+3, the largest must be at most a quarter of the
total). `pool capacity` and the GUI capacity preview list that unusable
space per account and how much to add, in how many accounts, to use all of
it.

### Fair transfers and hedged reads

- `--workers` caps concurrent tasks per operation; with several remotes each
  gets at most `ceil(workers/2)`. This is not a limit across RPool processes.
  At most 16 rclone calls run at once per remote (`RPOOL_RCLONE_PER_REMOTE`),
  and Dropbox gets one write at a time (`RPOOL_RCLONE_WRITES_PER_REMOTE`).
- Read retries release their slot and back off (100 ms to 6.4 s, longer if the
  provider asks). Rate-limit rejections of writes are retried with backoff;
  other write failures stay "unknown outcome" and are never blindly retried.
- Data uploads overlap parity generation; staging is bounded to
  `2 * M * shard_size` plus active upload spools. Each verified parity upload is
  journaled.
- Timed-out or rate-limited reads, after retries, use parity like missing
  shards. Auth, permission, cancellation and configuration errors stay terminal.
- RS downloads use a two-group window with delayed hedges: after 2 s without
  progress (later guided by observed completion times, 250 ms–30 s) at most one
  speculative parity request per group and two globally, within the worker
  bound (`clamp(workers / 4, 1, 2)` reserved slots). A group reconstructs as
  soon as it has enough verified inputs. Two active groups bound staging to
  roughly `(workers + 2*M) * shard_size`.
- One persistent `rclone rcd` per process serves reads and **uploads of up to
  16 MiB** over a private socket (Windows: localhost TCP with random
  credentials), so providers pay process start, backend set-up and a new TLS
  connection once instead of per shard. Small uploads go to a separate upload
  daemon started with rclone retries off (like `rcat --size
  --low-level-retries 1`; a backend's retry count is fixed when it is built,
  so reads keep their own daemon and defaults), are buffered and sent with
  their size, and are classified exactly like `rcat`: a refused write is
  retriable, anything else (and a stop after sending) an unknown outcome; no
  answer within the stall allowance is the retriable stall timeout. Only a
  daemon that cannot take the request falls back to a subprocess. Larger uploads, deletes, moves, Google Drive
  uploads and accounts with a request rate (`--tpslimit`) stay subprocesses.
  The `rclone config dump` checked before every upload is cached while the
  config file is unchanged. Locally (crypt over a local disk) a 64 KiB upload
  took 54 ms as a subprocess and 3 ms through the daemon.
  `RPOOL_RCLONE_DAEMON=0` turns the daemon off (e.g. to compare a speed test).

These are scheduling rules; tests use synthetic storage and Docker, and
real-cloud numbers are in the CHANGELOG.

## Providers

```text
rpool provider health [--pool P] [--json]
rpool provider limits show|set|reset|bandwidth|keepalive-days|default-uploads|default-downloads ...
rpool provider keepalive ...
rpool provider ensure-encryption | encrypt --name N --provider P ...
rpool provider drain FILE.rpool.json --from old-crypt:rpool --to new-crypt:rpool [--dry-run] [--delete-source] [--allow-risky]
rpool provider location --remote NAME --path PATH [--move-existing] [--json]
rpool provider storage list --remote CRYPT [--json]
rpool provider storage clean --remote CRYPT --group ID... [--include-unconfirmed-generations] [--include-foreign-pools] [--confirm [--mark-only]] [--force] [--cancel] [--json]
rpool remote-root list | set REMOTE PATH | remove REMOTE
```

- **health** checks each provider at its encrypted remote root (`name:`), with
  quota where `rclone about` works. `--pool` only selects providers.
- **limits**: per-account rolling 24 h upload budget (Google Drive default
  750 GB; others none), shared by every RPool process on the PC; when exhausted,
  uploads to that account wait instead of failing. Last activity per account
  with inactivity warnings, a bandwidth timetable in rclone syntax
  (`"08:00,512k 18:00,30M"`, `UP:DOWN`) and per-account requests per second
  (`--tpslimit`): a limit for the whole account, uploads and downloads each.
  rclone applies `--tpslimit` per process and every shard transfer is its own
  process, so RPool passes each call the account's rate divided by its
  simultaneous shard uploads (or downloads; 16 for metadata calls).
- **Concurrency is counted in shards.** One shard transfer is one request:
  RPool sets rclone's per-file chunk concurrency to 1 for its uploads
  (`RCLONE_CONFIG_<ACCOUNT>_UPLOAD_CONCURRENCY=1`, overriding rclone.conf;
  e.g. Filen's default of 16), and reads stream each shard in one request,
  so nothing multiplies the counts below. GUI: Settings › Network & transfers
  holds the first three, the provider card's Limits the per-account values.
  - Shard transfers (`--workers`): shards this PC moves at once, uploads and
    downloads, shared by all files (GUI setting, passed to the drive as
    `mount --workers`; without it the pool's saved `workers` apply).
    Changing it keeps started uploads resumable.
  - Files the drive uploads at once follow automatically: twice the coding
    groups (K+M shards each) that fit in the shard transfers, 2–64
    (`mount --upload-files N` overrides it).
  - `default-uploads N` / `default-downloads N`: simultaneous shard uploads /
    downloads per account for accounts without their own value (`0` =
    built-in 16; Dropbox uploads stay 1).
  - `set --remote R --max-uploads N --max-downloads N`: one account's own
    values, which win (`0` = the default).
  - `set --remote R --max-group-shards N`: at most N shards of each coding
    group on this account, below the placement's own limit (Resilient and
    free-ratio). For a slow account, so uploads do not queue on it; it never
    weakens the outage bound (`0` clears).
- **keepalive** makes one cheap authenticated call per account and records it
  as activity; mounts do it automatically after `keepalive-days`. Providers
  decide what counts as activity.
- **encrypt / ensure-encryption** create crypt remotes with OS-generated keys;
  existing keys are never rotated. New crypt folders start under the
  provider's remote default path. See [docs/PROVIDER_SETUP.md](docs/PROVIDER_SETUP.md).
- **drain** copies one archive's shards to another provider, fully verifies
  them, rewrites and replicates the manifest, and only then deletes the source
  if `--delete-source` is given. Weakening single-provider failure safety needs
  `--allow-risky`. Drive archives reject `--delete-source`.
- **remote-root** stores per-remote default paths (`remote_roots.json`): with
  `rpool remote-root set Instance /data/crypt`, a bare `Instance:` resolves to
  `Instance:/data/crypt` for storage and capacity lookups; an explicit path wins.
  It does not rewrite rclone crypt configuration. Paths inside rclone virtual
  remote configuration (`remote = Instance:/data/crypt`) are preserved for quota
  lookup.
- **location** moves a provider's default path *and* the crypt remotes that
  wrap it: `rpool provider location --remote Instance --path /disk2/rpool`
  repoints every crypt whose backing was the old folder (crypts at another
  folder are left alone and listed). If the old folder holds files it is
  refused unless `--move-existing`, which `rclone move`s them into an empty new
  folder, checks counts and bytes, and only then repoints the crypts. Keys stay
  the same and names stay readable. GUI: Storage › Providers › card ›
  Location › Change….
- **storage** shows everything RPool keeps on one crypt remote, grouped by
  owner, with object count, size and whether it may be deleted, and deletes
  only data no configured pool needs (GUI: Storage › Providers › card ›
  Manage storage…). Archive folders are grouped by what names them (the
  folder or any of its objects), not by their names. Any mention keeps data
  in use; only the content manifests of an older generation's (or another
  pool's) events can make it deletable, and `put` archives with a manifest
  are never deleted here. The references come
  from every account of every configured pool that uses the provider or has
  metadata on it: every drive generation's events (checkpoints included),
  every manifest replica, the local inventory, drive uploads no metadata
  names yet, and the pool migrations.
  - *In use* (kept): named by the current drive generation, a newer one, a
    migration in progress, a manifest or the inventory; also every
    configured pool's migration journals.
  - *Older drive generation*: named only by generations a recorded
    migration adoption replaced (deletable), or by older generations of the
    same pool that no migration replaced, e.g. after a pool change on one PC
    (only with `--include-unconfirmed-generations`: a PC whose drive was not
    switched may still use them; one written in the last 14 days, or after
    the current generation, counts as in use). Data several such
    generations share is its own group. A generation's metadata goes only after every archive on the
    provider that only it names.
  - *Other pool*: metadata of a pool not configured on this PC and the data
    only it names; only with `--include-foreign-pools`. Metadata here of a
    pool this PC configures without this provider (another PC may use it
    here) is kept, with its migration journals, except generations the
    pool's own metadata shows as replaced or older (as above) and that were
    not written here in the last 14 days.
  - *Speed-test leftovers* older than 24 hours (`.rpool-speedtest/`,
    `.rpool-sync/bench/`): marked like the rest, but deleted one hour
    after marking instead of after the grace period.
  - Kept, never deleted here: migration leftovers (`rpool pool migrate
    retire`), archives with a manifest nothing on this PC names, incomplete
    uploads, the cleanup journal and anything outside RPool's layout. Names
    that do not decrypt with the crypt remote are only counted.

  `clean` previews by default. `--confirm` publishes marks on the provider
  (`.rpool-sync/storage-cleanup-v1/`, seen by every PC) with the drive
  cleanup's grace period (the longest of the pools using the provider,
  default 7 days); a confirmed run after it classifies everything again and
  deletes what is still deletable in the selected groups (manifest replicas
  first), then removes emptied folders on SFTP/SMB/FTP/local providers. A
  run that would delete more than half of the provider's objects or bytes,
  or more than 10,000 objects, stops unless `--force`. `--confirm
  --mark-only` only publishes marks and deletes nothing (the GUI's "Mark
  for deletion"). Any listing or reference source that cannot be read, or
  migration records that do not explain the generations found (a listed
  migration missing, an adopted generation missing, no usable generation),
  makes the whole view uncertain: nothing is deletable, marked or deleted. `--cancel` drops every pending
  mark on the provider. Only the given provider is touched; clean the same
  groups on the other accounts of the pool separately.

## Maintenance

```text
rpool scrub FILE.rpool.json [--quick] [--repair]
rpool repair FILE.rpool.json [--dry-run] [--group N ...]
rpool manifest verify|replicate FILE.rpool.json
rpool manifest recover <archive-id> --pool P
rpool inventory add|rebuild|list|find|info ...
rpool history list --limit 50 | prune --keep 500
rpool doctor [--local-only] [--json] [--bundle rpool-diagnostics.zip]
```

- **Scrub** streams every shard and compares BLAKE3 (quick: existence and size)
  and separates missing, wrong-size, corrupt and transport-error shards.
  **Repair** reconstructs recoverable data and parity shards, validates them,
  uploads to the original object path and verifies again; a transport error is
  never treated as an erasure. Plain archives cannot regenerate missing data.
- **Manifest** verify compares replicas by semantic fingerprint; replicate
  repairs or adds copies (original JSON bytes preserved); recover finds a valid
  replica and writes a local `.rpool.json`.
- **Inventory** is a rebuildable local index, not the source of truth.
  **History** stores compact JSONL records without raw command lines or
  credentials.
- **Doctor** checks rclone (`rclone-support`: FAIL below v1.64.0, WARN below
  v1.74.3, which fixes CVE-2026-49980 in `--rc-serve`), remotes, pools,
  configuration paths, inventory, history and drive metadata growth.
  `--bundle FILE.zip` (GUI: Settings › General › Export diagnostics…) writes a
  redacted diagnostics archive: versions, the doctor report,
  `rclone config redacted` (redacted again by RPool), RPool settings without
  secret fields, mount registry entries, bounded tails of the history and mount
  logs, and monitoring status. `manifest.txt` lists every file and the
  redaction rules. The rclone config file, crypt passwords, tokens, `.env`
  files, age identities and file contents are never included. Review before
  sharing.

## Monitoring mounted pools

```text
rpool mount monitor [--workspace DIR | --pool NAME] [--watch] [--json] [--history-minutes N]
```

Every running `rpool mount` (CLI or GUI) counts its own cloud traffic per
account and registers itself in `<config dir>/mounts/`. `rpool mount monitor`
lists running mounts with uptime, upload queue (files, bytes, oldest), last
metadata sync and alerts, plus one row per account: rate over 10 s, totals,
active transfers, ok/failed operations, rate-limit retries and the last error.
`--watch` refreshes every second; `--json` prints `[{entry, status}]` (with
`--history-minutes` also `history`). GUI: the **Monitoring** page.

- **sent**: bytes handed to rclone for uploads; **acked**: uploads rclone
  finished; **verified**: bytes read back after an upload; **received**: bytes
  downloaded (reads, readbacks, listings). Native-crypt pools count ciphertext
  for sent/acked. Totals start with the mount process. Server-side copies count
  as operations without bytes.
- Alerts: *stalled* (uploads pending, nothing sent for 180 s), *errors*
  (failures in the last minute), *unreachable* (an account only failed for a
  minute), plus upload-limit and metadata-growth badges.
- Files: `.rpool/net-status.json` (rewritten every second, removed on clean
  unmount; older than 10 s means not live) and
  `.rpool/net-history/YYYY-MM-DD.jsonl` (UTC days, per account and minute, kept
  90 days). Pools that are not mounted are not monitored.

## Portable configuration and crypt secrets

```text
rpool export ./managed/rpool --age-recipient <age-recipient>
rpool import ./managed/rpool --age-identity ~/.config/age/rpool.key --dry-run
rpool import ./managed/rpool --age-identity ~/.config/age/rpool.key
rpool config paths
```

`rpool export` writes a fixed artifact tree:

```text
rpool/
├─ config/portable-config.json   # pools, remote roots, portable GUI defaults, vault binding
└─ secrets/rclone.age            # age-encrypted crypt password/password2 (still obscured)
```

`rpool import` validates the whole artifact, then restores the portable settings
and the exact obscured `password` / optional `password2` values
transactionally; rpool never deobscures them. The target rclone config must
already contain the same named `crypt` remotes with matching non-secret
structure; provider credentials and tokens are outside this feature. Export
requires `--age-recipient` when crypt remotes exist; import requires
`--age-identity` (the rollback recipient is derived with `age-keygen -y` unless
given). The age identity stays outside the artifact. Inventory, history and
journals are not exported, and the local rclone executable path is kept on
import. `rpool config paths` prints the active settings paths as JSON.
`examples/dot-rpool-sync.nu` wraps export/import for a dotfiles workflow.
Details: [docs/CRYPT_SECRET_PORTABILITY.md](docs/CRYPT_SECRET_PORTABILITY.md).

## GUI

`rpool` with no subcommand (or `rpool gui`) opens the native console. Global
options still apply, for example `rpool --rclone C:\Tools\rclone.exe`.

- **No console window on Windows**: `rpool.exe` is also the CLI, so Windows
  gives it a console; double-clicked, the GUI releases that console at start
  (it may flash briefly; started from a terminal it stays for the logs).
  `rpool-gui.exe`, built next to `rpool.exe`, starts the GUI with no window
  at all; use it for shortcuts. Every rclone and task process already runs
  without a window.
- **Jobs keep running in the background**: tasks and mounts run as child
  processes whose output never waits for the window to draw, so a
  minimized or hidden GUI does not pause them.
- **Old options are tidied**: at start the GUI removes options earlier
  versions no longer use from its settings and the pool definitions, and
  keeps the previous file as `<name>.bak`.

- **Overview**: capacity, files, health, pools, warnings, recent jobs.
- **Files**: Library (file-explorer view of the drive, Trash, Versions,
  Roll back), Upload (a queue of files uploads one after another on a
  worker, also while the window is minimized), Restore.
- **Drive**: mount, sync, import, recovery and cache settings per pool;
  several pools mounted at once with a "Mounted pools" strip.
- **Monitoring**: live traffic per mounted pool and account, history.
- **Storage**: Providers (cards with usage, limits, keep-alive, speed test;
  a pool chosen as the health scope shows only that pool's providers),
  Pools ("New pool" or load one; policy, capacity, drive metadata, trash &
  versions, speed test; a new pool never overwrites an existing name),
  Account changes (pool migration wizard).
- **Health**: Archive (verify/status), Integrity, Metadata, Diagnostics.
- **Activity** (jobs and history) and **Settings** (General, New-pool defaults, Encryption & paths,
  Network, Portable configuration).

Storage operations run the same CLI code as a child process
(`RPOOL_PROGRESS_PROTOCOL=1`), so GUI and CLI behave alike. GUI settings live in
`gui.json` next to the other settings (`rpool config paths`; Windows
`%APPDATA%\rpool`, macOS `~/Library/Application Support/rpool`, Linux
`$XDG_CONFIG_HOME/rpool` or `~/.config/rpool`).

## CLI reference

| Command | Purpose |
|---|---|
| `gui` | Native console (default without a subcommand) |
| `mount` | Online drive; also `mount monitor` |
| `drive trash\|versions\|rollback\|retention` | Drive history |
| `drive backups list\|remove` | Workspace backups left by switches |
| `backup --pool POOL --name NAME create\|list\|restore` | Incremental PC folder snapshots and independent restore |
| `put` / `get` | Upload / restore one archive |
| `verify` / `status` / `usage` | Shard checks, recoverability, quotas |
| `pool set\|list\|show\|remove\|capacity\|browse` | Pool definitions and capacity |
| `pool migrate plan\|run\|status\|lost\|abandon\|adopt\|retire\|restore` | Pool change migration |
| `pool plan-reprocess` / `pool reprocess` | Copy-only reprocessing |
| `pool speed-test` / `pool compact` | Speed test, metadata checkpoints |
| `provider health\|limits\|keepalive\|speed-test\|encrypt\|ensure-encryption\|name-encoding\|location\|drain` | Provider operations |
| `provider storage list\|clean` | What RPool stores on a provider, and cleanup of data no pool needs |
| `remote-root list\|set\|remove` | Per-remote default paths |
| `manifest verify\|replicate\|recover` | Manifest replicas |
| `inventory add\|rebuild\|list\|find\|info` | Local archive index |
| `history list\|prune` | Operation history |
| `scrub` / `repair` | Integrity scan and repair |
| `doctor` | Diagnostics, `--bundle` |
| `export` / `import` / `config paths` | Portable configuration |

`rpool <command> --help` shows every option.

## Compatibility

New archives use manifest version 2; v0.1 manifests remain readable for
restore/verify/status, and interrupted v0.1 upload plans can resume. Integrity
and provider-maintenance features use the existing manifest metadata. The
preserved formats are listed in
[docs/architecture/compatibility.md](docs/architecture/compatibility.md).

## Current limitations

- Automatic repair restores shards to their manifest-declared paths. To
  replace an account, remove it from the pool and run `rpool pool migrate`.
- Crypt remotes resolving to the same backing remote count as one failure
  domain. Two backing remotes of the same cloud account are not detected;
  declare them as capacity/outage identities.
- Pool sync is eventual: no distributed locking, no cross-PC open-handle
  coherence. Empty folders sync between PCs running 2.18.0 or later; older
  versions keep syncing files but do not see or publish them. Drive payload
  history accumulates until it is reclaimed.
- The development GUI can manually mount one pool more than once using
  independent workspaces and mountpoints. Overlap is still refused. Login
  mounts do not opt in. See [mount status and limits](docs/MOUNT.md#reading-the-status-before-unmounting)
  before mixing versions or interpreting an empty upload queue.
- The WinFsp frontend, the Windows seal/flush fix and the Windows rclone daemon
  path are compiled for Windows but not yet run on Windows. On macOS the
  macFUSE kernel backend is tested with local test remotes; its FSKit backend
  is untested. A cloud-only file is read once a whole shard has downloaded, so
  the first open of a large file on a slow account can take minutes; macOS
  holds that file (and listings that stat it) until then.
- Mounted-pool monitoring is per mount process; the GUI also shows per-storage
  traffic and upload errors for its current or last CLI task. Speed tests run
  remotes one after another; prompt Ctrl-C cleanup is described for macOS and
  Linux only.
- On bucket backends `put` to crypt still fails (a missing key stats as a
  directory).
- `rclone about` support varies by backend; unsupported values show `n/a`.
- Reed-Solomon protects shards inside each coding group. It does not replace
  backups, account recovery or independent copies of the manifest.

## Current development work (not a release)

The [console guide](docs/GUI_WORKFLOWS.md) explains the home, session controls,
offline copies, protection reports, disk-change comparison and latency views.

Read the [status and next steps](ROADMAP.md#development-checkout-implemented-not-a-release-declaration)
before deploying. The [offline viewer](docs/OFFLINE.md) uses explicit plaintext
pins, [session schedules](docs/SESSION_MAINTENANCE.md) require opt-in, and
[disk-change plans](docs/DISK_CHANGE.md) never authorize deleting originals.
Streaming, capacity and receipt indicators are evidence, not a backup guarantee.

## Development

Build, test and repository rules: [DEVELOPMENT.md](DEVELOPMENT.md). Local CI:
`scripts/ci-local.sh`; Linux FUSE end-to-end tests in Docker:
[scripts/linux-docker/README.md](scripts/linux-docker/README.md). Plan:
[ROADMAP.md](ROADMAP.md); release notes: [CHANGELOG.md](CHANGELOG.md); version
policy: [docs/VERSIONING.md](docs/VERSIONING.md).

Abandoned migration **new-copy** cleanup is a separate, fail-closed
`pool migrate discard-copies POOL --id ID --json` read-only preview (GUI:
**Discard unused NEW copies**), not completed-original `retire`.
See [scope, confirmation and limitations](docs/ABANDONED_COPY_CLEANUP.md).
Legacy outputs without pre-write ownership evidence and mixed filename-encoding
namespaces remain protected; this worktree implementation is not deployed.
