# Read/write Pool drive

`rpool mount` (GUI: the **Drive** page) mounts a pool as an online drive. There
is one drive mode: a virtual drive with automatic pool sync (metadata family
`events-v6`). The file list comes from the pool's synchronized metadata; file
bytes are downloaded and verified on demand; writes land in a local spool and
are uploaded as verified pool archives in the background. Several PCs can mount
the same pool, each with its own workspace. No coordinator PC, metadata server
or shared folder is needed.

An application save is a **local** acknowledgement, not proof that the cloud
copy is complete. For the write path and its durability points see
[MOUNT_WRITE_ROADMAP.md](MOUNT_WRITE_ROADMAP.md); for the native frontends see
[NATIVE_MOUNT_CRYPT_PLAN.md](NATIVE_MOUNT_CRYPT_PLAN.md).

## Quick start

On macOS with macFUSE installed, this release requires **Mount read-only**
or `--native-read-only` for native mounts, including `auto`. See the
[copy warning](#macos-copy-warning) before using a writable drive.

For an existing WebDAV/NFS profile, use **Drive → Browse once with macFUSE
(read-only)**. This starts a native session with the selected workspace and
target without saving the temporary access mode or changing login consent.
Close any conflicting session and resolve listed archive imports first. The
read-only restriction applies to OS file access, not to startup metadata
updates or cache recovery. The button does not silently fall back to NFS.

`rpool doctor --native-only [--json]` checks this build and driver detection
without opening a pool, reading its configuration or mounting a drive. The
installed files, loaded kernel module, FSKit activation marker and write
policy are separate signals. A missing positive signal does not prove the OS
rejected a driver. A DLL load is not a WinFsp I/O test. This command is
separate from `--local-only` and `--bundle`.

```text
rpool mount --pool mypool --workspace /persistent/rpool/pc-a --mountpoint /mnt/rpool [--pool-worker PC-A]
rpool mount --pool mypool --workspace C:\RPool\pc-a --mountpoint R:
```

- `--workspace` holds local metadata, the write spool and caches. Use a
  persistent folder (never a temporary one), one per PC and pool. Never copy an
  active workspace to another PC.
- `--mountpoint` is an unused drive letter on Windows, or an existing empty
  directory outside the workspace on Unix.
- `--pool-worker` is the PC name shown in conflict copies. Without it RPool
  generates and saves a `pc-…` name for the workspace.
- `--stop-file PATH` requests a clean stop when the file appears (remove it
  before the next start). `--interval-seconds` (default 30) sets the delay
  between background sync passes.
- `--sync-only` synchronizes pending local changes and cloud metadata once
  without mounting. `--capacity-only` refreshes capacity and exclusion warnings
  without mounting or uploading. `--status-file PATH` writes a machine-readable
  capacity snapshot for the GUI.

Requirements: rclone v1.64.0 or newer (v1.74.3 recommended; `rpool doctor`
checks it). WebDAV mounts need WinFsp on Windows or FUSE on Linux; on macOS RPool
uses `rclone nfsmount` with the built-in NFS client (no macFUSE). The native
`fuse` frontend on macOS needs macFUSE instead. RPool does not
install system drivers. A running child process alone is not treated as a ready
filesystem; startup times out after 30 seconds.

### macOS copy warning

On a writable native macFUSE mount, a macOS file copy that includes extended
attributes can fail with **Operation not permitted** after the destination is
created or truncated. Even if the copy reports failure, an empty file can
become the current published revision. This was reproduced on macOS 27 with
v2.27.0 and an early 2.28.0 development build using `fcopyfile` and a synthetic source with
`com.apple.provenance`. It is not a result for every file or a Finder GUI test.

In 2.28.0 the native macOS mount must be explicitly
read-only. A writable `fuse` request or `auto` selecting macFUSE is rejected
before opening the workspace, **not** retried via WebDAV. This also applies
to additional and login mounts. Existing settings are not converted. This
is a precaution for both native backends, not a fix for attribute copying.
An explicit `dav` choice or `auto` on a Mac without macFUSE retains the old
NFS path; this does not establish the safety of copying attributes there.
Read-only covers OS file access. Startup can still update local metadata,
recover a previous cache or reconcile pool membership. Check pending uploads
and close the workspace before changing how it is opened.

Do not enable `auto_xattr` as a workaround: AppleDouble metadata can remain at the old name after an in-app move and attach to a different file that reuses it.

On earlier builds avoid overwrites on writable macFUSE. For regular files,
unmount first, then open the **writable primary workspace** in File Explorer
(it inherits the saved access mode). Use **Add files** with a **new name** and
verify the result before retiring a source. The app checks content and refuses
replacements; it is not a backup of macOS metadata. This is guidance, not an
automatic change to mounted drives. Do not remove security attributes or retry
a failed overwrite blindly. Check **Versions…** and, when available, use
**Save selected version as a local copy…** in a separate folder before any
restore or cleanup. Availability depends on retention and surviving data.

Removed options (v3 shared roots, v5 bounded shared, v7 peer snapshots, "this
PC only" retention, the full local replica, `--virtual-drive`, `--pool-sync`)
are rejected, and workspaces created by those modes do not open: create a new
workspace.

## Mount selected pools at login

In the GUI, open **Drive**, select a pool with an existing local workspace,
and choose **Mount at login → Enable for this pool**. You can opt in to more
than one pool. This is off by default and applies only to your desktop user
on this PC. Enabling or disabling does not mount or unmount anything now.

On the next login, RPool opens and tries each approved pool once after a
short grace period. It uses the saved workspace and drive letter or mount
folder. It does not replay queued archive imports, start a duplicate mount,
or silently pick a different mountpoint. Read-only profiles still require a
native frontend. Review the Drive page and mount log if an attempt fails,
then use the usual **Mount** button to retry. An existing session or drive
letter is never forcibly replaced. A pool mounted at login must be unmounted
before mounting that same pool again from another workspace. If a pool
migration requires switching the workspace, use **Mount** manually; RPool
does not switch it at login. A leftover mount lease from an unclean shutdown
also requires a manual mount.

This uses Windows user startup, macOS user LaunchAgents, or Linux desktop
XDG autostart (which your desktop environment must support). It is not a
boot service and cannot run before your desktop login. The OS may disable
startup apps separately. Keep both RPool executables in a stable folder;
after moving or upgrading them, use **Approve again** from the new copy.
Reapprove the pool if its saved target, access mode, or destinations change.
Custom RPool/rclone config-directory overrides are not supported by this feature.

## Frontends

`--frontend auto` (default) uses RPool's own filesystem frontend where the build
and workspace support it, otherwise rclone mount over RPool's loopback WebDAV
server.

| Frontend | Platform | Notes |
|---|---|---|
| `fuse` | Linux, macOS | Native, over the filesystem core; `fsync` and the last `close` are the local durability points. On macOS it needs [macFUSE](https://macfuse.github.io/) (loaded at runtime, so builds and Macs without it still work and `auto` uses WebDAV). The kernel backend is tried first (it requires OS authorization). The FSKit backend (macFUSE 5+, macOS 15.4+) is used only when the kernel backend fails and macFUSE's FSKit extension is enabled (System Settings > General > Login Items & Extensions > File System Extensions): while it is disabled macFUSE waits forever instead of failing, so it is not tried. Each attempt waits at most 30 s; an attempt macFUSE never answers ends the mount process (no WebDAV fallback at that mountpoint). macFUSE ejects a drive when one request stays unanswered longer than its `daemon_timeout` (60 s by default), so RPool mounts with `daemon_timeout=600`: reads, writes and resizes, which may wait for a cloud download, reply from worker threads and get `ETIMEDOUT` after 480 s while the download continues (open the file again later); other requests on the volume do not wait for them. A Finder eject stops the mount normally. A volume left behind by a killed mount process (it answers "Device not configured") is removed by the next mount. Mounted with `volname=<pool>`, `noappledouble` and `noapplexattr` (no `._*`/`.DS_Store` files or `com.apple.*` xattrs reach the drive); xattrs are refused cleanly. RPool 2.28.0 rejects writable macFUSE before startup, including `auto` when it selects macFUSE. A read-only native startup failure never switches to WebDAV. Verified with macFUSE 5.4 (kernel backend) on macOS 27 with local test remotes; the FSKit backend is untested. |
| `winfsp` | Windows | Native, same core; needs WinFsp installed (DLL is delay-loaded). CI uses a disposable mounted-I/O fixture, not an interactive desktop session. |
| `dav` | all | rclone mount/VFS (`--vfs-cache-mode full`, 60 s write-back) over the authenticated loopback WebDAV server. The macOS choice without macFUSE (`rclone nfsmount`). |

`--native-read-only` mounts a native frontend read-only, without DAV fallback.

With WebDAV, rclone waits 60 seconds after a file closes before writing its VFS
cache back to RPool, which combines rapid close/reopen writes. Until then the
write exists only in rclone's VFS cache: keep that cache. After a crash, the
next mount imports complete dirty VFS-cache entries as ordinary pending writes;
anything it cannot import safely is kept in `recovered-native-cache/<id>` and
reported, never deleted (Drive page: recovered-cache panel with **Copy path**).
On macOS a native NFS shutdown that exceeds the grace period leaves rclone
running and keeps the mount lease rather than killing the server during kernel
I/O; inspect the OS state before recovering such a workspace.

## Pool sync

Each PC publishes immutable, content-addressed metadata records to every
configured pool destination:

```text
<configured-pool-root>/.rpool-sync/events-v6/<pool-name-hash>/events/<event-hash>.json
```

- The namespace is stable for the same pool name at the same destinations;
  remote order and adding a destination do not change it. **Renaming the pool
  changes the namespace.** Every PC needs the same portable pool/remote
  configuration pointing at the same encrypted data and keys.
- Incoming records are merged by ancestry, not by arrival time or PC clocks.
  Parents publish before children. Downloaded metadata also repairs missing
  replicas.
- Local spool is released only after verified publication to **every**
  metadata destination. An unavailable destination blocks synchronization and
  startup instead of being read as an empty namespace.
- At startup the mount fetches the cloud metadata it needs before opening the
  drive, without first draining uploads. Capacity queries and write-back run in
  one background worker after the mount is ready.
- A new PC reads the newest metadata checkpoints plus the newer records in
  pages. `rpool pool compact` and the mount maintenance loop write checkpoints;
  deleting covered records needs a one-time `--enable-deletion` opt-in and a
  grace period. See [METADATA_COMPACTION_DESIGN.md](METADATA_COMPACTION_DESIGN.md).

### Upgrade a shared pool to 2.25.0

Bring all PCs sharing the drive to 2.25.0 before using the new Explorer and
conflict features. Older clients can stop syncing on case or file/directory
collisions that the upgraded drive displays separately. Do not use a downgrade
as recovery for a pool containing experimental move tags. Keep
`RPOOL_MOVE_LINEAGE_POOL` unset on operating and mixed-version pools.

Before the first PC folder backup to a pool, upgrade any PC that may run
pool migration. Do not run `--minimal-transfer` on these backup archives,
especially with older clients that do not have the backup guard.

### Conflicts

Concurrent edits of the same base keep the common original at its path and
**both** edited heads as `stem_Worker+a-<revision-id>.ext`; the revision suffix
keeps two PCs with the same name apart. Concurrent creation has no original;
mixed delete/edit groups show the delete request. The Drive page shows
**Pool sync · N conflict groups** with original paths, candidates and **Copy
path** buttons (after sync exits: the last snapshot, not a live view). There is
no automatic content merge; all variants are preserved.

For one shared-drive conflict between published edits of the **same file**,
choose the desired revision in the Explorer's **Versions** panel and use
**Use selected version as canonical…**, or preview and explicitly confirm:

```sh
rpool drive resolve --pool <pool> "docs/report.txt" --take <full-revision-id>
rpool drive resolve --pool <pool> "docs/report.txt" --take <full-revision-id> --confirm <preview-token>
```

A writable native mount on this PC must be running. Preview shows the exact
selected revision and the edits that will leave the visible conflict list.
Preview reads the mount's already observed metadata. Wait for pending writes
and for all candidates to be acknowledged on the metadata replicas, and close
the affected files before confirming. Apply refreshes and rechecks the exact
conflict. A changed mount or conflict invalidates the preview. The chosen contents become a new
revision. This command does not purge old versions, but the pool's retention
limits can make unselected copies eligible for cleanup right away. Save any
copy you need to keep before confirming. The receipt confirms local storage, not publication
or synchronization to other PCs. An unseen late edit or another PC's
concurrent resolution can appear as a new conflict. Delete-versus-edit,
case/structural path collisions and cross-path move conflicts are not
supported by this command. **Restore as a copy** does not resolve a conflict.

File lists refresh on synchronization. Open handles keep their revision.

#### WebDAV revision reads

Once a DAV read without an exact revision pins a file, a subsequent
unconditional GET that reaches the server for a different revision at that
path returns HTTP 409. This protects independently requested ranges from
mixing revisions. Publishing the exact local image already pinned for that
path keeps the pin on those verified bytes as its ID changes. A different
write cannot replace that pin. rclone/NFS may surface an I/O error on a cache
miss, or serve already-cached bytes from the old revision without contacting
the server.
Closing and reopening the file alone does not reset the RPool session pin.
Close readers and finish pending writes, then cleanly remount the **same
workspace** before opening the changed file again. Do not clear spool or cache
data to bypass the fence. The app's existing **Copy to this PC** of a published
revision can obtain a separate verified local copy without reading through the
mount.

An authenticated, revision-aware DAV client can use HEAD to learn the current
strong ETag, then use exactly that single ETag in `If-Match` on GET (including
each Range request). If the selected revision changed, GET returns 412 without
body file bytes. Wildcards, lists, weak ETags and If-Range alone do not release
the unqualified fence. This path does not change any other read pin or the
edit base. It does not resurrect removed versions.

An upstream shard or local spool read failure is distinct from a 409/412: it
may abort a response whose headers were already sent. Verify the completed
length and integrity before using the file.

### Incremental uploads

An edit can reuse unchanged remote data of its captured parent revision: plain
archives reuse unchanged shards, Reed-Solomon archives unchanged groups. This
requires equal file size, shard size and coding, and a parent produced by this
workspace's own upload record; other edits (and Resilient placement) use a full
upload. Reused objects are verified, and borrowed objects are never
overwritten. This reduces repeated uploads, not retained revisions.

### Trash, versions and rollback

Deleting or overwriting a file never erases cloud data. `rpool drive trash`,
`rpool drive versions`, `rpool drive rollback` and `rpool drive retention`
(GUI: File Explorer, Storage › Pools › Trash & versions) list deleted files
and earlier revisions and restore them as new revisions — mounted, unmounted or
from the cloud without a workspace. Purge and expiry hide entries; reclaiming
the data is described in [DRIVE_HISTORY_DESIGN.md](DRIVE_HISTORY_DESIGN.md).
Provider drain with `--delete-source` is rejected for drive archives.

### Empty directories

Empty directories are local to the PC that created them; a folder reaches other
PCs once it contains a file.

## Local disk: caches and spool

Independent limits (GiB = 1024³ bytes):

| Setting | CLI | Default | Behavior |
| --- | --- | --- | --- |
| Clean shard cache | `--cache-gib` | 10 | Verified shards, least recently used evicted first. `0` rejects uncached reads. |
| Native OS cache target | `--vfs-cache-gib` | 10 | rclone's VFS cache; open/dirty files may exceed it. |
| Keep disk free | `--cache-min-free-gib` | 2 | rclone free-space target, not a reservation. |
| Pending write spool | `--spool-gib` | 64 | Pending writes incl. partial ones; growth fails safely at the limit. |

These are not one aggregate limit: the caches are separate copies and the spool
adds to both. Upload staging, metadata, recovery exports and other applications
need more space. Reading evicted content downloads and verifies it again, so it
is not available offline. A working set larger than the shard budget is refused
with an error that names the budget.

Uploaded writes **automatically release local spool space** after their metadata
is durably committed and published, no open reader or writer needs the local
image, and the image passes an integrity check. Local reclamation runs on mount
startup and retries in the background without waiting for the network publisher.
A shared mount refreshes its read-only migration check when needed and defers
reclamation if it cannot verify that the pool generation is still active. A locked or damaged image never prevents other eligible images from getting
reclaimed. If a mount stops first, the next mount retries; pending, partial,
unpublished, and unverified writes are never discarded. The clean shard/read
cache is a separate budget and is not cleared by this process.

Settings apply to the next mount. In the GUI they are saved per pool on this PC
together with the workspace, mountpoint and PC name; switching pools on the
Drive page never stops another mounted pool.

Keep the whole workspace (`.rpool`, spool, caches) on reliable local storage. It
contains plaintext; use OS disk encryption where needed.

## Recovery and maintenance

Restart the **same** workspace and mountpoint to replay pending work. Do not
delete `vfs-cache`, `spool`, `dav-identity.json` or the mount identity files. A
corrupt primary namespace fails closed instead of silently reverting.

- `--recover-spool` (Drive page: **Export recoverable spool**) copies sealed or
  partial spool files to `recovered-writes/` with receipts naming the original
  paths. It does not mount, upload or rewrite metadata. Writes that exist only
  in rclone's VFS cache are recovered by the next mount, not by this export.
- `--cleanup-cache` (**Trim clean cache**) trims verified clean shards and
  committed spool without readers. Pending, partial and unknown writes stay.
- A lease in `.rpool/mount-process.json` blocks a second mount of the same
  workspace. After a mount that did not stop cleanly (crash, killed process,
  reboot), the next start reopens the workspace by itself once no rclone
  process of it runs and no volume of it is left; its unsent saves are
  recovered from the VFS cache. If an error still names the lease, first
  confirm in the OS that no rclone process or mount uses the workspace; only
  then remove **that file alone**. Keep `mount-identity.json`, the spool and
  the VFS cache.
- macOS (WebDAV frontend over rclone's NFS server): when that server ends
  unexpectedly, RPool force-unmounts the volume it leaves behind, so Finder
  and other apps get errors instead of hanging until a reboot. An eject in
  Finder (or macOS "Disconnect") stops the mount; mount again to continue.
  File locks stay local to the Mac (`locallocks`). Reads of files that are not
  cached yet wait for the cloud download, and rclone's NFS server answers one
  request at a time, so Finder can stall (macOS may report the server as not
  responding) until such a download finishes.
- Unmount cancels remote operations and stops the mount without a full sync;
  pending spool and uncertain uploads are kept and reported, never shown as
  uploaded. Use `--sync-only` to finish replication without mounting.

A workspace (including overlapping parent or child paths) and a mountpoint can
only be used by one mount at a time. To mount the same pool again in the GUI,
choose **Add mount** on a running manual connection, then choose a different
workspace and an unused drive letter or mount folder. Use a separate workspace,
not a copy of a live workspace. An additional connection does not replace the
saved connection or create another login approval. Show or unmount an individual
run from **Mount sessions**; external mounts cannot be stopped from this list.
A graceful unmount requests a stop; it does not mean all writes reached the cloud.

### Reading the status before unmounting

Save and close files first. **Drive**, **Monitoring** and `rpool mount monitor`
distinguish two outgoing stages and one independent incoming check for each mount:

- **Transfer queue** counts pending local writes and deletions, not unique
  paths. A deletion may have no upload bytes.
- **Awaiting remote publication** counts local file and folder changes whose
  metadata publication has not yet been confirmed for all required replicas.
  This can remain nonzero after the transfer queue empties. The last successful
  uploader pass (`last_sync_unix` in JSON) is not a publication receipt.
- **Incoming metadata** is this workspace's last complete remote file-list
  refresh. It does not check the bytes of every file or any other PC. A real
  scan with no changes counts; reading a cached list, waking the uploader,
  finishing a transfer or publishing a change does not.

These are snapshots, not a check of open writes, the OS/WebDAV cache, remote
health or what another PC has received. An unavailable or stale sample is not
zero. Older monitors can report queue data without `publication`. In JSON,
`publication.unpublished.file_changes` and `folder_changes` refer to the same
sample as `queue`; `publication.mount_id` identifies the registry run.
If either outgoing stage is pending or unknown, keep the same workspace and its cache.
Restart that connection or run **Sync now** with that workspace to retry, then
check the destination PC separately. Unmount does not wait for publication.

In `rpool mount monitor --json`, the per-mount `delivery` object separates
`pending_file_data` (sealed writes and deletions), `unpublished_events`
(file and folder changes), and `peer_receipt` (`unknown`: no peer ACK).
`delivery.sampling.state` is `sampled`, `busy` or `unavailable`. A `busy`
observation is **not** a fresh count. The CLI may show the age of the last
valid figures and an optional `namespace_busy` note for the same mount run.
Old samples still expire after 10 seconds. A temporarily busy writer does
not stop the sampler or turn unavailable figures into zeros.

The desktop reads this notice on the monitoring worker, not the UI thread.
While the same run is busy, Monitoring and the dashboard show elapsed time;
the previous counts do not contribute to live totals or to the Drive card.
Wait for a new sample, not a second move. A local zero does not acknowledge
delivery. Check the destination and the last successful list refresh on the
receiving computer independently.

For a mounted workspace the sender now takes its outgoing file and local
folder scope together. A second move made during a long publication pass
cannot publish its folder changes in that pass ahead of its own files. The
receiving sync lists folders before file events to reduce the opposite race.
This is ordering, not an atomic tree protocol: old clients, partial reads,
delayed listings and untagged moves can still show both locations. It does
not enable experimental device receipts or change existing storage formats.

#### A list that might be out of date

An incomplete pull warns immediately. A missing complete pull, a clock that
went backwards past that pull, or no complete pull for three configured
intervals (at least 60 seconds; normally 90 seconds) also warns. A slow scan
can trigger this warning even without an error. This is different from a
monitor sample older than 10 seconds: that sample is **unavailable**.
The last complete refresh stays visible through failures and retries. A later
complete pull clears the warning. A pull that started earlier cannot clear a
newer result. All of this is per open drive, not durable history.

`rpool mount monitor --json` adds optional `status.reception` on registered
mounts. It contains `interval_seconds`, `last_success_unix`,
`in_progress_since_unix` and optional `failure` (`since_unix`, `consecutive`,
`partial`, `issues`). Partial means the ordinary reader could continue with
usable data but could not process all listed records. The failure series counts
accepted incomplete rounds, not individual network calls. `issues` describes
the latest incomplete round, not every provider's health. A required listing
still stops at the first failure. `replica` is one-based in the workspace's
bound metadata roots, and `remote_row` is a one-based reference to `remotes`
only when the alias matches uniquely. A missing field in an older client is
not evidence of success. A new mount starts with a new observation.

If the initial required scan fails, the mount does not open. The GUI can
show the failed store number and reason using a private, run-specific startup
notice. HTTP 403 alone does not identify a permissions error or prove a rate
limit. Check access and provider notices; do not remove a destination or
reset the workspace to silence the warning. No new automatic retry is implied.

When the same pool has multiple workspaces mounted, pool-only history requests
require an explicit workspace and the GUI Explorer does not guess a local
workspace. Use CLI and GUI binaries from the same release on this PC: an older
tool may silently select the first mount in a pool. Physical drive cleanup and pool changes are deferred while an
additional GUI mount runs or an unsettled tracked workspace still has local
writes, unreconciled cache data, or cannot be verified. Reopen and sync the same
workspace, then unmount it cleanly before retiring its folder. A proved-clean
closed workspace no longer blocks maintenance; a clean read cache is not a write.
Login mounts still exclude another local mount of
their pool. `rpool mount monitor` lists registered mounts and their traffic; on
Windows a reused PID no longer proves that the old mount is active. An uncertain
legacy registration can still reserve its resources.

## Changing the pool

- **Layout changes** (shard size, K/M, placement, worker/retry): the next mount
  uses the new policy. Uploads already pending finish with their recorded
  layout first; the mount reports the deferral.
- **Membership changes** (accounts added/removed): unmount, then **Apply pool
  changes** (`rpool mount --pool P --workspace W --apply-pool-changes`). It
  verifies current files, visible conflicts and sealed pending writes into a
  fresh metadata generation, keeps the pool name and workspace path, and keeps
  the original workspace data in a sibling backup. It does not mount; mount the
  same workspace afterwards. Other PCs keep the old generation until they apply
  too. `--recovery-reprocess-plan PATH` supplies completed Reprocess results for
  files whose old account is gone. Nothing in the cloud is deleted.
- **Moving the stored data** to the pool's new policy for every PC: `rpool pool
  migrate plan|run|adopt` migrates archives and the drive and publishes a new
  drive generation that every PC opens. See
  [POOL_MIGRATION_DESIGN.md](POOL_MIGRATION_DESIGN.md).

## Recover after losing an account

`--account-recovery-from` copies locally known recoverable files into a **new,
differently named** pool and workspace, leaving the source untouched. It does
not mount.

1. Stop the original mount. Keep its workspace, rclone remotes and cloud data.
2. In Pools, save the remaining accounts as a new pool. Select it with a new
   empty workspace.
3. Run recovery from the original workspace. Name failed accounts by rclone
   remote alias (`--recovery-skip-remote failed-crypt`, repeatable). Optionally
   reuse a completed Reprocess plan (`--recovery-reprocess-plan`); originals
   are matched by manifest fingerprint and completion receipts, never by name.
4. Read `account-recovery.json` in the destination, then mount the destination
   normally. Resume an incomplete recovery with the same source and destination.

```powershell
rpool mount --pool recovered-pool --workspace C:\RPoolRecovered --account-recovery-from C:\RPoolOriginal --recovery-skip-remote failed-crypt
rpool mount --pool recovered-pool --workspace C:\RPoolRecovered --mountpoint R:
```

The source is its locally known view, not a fresh cloud listing. Files never
synchronized to it, earlier versions, partial writes and dirty VFS cache are
not declared recovered; an unavailable file is a reported failure, never an
empty file. No account is deleted and an authentication error is never taken as
proof that data is absent. Recovery costs transfer, destination capacity and
temporary local space.

## Importing data

- `--import-from REMOTE:PATH [--import-to FOLDER] [--import-batch-gib 4]
  [--import-conflict skip|rename]` copies a tree stored with plain rclone into
  the drive and uploads it as pool shards. Unmount first; it does not mount.
  The source is only read. Uploads run every batch, so local disk holds one
  batch. Existing drive files are skipped (or imported as `name (imported
  N).ext`); names the drive cannot store are listed. A journal in
  `.rpool/imports/` makes reruns resume without duplicates. Modification times
  are not kept. GUI: Drive page, Import.
- `--manifest FILE` (repeatable) adds archives made with `rpool put` to the
  drive at the next mount or sync; pool membership is never inferred. Remove
  the arguments after importing.

## Capacity and placement

See [POOL_CAPACITY.md](POOL_CAPACITY.md). Mount write-back queries real account
quotas; missing, contradictory or stale results are reported separately, and
zero free means full, not unknown. The drive reports known namespace usage and
**zero additional free space** while capacity is missing, expired or being
refreshed; Windows Explorer's "1 PB free" is rclone's unknown-quota fallback,
not the pool's capacity. Values are logical estimates after coding, placement
and pending reservations, not a sum of provider quotas. Usage counts live files
plus sealed pending changes, excluding parity, history and caches.

Declare accounts that share a quota or fail together (account identities
editor in Storage › Pools, or `--capacity-domain backing=account` and
`--failure-domain backing=group`). These are user declarations, not proven
identities. Without declarations, unresolved accounts conservatively share the
smallest reported budget; once some are declared, undeclared accounts are
excluded until mapped. Capacity uses the same allocator as uploads
(round-robin, free-ratio, resilient, capacity-first); the simulation is capped
at 262,144 shards and then reported as a lower bound.

## Live file versions in File Explorer

### In-app workspace

Select **File Explorer → pool → Open workspace…**. Review the local folder,
clean shard cache and pending-write limit. Use the same primary workspace as
Drive, or choose an empty dedicated local folder for a new connection. No
drive letter, mountpoint, OS filesystem driver or DAV/NFS server is needed.
One app workspace can run at a time. Opening resumes queued writes and sync
unless the existing profile is read-only. A read-only session requires an
existing workspace and pulls metadata only. Startup requires a successful
remote metadata refresh. The separate OS VFS cache is not mounted or reused.

An OS mount and the app-only worker cannot own the same pool at the same time.
An existing writable native mount can still serve the Explorer instead. Close
the app workspace before mounting that pool, changing drive history or using
stopped-workspace tools. Closing preserves pending writes; it does not prove
other PCs have received them. Stale OS leases, dirty/unverified DAV state and
unresolved recovery or pool transitions can prevent opening. They are not
force-cleared by the Explorer.

Use **Add files…** or drop regular files into a writable workspace and review
the destination. Folder creation, rename/move and checkpoint requests use the
same no-replacement, session and revision checks as a writable native drive.

Double-click a current published file, press **Enter** or choose **Open file**.
Review the pool, file, author, size and digest. **Prepare verified copy** may
download content. The app workspace uses its verified clean cache; without it
the Explorer can prepare an exact copy through the cloud. A stale listing,
conflict, pending version or incomplete remote evidence is not launch authority.
After preparation, choose **Open with default app**. Nothing opens when the
listing loads or the download finishes. Only selected nonempty documents
and media up to 8 GiB can be opened. Programs, scripts, shortcuts, installers,
application bundles and extensionless files are not supported. Name, format,
file identity, hash, OS permissions and security policy can prevent opening.
Integrity checks do not scan for embedded active content or guarantee safety.
Only open files from trusted sources. A private plaintext copy can stay in
your OS temporary directory after a handoff or an uncertain OS response.
Edits to it **do not sync back**. Use a deliberate export for editing.

Open **File Explorer** from the sidebar, choose a pool, and select **Versions…** for a file.
While the pool is mounted here the Explorer follows this PC’s last applied
metadata, even if an application still has an older file open. A peer save
appears after that PC publishes it and this mount pulls it. For an unmounted
pool, File Explorer periodically reads cloud metadata; use Refresh to check now.

The Explorer shows outstanding local saves and distinguishes a common
original from concurrent branches; different branches do not have one
unique latest version. You can save an exact published revision or conflict
branch to a folder you choose on a supported local filesystem, without
reopening or replacing your edit. Existing files are never overwritten.
On Windows and macOS, choose a local folder on the same volume as your user
temporary directory, so the verified copy can be published without exposing
an unfinished file.
Select a file or drag it to **Copy to this PC** inside the Explorer. Refresh
the version history explicitly to see any older entries after the file changes.
To copy regular PC files into the current drive folder, open it in File
Explorer, use Add files or drag files into RPool and confirm the shown pool,
workspace and folder. A current writable app workspace or native WinFsp/FUSE
mount is required. Links and folders are excluded; existing names are
skipped, and successful copies are queued for background synchronization.
Use **Queue local files…** instead to review files for an archive upload.

On Windows, for an unambiguous published file use **Prepare Windows
Explorer drag…**. Once verified, drag the displayed handle into a folder in
Windows Explorer. This copies the chosen version without moving the RPool
file. The earlier **Save local copy…** action remains available (including for
explicitly selected conflict versions).

This does not live-reload another application, merge edits, or change Windows
Explorer or file associations.

### Folder version checkpoints

Open a folder in a writable app workspace or native mount and choose **Named checkpoints…**.
Choose the current published versions of the files to save (up to 128), and
give the checkpoint a name. The list omits conflicting, pending and
unpublished files. A checkpoint stays on this PC and is bound to the same
workspace and drive generation. It does not pin content against retention or
purge, and does not infer a batch from file times.

Choose a saved checkpoint to compare its exact revisions with the current
ones, then confirm the switch. Only the selected, still-present files in the
same history change; other files and directories are not removed. A moved,
missing, conflicted, unavailable or changed target stops the switch. Close
files being switched before applying. RPool verifies all selected data and
keeps a sealed local copy of altered files before saving the switch in one
namespace transaction. This needs local spool space; the normal uploader
publishes the restored content. Earlier versions stay in history. A delete
and recreate breaks the history chain; an overwrite recorded as a normal edit
at the same path is treated as part of that history. This is not a backup.
The other PCs update through normal background synchronization, not
at the same instant. If the apply result is uncertain, refresh the drive and
check the result before trying again.

### Reviewed multi-file deletion in the in-app workspace

Open the writable app workspace without an OS mount. Clear search, then use
Ctrl/Cmd or Shift to select **2–64 published files in one folder**. Review
the pool, count, paths and revisions, then confirm only if they match your
intent. Cancel does not send a request. There is no directory recursion,
Delete-key shortcut, automatic splitting or fallback to a native mount.

The workspace checks the whole selection again and stores the individual
deletion intents together in a single durable namespace save. This affects
other PCs during subsequent sync, **not** atomically across devices. It does
not purge stored objects; retention and cleanup rules still apply. Restore is
not guaranteed. A changed generation, conflict, moved or unconfirmed revision,
stale read base or busy file can block the entire operation. If the outcome
is uncertain, reopen and check the listing before making another request.
Ordinary Finder, File Explorer and FUSE deletion requests stay independent.

File opening still requires a separate confirmation. Cancel revokes the
private staging slot, with checks between read chunks and at publication.
An in-progress provider call may finish before cancellation takes effect.
Files possibly handed to the OS are preserved, not silently written back.

### File Explorer navigation and file work

- A file shows this listing's observed publication state. **Published** is
  not a confirmation that other PCs have applied the version. Import review
  and results explain individual exclusions, duplicate names and failures.
- Use **Ctrl+L** (Command+L on macOS) to go to an exact drive path; pasting a
  file path opens its parent and selects it. Back and Forward restore search
  terms, search scope, selection and scroll position.
- Ctrl/Command-click toggles selection; Shift-click selects a range in the
  current sort order. **Save selected local copies…** pins the selected IDs,
  asks for a destination once and never replaces existing names. A mixed
  selection can include files without an unambiguous published version;
  those are skipped and appear in the per-file result. Cancelling does not
  remove copies that have already been saved.
- **New folder…** creates a folder in a writable workspace under the
  drive root or an established folder, without replacing an existing entry.
- Select one file or folder and use **Rename or move…**. Edit its exact
  destination path in this pool and confirm. A writable workspace is
  required. Close open source files first and wait for pending or conflicting
  entries to settle. The mount checks the confirmed listing and does not
  replace an existing file or folder. This is not a distributed reservation:
  another PC can still publish an unseen conflict, which is preserved by sync.
  Changes are saved locally before background replication. Refresh and check
  the drive if the mount cannot confirm the result.
- **Roll back by date…** is a separate folder or drive operation and can
  put newer files in Trash. Named checkpoints report selection blockers
  and leave all nonselected files in place. Ready means eligible for data
  verification, not that verification or cross-PC synchronization finished.

### Concurrent path conflicts and move lineage

Upgraded readers place case and file/directory collisions at distinct,
deterministic display paths without rewriting events or replacing either
file. Sealed local writes keep their spool, observed ancestry and receipt;
their portable name can change when a conflicting listing is applied.
An unsaved writer remains attached to its original bytes but cannot hide a
different file or directory that just arrived. Its conflicting display name
becomes available after a successful seal. A WebDAV write with a saved read
base for an unrelated file is rejected; refresh and read the intended file
before retrying (remount if the session still fences reads at that name).
This is eventual synchronization, not a lock or a promise that other PCs
have already published any edits they still hold locally.

**Large directory moves.** A quiet, committed tree can be moved locally by
reusing the existing content references. Changes are prepared together and
saved as one namespace update, not as individual visible moves. If that
snapshot changes during preparation, refresh and review the destination.
After an uncertain save, reopen and inspect both paths before doing anything
else; do not repeat a move just because its caller timed out.

Publication still sends separate immutable records. In each metadata family
ready additions are processed ahead of ready removals, with parents first.
Folder receipts are saved in bounded batches only for records verified on
every required replica. During partial delivery another PC may still show
both paths or an incomplete tree. File events and empty-folder records are
not one network transaction. Never clean up apparent duplicates based on a
partial listing; compare the receiving workspace after it has refreshed.

**Experimental move lineage is off by default.** On an isolated test pool
with updated clients only, set `RPOOL_MOVE_LINEAGE_POOL` to that exact pool
name before launching the mount. Supported no-replace native moves of
quiet, already committed cloud files publish the source/departure and exact
destination revision under one operation ID. Eligible folder moves group
their file members; empty-folder records retain their existing semantics.
Updated readers don't apply either half until all file members arrive. An
unambiguous late old-path edit is preserved as a named branch at the current
move destination, not used to replace that file. Ambiguous moves and deleted
destinations keep the old-path conflict instead.

Older clients reject move-tagged records and may reject structural collision
sets even in the old event format. Removing the environment flag stops new
tags; it does not erase existing tags or make the pool safe to downgrade.
Do not opt in a production or mixed-version pool without separately testing
the rollout. Pending/local-image moves and other ineligible variants keep
their existing write behavior and are not marked as grouped moves.

## Limits

- Pool sync is eventual synchronization, not distributed locking or
  cross-PC open-handle coherence.
- Payload history accumulates until reclaimed (see
  [DRIVE_HISTORY_DESIGN.md](DRIVE_HISTORY_DESIGN.md)); quota is not reserved
  across PCs.
- Windows needs an exact-build WinFsp run; cross-compilation is not a driver test. macOS offers native read-only browsing and a separate WebDAV over NFS route.
  Multi-client simulations use Docker FUSE end-to-end scripts
  (`scripts/linux-docker/`) and synthetic tests, not by long-running cloud use.

References: [rclone mount](https://rclone.org/commands/rclone_mount/),
[VFS file caching](https://rclone.org/commands/rclone_mount/#vfs-file-caching).
