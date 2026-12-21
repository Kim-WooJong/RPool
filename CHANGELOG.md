# Changelog

## 2.32.1 — 2026-12-22

- **Optional automatic updates only.** In Settings → General → Software updates, choose Off (default), notifications or automatic staging. The GUI checks the public release catalog when idle, normally once a day. No pool credentials or pool data are sent.
- **Install this release manually once.** Extract the complete platform archive into a new, private, writable local folder. Keep `rpool`, `rpool-gui` and `rpool-update.lock` together. Do not install individual `.bin` or `.proof` files; they are updater inputs. [Installation and recovery](https://github.com/Kim-WooJong/RPool/blob/v2.32.1/docs/UPDATES.md).
- **Future compatible 2.x releases:** verify the publisher signature, version, target, expiry, length and SHA-256. Staging never stops a running mount. Close all managed processes normally and reopen with `rpool-gui` to apply the verified engine. A major upgrade still requires manual installation.

## 2.32.0 — 2026-12-21

- **One file, many locations.** Create [shared file links](https://github.com/Kim-WooJong/RPool/blob/v2.32.0/docs/FILE_LINKS.md) in Explorer. Follow a file across ordinary published edits and supported file or folder moves, or keep a link fixed to one revision. Moving or removing a link changes only metadata, not the original. An uncertain history, conflicting heads or deletion followed by re-creation never authorizes guessing by name or hash. Links are not backups or OS shortcuts.
- **Organize with control.** Compare likely versions and exact duplicate groups, review file type, project and year, optionally inspect selected text locally, and undo eligible labels from a reviewed batch. No automatic deletion or merging. [Guide](https://github.com/Kim-WooJong/RPool/blob/v2.32.0/docs/ON_DEMAND_ORGANIZE.md).
- **Reconcile across devices.** Review [signed metadata observations](https://github.com/Kim-WooJong/RPool/blob/v2.32.0/docs/PEER_RECEIPTS.md), distinguish publication from receipt, and preserve competing edits when resolving conflicts. Neither an empty queue nor a folder receipt verifies file bodies on another computer.
- **Everyday reliability.** Reduce repeated small-file queue scans, bound stream read-ahead, index cache eviction candidates and reserve space for required disk moves before optional balancing. Improve schedule diagnostics, protection against stale conflict approvals and checks before orphan recovery.
- **Upgrade together.** Let all changes finish publishing, close workspaces and unmount before replacing the programs. Use this release on each PC that moves files for following links. Older and unproven moves cannot be reconstructed automatically. No conversion of existing file events, automatic updater or new AI service. Windows restic inspection remains read-only; fixed remote backup transport remains a separate development feature.

## 2.31.0 — 2026-12-21

- **Move large folders with less waiting.** Prepare local changes as a batch, detect concurrent changes before saving and group folder publication receipts. [Mount monitoring](https://github.com/Kim-WooJong/RPool/blob/v2.31.0/docs/MOUNT.md#reading-the-status-before-unmounting) distinguishes a busy workspace, pending transfers and unpublished metadata. Synchronization is still eventual: a second PC can show partial results. Coordinated tree delivery and device receipts are lab-only.
- **Local backup and recovery on macOS and Linux.** Use a separately installed, trusted **restic 0.20.0**. Preview and confirm a local backup, [rehearse an exact restore](https://github.com/Kim-WooJong/RPool/blob/v2.31.0/docs/RESTIC_ASSURANCE.md) to a new folder and review the evidence in the Protection center. A snapshot or an authenticated record alone does not prove a restore. Keep a separate backup and independently protected keys.
- **Review retention without deleting anything.** [Calendar previews](https://github.com/Kim-WooJong/RPool/blob/v2.31.0/docs/RESTIC_RETENTION.md) protect the newest backup and the last successful rehearsal. Space estimates are not guaranteed savings.
- **Opt-in foreground schedules.** [Scoped jobs](https://github.com/Kim-WooJong/RPool/blob/v2.31.0/docs/RESTIC_SCOPED.md) bind local inputs, UTC windows, expiry and size limits. Use `protection schedule --repo REPO status` for these jobs. Older readiness views cannot read scoped policies. No service is installed, no existing job is converted, and no AI backup writer is enabled.
- **Compatibility.** Windows keeps restic inspection only. Fixed SFTP delivery, remote recovery and remote verification are not in the downloads. Close workspaces and wait for both uploads and metadata publication before upgrading. No shared drive format change.

## 2.30.0 — 2026-12-19

- **Use RPool from scripts or an assistant.** Run `rpool assistant capabilities` to discover supported operations. Each request returns one JSON result. Preview incremental folder backups, confirm a plan, check job status, verify an exact snapshot or restore to a new folder. Job IDs and one-use approvals guard against duplicate requests. [CLI guide](https://github.com/Kim-WooJong/RPool/blob/v2.30.0/docs/ASSISTANT_CLI.md).
- **Review changes locally.** The Protection center shows backup previews and local job status. Folder organization can hand off only the shared labels you select. A local receipt is not proof of remote storage or recovery.
- **Safer workspace migration.** When switching to a migrated drive, RPool keeps the workspace locked while it identifies and exports unpublished files. This avoids a second lock attempt interrupting recovery.
- **Backup scope:** the downloads use standard rclone backups. Interrupted transfers cannot be resumed in these builds. The [fixed SFTP candidate](https://github.com/Kim-WooJong/RPool/blob/v2.30.0/docs/WINDOWS_STRICT_BACKUP.md), including Windows support, is source-only for isolated qualification. No automatic remote writes or new background services.
- **Upgrade:** finish pending uploads, close workspaces and unmount before replacing the executables. Keep independent backups and keys. No storage-format migration is needed. Native [macFUSE mounts remain read-only](https://github.com/Kim-WooJong/RPool/blob/v2.30.0/docs/MOUNT.md#macos-copy-warning).

## 2.29.0 — 2026-12-18

- **Organize a folder on demand.** In Explorer or `rpool organize`, review suggestions by type, project, year or a filtered custom label. Select individual published revisions before applying shared labels. No file body analysis, moves, watcher, deletion or new copies. [Guide](https://github.com/Kim-WooJong/RPool/blob/v2.29.0/docs/ON_DEMAND_ORGANIZE.md).
- **Inspect a local restic repository.** The Protection center and `rpool protection restic` list snapshot IDs/times and check structure or all data. Incremental preview is available on macOS and Linux only. Requires a separate trusted restic 0.20.0 executable. This bridge does not create, restore or upload snapshots, schedule tasks or change RPool's backup format. [Requirements](https://github.com/Kim-WooJong/RPool/blob/v2.29.0/docs/RESTIC.md).
- **Upgrade:** finish pending publications, close workspaces and unmount before replacing the executables. Keep independent backups and keys. No format migration. Existing platform and [macOS mount restrictions](https://github.com/Kim-WooJong/RPool/blob/v2.29.0/docs/MOUNT.md#macos-copy-warning) remain in effect.

## 2.28.0 — 2026-12-18

- **macOS compatibility change:** Native macFUSE mounts now require read-only access, including when selected by Automatic or at login. A failed metadata copy on older writable mounts could publish an empty revision. RPool refuses the unsafe mount instead of silently switching to WebDAV. Use **Drive → Browse once with macFUSE (read-only)** or `--native-read-only`. [Copy safety and recovery](https://github.com/Kim-WooJong/RPool/blob/v2.28.0/docs/MOUNT.md#macos-copy-warning).
- **File Explorer without an OS mount:** Open a pool in the desktop app using its persistent workspace and cache. Add files under new names, create folders, move entries, or review a batch of 2–64 published files in one folder for logical deletion. The workspace needs an initial online refresh. Close the OS mount before opening the same pool in the app.
- **Faster local feedback:** The app responds to local request and receipt changes instead of always waiting for the next timed check. Local confirmation and remote publication remain separate.
- **Verified document copies:** Prepare and explicitly open supported documents and media. Programs and scripts are excluded. Edits to the temporary plaintext copy do not sync back; a copy may remain after handoff.
- **Native drive checks:** `rpool doctor --native-only` reports driver detection without opening a pool. On Windows, RPool rechecks occupied or reserved drive letters before WinFsp startup.
- **Before upgrading:** Confirm pending writes have been published, close workspaces and unmount drives. Keep your existing workspaces, keys and independent backups. No storage-format migration is needed. [Desktop guide](https://github.com/Kim-WooJong/RPool/blob/v2.28.0/docs/GUI_WORKFLOWS.md).

## 2.27.0 — 2026-12-17

- **Live performance:** Monitoring → Performance shows read latency, throughput, shard-cache hits, prefetch use and recovery for each running drive. Registry and live-status reads run off the UI thread.
- **Clearer diagnostics:** Resident calls now separate missing objects, access denials, rate limits, timeouts, cancellations and uncertain outcomes. Older reports cannot be broken down retroactively. Cache recovery errors show the immediate reason for failure.
- **Optional smart read:** Enable it in Drive → Options or pass `--smart-read` at mount time. It adjusts sequential lookahead and ranks equivalent data or eligible parity using recent observations. Other providers and full-shard verification may increase fees and seek latency. It is **off by default** and mutually exclusive with `--seek-ranged-only`.
- **Compatibility:** rclone remains the storage transport. No pool migration, write placement or backup policy changes. Finish pending writes, check publication and close the drive before upgrading. Keep existing workspaces and keys. See the [desktop guide](https://github.com/Kim-WooJong/RPool/blob/v2.27.0/docs/GUI_WORKFLOWS.md#performance-and-smart-read).

## 2.26.0 — 2026-12-16

**Upgrade together:** finish pending writes, check publication and close mounts before upgrading PCs that share a pool. Keep existing workspaces, keys and independent backups.

- **Drive and GUI:** A task-oriented home, independent manual mount sessions with separate workspaces and targets, per-session disconnect, and a protection center. Check upload, metadata publication and reception separately: an empty queue does not confirm delivery to another PC.
- **Files:** Shared labels and favorites reference an exact published revision without copying or retaining it. Search and inspect duplicates. Offline preparation creates an explicit **plaintext** copy for the app, not an offline OS volume.
- **Storage:** Updated foreground reads, sequential prefetch and parity downloads, account cooldowns and timing diagnostics. Compare disk-change plans, required transfers and remaining space before rebalancing. Cost-aware placement and historical reuse are opt-in; reuse requires compatible cleanup rules and reliable listings across clients. Bucket reuse does not enable new S3 object creation.
- **Protection:** Verify backups, preview retention and rehearse restores. Verification, scrubs and restore drills can be scheduled for the current GUI session. Manual folder backup remains available and is not resumable. Strict SFTP routes, backup `resume` and scheduled backup writes are disabled in the release binaries pending destination qualification. Never reuse a development strict job name for manual backup.
- **Scope:** Native CI and local fixtures do not certify every provider, interactive GUI behavior, or multi-PC delivery. See the [GUI guide](https://github.com/Kim-WooJong/RPool/blob/v2.26.0/docs/GUI_WORKFLOWS.md), [backup requirements](https://github.com/Kim-WooJong/RPool/blob/v2.26.0/docs/PC_FOLDER_BACKUP.md) and [version reuse precautions](https://github.com/Kim-WooJong/RPool/blob/v2.26.0/docs/VERSION_REUSE.md).

## 2.25.1 — 2026-12-15

- **Fixed WebDAV false read conflicts:** Publishing the exact verified local image already pinned for a path no longer blocks the next range just because its ID changed. A concurrent DAV write still preserves its observed edit parent. Different bytes remain fenced so readers cannot silently assemble a mix of revisions.
- **Clearer DAV read errors:** A guarded unqualified read returns `409` instead of a retryable `500`. An authenticated client can read the current revision using one exact strong `If-Match`; a stale match returns `412`. HEAD no longer changes read pins, and a failed body read is not returned as a zero-filled success.
- **rclone/NFS limit:** A genuine change may still require a clean remount of the same workspace after closing readers and finishing pending writes. This patch does not change rclone cache identity, pool formats or mount settings.

## 2.25.0 — 2026-12-08

- **PC folder backup:** Manual `rpool backup --pool POOL --name NAME create|list|restore` writes encrypted file-level snapshots without a drive mount. It uploads new or changed contents, verifies unchanged contents by reading them back, and preserves deleted files in earlier snapshots. Restore verifies the bytes and creates a new folder without overwriting. Scheduling, GUI, and automatic pruning are not included. Keep pool settings and crypt keys for recovery. See the [backup guide](https://github.com/Kim-WooJong/RPool/blob/v2.25.0/docs/PC_FOLDER_BACKUP.md).
- **File Explorer:** Browse published, pending and conflicting files, navigate exact paths, save verified local copies, import via confirmed drag-and-drop on writable native mounts, and drag a published file out on Windows. Native moves refuse replacements. Named checkpoints restore selected files on the same lineage, and do not replace backups.
- **Shared-drive conflicts:** Choose a published same-file conflict revision in Explorer or with `rpool drive resolve` and a preview token. This produces a new revision, not a remote sync receipt. Save important unselected copies first: retention still applies. Structural conflicts use distinct display paths.
- **Upgrade:** Bring all PCs sharing a drive to 2.25.0 before using new drive features. Older clients can stop synchronizing on structural path collisions. Experimental grouped moves remain off by default; do not enable them on an operating or mixed-version pool. Once emitted, tagged events are not made downgrade-compatible by turning the experiment off.
- **Backup/migration:** Upgrade every PC that can migrate a pool before the first backup there. Do not use minimum-transfer migration for backup archives, including from older clients. Keep original backup archives during migration and verify restoration from the new pool before any retirement.

## 2.25.0-rc.3 — 2026-12-07

**Test prerelease. Use a disposable pool; use the same RC on PCs sharing a test drive. The stable release remains v2.24.1.**

- Add manual PC folder backups to an encrypted RPool pool: `rpool backup --pool POOL --name NAME create /absolute/source`, `list`, and `restore SNAPSHOT_ID --to /absolute/new-folder`. No drive mount is required.
- The first snapshot saves the full tree. Later snapshots reuse verified identical file contents, including renamed files. Changed files are uploaded in full; this is file-level incremental backup, not a block-level delta. Old snapshots still include files since deleted from the PC and are separate from drive trash and version retention.
- Restore verifies the bytes and uses a new destination without overwriting. Keep pool configuration and encryption keys for recovery. No GUI, scheduler, automatic pruning, or OS-consistent snapshots are provided. Use ordinary migration, not `--minimal-transfer`, for backup archives. See the [backup guide](https://github.com/Kim-WooJong/RPool/blob/v2.25.0-rc.3/docs/PC_FOLDER_BACKUP.md).

## 2.25.0-rc.2 — 2026-12-07

**Test prerelease. Use a disposable pool with the same rc.2 on all participating PCs. The stable release remains v2.24.1.**

- In **File Explorer → Versions**, use **Use selected version as canonical…** next to the desired conflict copy. On a writable native shared-drive mount, the CLI equivalent is `rpool drive resolve --pool POOL PATH --take FULL_REVISION_ID`, then repeat with `--confirm PREVIEW_TOKEN`. Preview alone does not resolve a conflict.
- Confirm only one file whose published edits share the same logical path. A changed mount or candidate set, pending/open file, delete-versus-edit, structural conflict, or cross-path move conflict is refused. The selected bytes are verified and recorded as one new version; the receipt is local, not confirmation of synchronization. A late or concurrent edit can surface as a new conflict.
- Earlier revisions are not purged by this command, but unselected copies can become cleanup-eligible under the existing retention limits. Save important copies before confirming. **Restore as a copy** is unchanged. The experimental move grouping from rc.1 remains off by default.

## 2.25.0-rc.1 — 2026-12-04

**Test prerelease. Use a disposable pool and the same prerelease on all participating PCs. The stable release remains v2.24.1.**

- Add the standalone File Explorer with observed sync status, exact-path navigation, search history, multi-selection, and verified local copies of published versions.
- On a writable native mount, drop local files into a drive folder after review; on Windows, drag a selected published version out to Explorer. Existing files are not overwritten. Native Windows Explorer drag-and-drop and external cloud pools still need hands-on testing.
- **Rename or move…** moves one file or folder within the same mounted drive without replacing an existing entry. It refuses a stale listing, open source, or unresolved pending/conflicting paths. Named checkpoints can restore selected files on the same lineage; they are local to this PC and are not backups.
- Shared drives preserve both sides of case and file/folder name collisions. Experimental grouped moves are **off by default**. Set `RPOOL_MOVE_LINEAGE_POOL` to the exact disposable pool name on updated test clients to try them. A complete group is needed before the move appears. A late edit with unambiguous lineage is kept as a separate version at the destination. An edit that has not been published cannot be detected ahead of time.
- Do not mix with older readers on a test pool using the new conflict behavior or tagged move records. Turning off the experiment prevents new tags; it does not remove existing records or make a downgrade safe. No changes are applied to configured mounts at install time by this prerelease.

## 2.24.1 — 2026-12-03

- Fix old paths reappearing after a folder move when a file or a
  case-insensitive name collision hid an original folder record. Include
  known hidden records in the move and record their removal at the source.
- No drive-format change. Cross-PC moves still synchronize asynchronously;
  the old and new paths can both appear during a partial update. This
  release does not change upload timing or the sync-status display.

## 2.24.0 — 2026-12-01

- Add **Drive → Mount at login**. Each approved pool is tried once after a
  short grace period following desktop login. The feature is off by default
  and approval is local to this PC. It uses the saved mount location without
  replaying archive imports or relaxing read-only settings.
- Use per-user Windows startup, macOS LaunchAgents, or Linux XDG autostart
  where the desktop supports it. This is not a boot-time service. Turning
  auto-mount off does not unmount a running pool.
- Login mounts skip occupied mount locations and avoid replacing a workspace
  or recovering a previous mount unattended. Mount manually after an unclean
  shutdown with a leftover lease or if a migration requires a workspace switch.
  Reapprove after changing the saved target, access mode, or pool destinations.
- No drive-format change. Native CI checks the release commit, including
  disposable Windows WinFsp mounted I/O; that is not an end-to-end desktop
  login test.

## 2.23.1 — 2026-11-29

- Reclaim completed local write-spool images on mount startup and in the
  background instead of waiting for the remote metadata publisher. Reclaim
  only verifies and removes the local temporary copy after upload and
  publication; it leaves pending, partial, unverified, or in-use files alone.
- A locked image no longer prevents other eligible images from being reclaimed.
  The mount retries locked images and leaves the separate shard/read cache
  alone. No new settings or on-disk format changes.
- Native CI checks mounted WinFsp upload, automatic spool reclamation and
  readback using disposable local crypt remotes. This is not live-pool or
  macFUSE kernel qualification.

## 2.23.0 — 2026-11-26

### Migration safety repairs

- Planning and execution now preserve provider uncertainty independently of
  pool membership. Failed/unobserved listings, unconfigured sources, timeouts,
  authentication/permission errors and unclassified failures stay Unknown.
  Confirmed missing objects, bad size and corrupt data retain loss semantics.
- Legacy plan/journal losses based on RemoteRemoved are treated as unconfirmed.
  Execution does not retry or overwrite their history; status/GUI no longer
  present them as completed losses, and drive adoption refuses to drop them
  even with accept-lost. Create a fresh plan using this version. All PCs that
  run a shared migration must be upgraded first.
- Validated uncoded empty archives may relocate after target shard-size/parity
  changes without inventing extents or changing the frozen source layout.
  Metadata-only archives publish to every budgeted target root, including
  quota-aware placement. Full-copy/minimal v2/v3 contracts remain enforced.
- No new CLI flags or persistent formats. Original archives and legacy journal
  bytes remain unchanged; already-adopted generations are not rewritten.
- Candidate-only source-exclusion/skip-Unknown options, local diagnostics,
  empty-folder adoption preservation and reset prototypes remain excluded.

- Recognize the OS-encoded Windows WebDAV cache namespace. Ambiguous
  OS-escaped filenames remain preserved for review rather than being imported
  under a different name. Portable Windows fixtures retain all recovery tests.
- Native CI uses a physical private macOS temp directory without relaxing
  symlink guards. Replica-read tests prove overlap with bounded rendezvous and
  sequential negative controls instead of a disk-speed wall-time threshold.

- Configuration-restore locks now explicitly release their owned OS lock at
  scope exit even while a duplicated/inherited descriptor survives. A process
  ownership check prevents an inherited guard from unlocking its active parent;
  independent-owner exclusion and rollback protections remain enforced.

### Qualification and limitations

Local macOS ARM64 validation on Rust 1.98.1: all-targets compile passed;
1,278 unit/regression tests passed, 0 failed, 66 normally ignored. The selected
real-rclone local crypt oracle (4 tests) and native-crypt core sync (2 tests)
also passed. CLI and GUI release builds succeeded, and CLI reports 2.23.0.
The frozen empty-layout test covers v2/v3, full/minimal, metadata-only/zero
extents and target-size increases/decreases without changing source bytes.
Repository-wide formatting/lint diagnostics were not represented as clean;
clippy remains report-only per DEVELOPMENT.md. No broad formatting was mixed
into these behavioral repairs.

Native Windows/Linux/macOS CI is required for the exact tagged commit before
publication; Windows additionally runs disposable WinFsp mounted I/O with local
crypt remotes. Release builds still include both CLI and GUI on four targets.
These checks are not native macFUSE kernel, interactive GUI or live-cloud
qualification and do not repair external SMB signing/server/path failures or
claim every possible issue is fixed. Missing zero-byte source extents still
require review/replanning rather than unplanned allocation or borrowing.

## 2.23.0-rc.9 — 2026-11-20 (experimental/testing prerelease)

**EXPERIMENTAL / TESTING ONLY — NOT all issues are fixed. Back up first, review
every preview, and test only on disposable copies of your data. This candidate
is not a production qualification and makes no claim that every operation is
safe or fixed; a stable release requires user feedback.**

Repairs for rc.8 migration regressions (verified with local fixture tests):

- Normal (non-rebalance) relocation away from a removed root freezes its
  planned destinations, so execution no longer requires a rebalance re-plan.
- Normal Reencode/Reapply plans carry a full output contract that execution
  checks against the same shared writer that performs the actual writes,
  instead of being permanently rejected as needing a re-plan.
- Resuming an older (legacy) plan is state-aware: already finished entries cost
  nothing and are not rewritten, and the immutable plan bytes are preserved.
- Runtime worker/retry settings are separated from the structural plan digest
  (including compatibility with old v1 digests), so changing them no longer
  invalidates a plan.
- Peak scratch space is charged once per entry, and cipher metadata overhead is
  no longer counted twice.
- When a drive's required metadata cannot be read, planning stops and reports
  the plan as incomplete instead of producing an empty "successful" plan. An
  explicitly selected no-drive plan is still allowed.
- Failures on shared metadata and generation listings name the failing replica
  (safe name) and keep the original classified cause; raw provider stderr and
  physical paths remain redacted.
- Regression-test fixtures were corrected (crypt-over-local destinations and
  absent-fence bindings) so tests reach the intended code paths; production
  crypt and fence guards remain enforced. A previously deadlocking test is
  re-enabled.

Validation (local only):

- macOS all-targets test run: 1256 passed, 0 failed, 66 ignored (unchanged
  set), 0 filtered, including memory-backend writer readback/restore tests. The
  top-level resume test counts admission/build calls at the execution-effects
  boundary; it does not measure real provider quota.
- Local release builds: macOS (no default features) and a Windows GNU cross
  build without WinFsp. Distributed binaries come from the unchanged release
  workflow (Windows: native MSVC with default WinFsp features). None of this is
  native Windows/WinFsp, GUI or operational cloud validation.

### Known issue (not fixed in this release)

- On an affected SMB replica the account/quota query succeeds, but listing the
  required drive metadata/events directory still fails with an SMB I/O error.
  **This release does not repair the SMB server or path, and does not claim
  that all operations have recovered or that data health is proven.** With this
  candidate, planning stops as incomplete instead of creating an empty plan.
  After the metadata is readable again, create a fresh complete plan; do not
  run older plans that recorded 0 entries for the excluded drive. Do not skip
  the replica or reinitialize storage to work around it.

### Requirements and known limitations (carried from rc.8)

- Minimal transfer remains opt-in; the default is still FullCopy. Before a
  minimal-transfer run all related PCs must be upgraded and stopped, and older
  clients must never reconnect afterwards.
- Borrowed source folders stay protected as whole, sticky namespaces: there is
  **NO automatic source space reclamation**.
- In-place repair of v3 archives is blocked (read/restore are supported).
  Uncertain re-encoding remains blocked in minimal mode.
- Reservations and shadow-write quota accounting are process-local only; there
  is no global cross-PC or provider quota guarantee.
- Old-copy cleanup still requires creation evidence; mixed encodings block
  cleanup; the seven-day grace, all-writers-stopped acknowledgement and
  workspace/reference checks remain mandatory.
- Protected PC-sync conflicts and intermittent-disconnect causality remain
  unresolved; capacity declarations remain PC-local. The rc.8 planning latency
  limitations (recursive generation discovery, repeated bounded journal waits)
  remain.

## 2.23.0-rc.8 — 2026-11-20 (experimental/testing prerelease)

**EXPERIMENTAL / TESTING ONLY — build-only validation. NOT all issues are fixed
and nothing in this candidate has been runtime validated. Back up first, review
every preview, and test only on disposable copies of your data. This candidate
is not a production qualification; a stable release requires user feedback.**

Migration-plan generation I/O reduction (build-only: no real plan, test or
benchmark was run, so **no measured speedup and no full plan-output
equivalence** is claimed):

- Reduce duplicate migration-plan metadata I/O: read a drive generation's
  folders once, strictly, together with its file snapshot; fetch up to eight
  bounded folder objects concurrently under existing account limits. Never
  accept a best-effort folder cache as a strict migration view.
- Coalesce simultaneous copy-capability lookups per plan/remote, reuse the
  loaded manifest fingerprint only during planning, and classify drive
  rebalance units in stable order. Execution hash/layout/quota gates remain.
- Log indeterminate planning phases before slow reads and actual verified
  folder counts, without paths or invented percentages. Build-only validation;
  no measured planning speedup or runtime qualification.
- Source-level call counts only: cold folder listings per generation fall from
  `2R` to `R` (R = replicas) and successful unique folder reads from `2F` to
  `F`; warm strict reads still verify all `F`. Folder record reads are bounded
  more tightly; existing account/backing download caps (NAS: 1), pacing and
  leaf deadlines still apply. Hash, size, body and partial-read error checks
  are retained; a failed or partial read is never treated as empty.

### Known latency limitations (not fixed)

- Generation discovery still lists roots recursively, and journal-document
  lookups can still repeat bounded ~45 s waits on slow replicas. There is no
  whole-phase deadline, so planning against slow or unreachable storage can
  still take a long time.

### Requirements and known limitations (carried from rc.7)

- Minimal transfer remains opt-in; the default is still FullCopy. Before a
  minimal-transfer run all related PCs must be upgraded and stopped, and older
  clients must never reconnect afterwards. Application fences cannot forcibly
  stop an older binary from deleting old v2 sources.
- Borrowed source folders stay protected as whole, sticky namespaces: there is
  **NO automatic source space reclamation**.
- In-place repair of v3 archives is blocked (read/restore are supported).
  Uncertain re-encoding is blocked in minimal mode, and legacy plans lacking an
  exact execution contract must be re-planned.
- Metadata sizes are conservative bounds, not exact provider billing.
  Reservations and shadow-write accounting give no global cross-PC or provider
  quota guarantee, and retries may be conservatively blocked.
- Old-copy cleanup still requires creation evidence; mixed encodings block
  cleanup; the seven-day grace, all-writers-stopped acknowledgement and
  workspace/reference checks remain mandatory.
- NAS limits of 1 archive / 1 shard transfer are a mitigation, not a proven root
  cause. Protected PC-sync conflicts and intermittent-disconnect causality
  remain unresolved; capacity declarations remain PC-local.
- Validation is **release builds only**: no automated tests, smoke tests,
  benchmarks, independent QA, GUI runtime, real planning, rebalance or cleanup
  execution. The local Windows GNU build excludes WinFsp; distributed Windows
  binaries use native MSVC with default WinFsp features in the unchanged
  release workflow. Successful builds are not Windows/runtime qualification.

## 2.23.0-rc.7 — 2026-11-20 (experimental/testing prerelease)

**EXPERIMENTAL / TESTING ONLY — build-only validation. NOT all issues are fixed
and nothing in this candidate has been runtime validated. Back up first, review
every preview, and test only on disposable copies of your data. This candidate
is not a production qualification; a stable release requires user feedback.**

All three rebalance improvements are implemented (build-only, not runtime validated):

- Separate physical capacity from failure-domain and account spread when
  rebalancing. Independent disks behind the same backing server can now be
  balanced against each other; aliases of one physical disk are not double
  counted, and manual account limits and outage protection remain in force.
- Opt-in minimal transfer: `pool migrate plan --minimal-transfer
  --all-pcs-upgraded --all-pcs-stopped` (GUI: explicit confirmations) writes a
  new archive ID with a v3 manifest holding immutable, hash-verified references
  to unchanged healthy shards. Those shards are not re-uploaded; only moved or
  damaged shards are written. The default remains FullCopy.
- Exact execution contract and storage preview: plans pin the exact per-object
  output layout (keep/create, source/destination, root, size, hash, group,
  layout and backing/capacity/failure bindings). CLI and GUI show a same-storage
  preview of current/after-retire usage, transfer flow, whole-copy bytes,
  physical peak, fresh quota checks, a shared reservation, free space/headroom
  and blocking reasons. Source retirement credit is always zero.

### Requirements and known limitations

- All PCs must be upgraded and stopped before a minimal-transfer run, and older
  clients must never reconnect afterwards. Application fences cannot forcibly
  stop an older client from deleting old v2 sources.
- Borrowed source folders stay protected as whole, sticky namespaces: there is
  **NO automatic source space reclamation**.
- In-place repair of v3 archives is blocked (read/restore are supported).
  Uncertain re-encoding and coding/layout changes are blocked in minimal mode
  without a silent full-copy fallback. Legacy plans lacking an exact execution
  contract must be re-planned.
- Metadata sizes are conservative bounds, not exact provider billing. Balancing
  moves whole shards within a 5% gap; it is not a perfect balance.
- Reservations are process-only and do not guarantee correctness against other
  PCs or provider quota lag. Persisted cross-process reconciliation of unknown
  shadow writes is incomplete, so retries may be conservatively blocked.
- Old-copy cleanup still requires creation evidence; mixed encodings block
  cleanup; the seven-day grace, all-writers-stopped acknowledgement and
  workspace/reference checks remain mandatory.
- NAS limits of 1 archive / 1 shard transfer are a mitigation, not a proven root
  cause. Protected PC-sync conflicts and intermittent-disconnect causality
  remain unresolved; capacity declarations remain PC-local.
- Validation is **release builds only**: no automated tests, smoke tests,
  independent QA, GUI runtime, rebalance or cleanup execution. The local Windows
  GNU build excludes WinFsp; distributed Windows binaries use native MSVC with
  default WinFsp features in the unchanged release workflow. Successful builds
  are not Windows/runtime qualification.

## 2.23.0-rc.6 — 2026-11-20 (experimental/testing prerelease)

**EXPERIMENTAL / TESTING ONLY — NOT all issues are fixed. Back up first,
review the cleanup preview, and never confirm an unreviewed deletion. A stable
release requires user feedback; this candidate is not a production qualification.**

- Fix shared GUI/CLI capacity-save validation: an unrelated crypt pointing to
  a missing backing section (for example, a dangling Box remote) no longer
  blocks valid filesystem location edits. Discover concrete quota roots before
  validating peer declarations, then strictly validate every matching peer.
  Unrelated unsupported, native-path, cyclic and cloud-wrapper locations do not
  globally block a save. Selected locations still require valid direct encrypted
  filesystem backing; backing changes, stale rows and same-root conflicts remain
  rejected. Simultaneous consistent edits and unrelated/failure metadata are
  preserved. No config repair, relogin, key/path change or data write is performed.
- Capacity changes apply only to new jobs/newly calculated plans. Existing
  immutable plans are not automatically rebalanced. No rebalance speed improvement
  is included or claimed in this candidate.

### Known limitations and validation scope

- Legacy copies without pre-write absence evidence and creation receipts remain
  **ineligible for cleanup**. Mixed base32/base32768 namespaces block cleanup.
  The seven-day grace, all-writers-stopped acknowledgement and complete workspace/
  reference review remain mandatory. Back up and review previews before deletion.
- No automatic encoding conversion is provided; do not blindly switch encoding.
  NAS limits of 1 archive / 1 shard transfer are mitigation, not root-cause proof.
  Protected PC-sync conflicts and intermittent-disconnect causality remain unresolved.
- Capacity declarations are PC-local and must be redeclared on other PCs.
- Validation is **release builds only**: no automated tests, independent QA, GUI
  runtime save exercise, cleanup or rebalance execution. Regression cases are
  added but not executed. The local Windows GNU build excludes WinFsp; distributed
  Windows binaries use native MSVC with default WinFsp features in the unchanged
  release workflow. Successful builds are not Windows/runtime qualification.

## 2.23.0-rc.5 — 2026-11-19 (experimental/testing prerelease)

**EXPERIMENTAL / TESTING ONLY — NOT all issues are fixed. Back up first,
review the cleanup preview, and never confirm an unreviewed deletion. A stable
release requires user feedback; this candidate is not a production qualification.**

- Allow harmless capacity-only GUI edits and saves while mounts/uploads are
  active; mounts/uploads no longer block this settings-only path. Preserve
  provider-connection/task synchronization guards. Rename and root/path changes
  still require stopping relevant work and all-PC acknowledgements; stale-row,
  backing-root and same-root collision checks remain in force.
- Show disabled reasons and capacity save errors/results beside the controls
  (KO/JA/ZH). Unchanged saves explicitly report that nothing was written.
  Existing jobs and immutable plans remain unchanged. This does not establish
  the cause of the user's reported runtime save failure or verify its resolution.

### Known limitations and validation scope

- Legacy copies without pre-write absence evidence and creation receipts are
  **not cleanup eligible**. Mixed base32/base32768 namespaces block cleanup.
  The seven-day abandonment grace, all-writers-stopped acknowledgement and
  complete workspace/reference review remain mandatory. Never bypass the
  preview or confirm an unreviewed deletion; keep independent backups.
- No automatic conversion of existing encoded data is provided. **Do not blindly
  flip filename encoding.** Encoding inventory/guards are limited to direct
  SFTP/SMB/local standard-crypt locations; they are not a repair or integrity claim.
- NAS limits of 1 archive / 1 shard transfer are a conservative mitigation, not
  an under-load-proven root-cause fix. Protected PC-sync conflicts remain
  unresolved. Capacity declarations are PC-local and must be redeclared on
  other PCs.
- Runtime, GUI and actual cleanup behavior have not been validated for these
  changes. Per owner request, validation is **release builds only**, with no
  automated tests or independent QA. The local Windows GNU build excludes
  WinFsp; distributed Windows binaries use the existing default-feature MSVC
  workflow with WinFsp. CI builds are not Windows/runtime qualification.
- An already running rc.3 process cannot gain later live tuning retroactively.
  Intermittent-disconnect causality and Windows runtime behavior remain
  unconfirmed; this release does not claim that all errors are resolved.

## 2.23.0-rc.4 — 2026-11-19 (experimental/testing prerelease)

**EXPERIMENTAL / TESTING ONLY — NOT all issues are fixed. Back up first,
review the cleanup preview, and never confirm an unreviewed deletion. A stable
release requires user feedback; this candidate is not a production qualification.**

- Separate CLI `pool migrate discard-copies` (alias `cleanup-abandoned`)
  and abandoned-row GUI read-only preview / explicit deletion, with KO/JA/ZH
  labels. Completed-original retire is unchanged.
- Require creation evidence, reference closure, exact preview/state/bytes
  fingerprints, seven-day abandonment grace and global writer-stop/workspace
  acknowledgements. Reuse count/byte guards; exact deletes have immutable local
  intent/outcome receipts and unknown-outcome reconciliation.
- Preserve legacy copies lacking pre-write evidence, originals, adopted/history
  references, unsupported probes and mixed base32/base32768 namespaces. No
  automatic namespace repair or stop/adopt/abandon. Scope/limits documented in
  `docs/ABANDONED_COPY_CLEANUP.md`. Build-only is not live execution verification.

- Preserve uncertain write outcomes across daemon/subprocess and relocation
  fallbacks: lost acknowledgements, invalid upload responses and stalled writes
  no longer trigger blind replay. Automatic migration retries require confirmed
  non-performance. Keep allowlisted first-cause diagnostics separate from a later
  pause/stop, expose up to 16 causes in status/CLI/GUI, and never persist raw
  provider stderr, command arguments, credentials or physical paths.
- Add bounded read-only `provider encoding-inventory` for direct filesystem
  standard crypt locations, reporting encoding provenance, overlaps, failures
  and incomplete listings without claiming integrity or data recovery. Restrict
  ordinary filename-encoding changes to empty physical locations; nonempty
  recovery settings require explicit all-PC-stop, inventory-review and
  non-conversion acknowledgements. Remove the GUI one-click nonempty override.
  This does not copy, rename, merge or delete existing objects or journals.

- Make per-location disk capacity explicit in GUI: provider-shared inheritance
  versus independent physical disk groups, saved effective group and peers,
  opt-in group-name suggestions, and a pool-side settings link (KO/JA/ZH).
  Add mount-free `provider location-capacity --remote <crypt> [--group <id> |
  --inherit] [--json]`; read-only queries do not create history/settings/locks.
  Restrict editing to direct SFTP/SMB/local crypts, reject conflicting groups
  on the same normalized quota root before save, merge latest declarations
  with stale-row/backing checks, preserve legacy failure fields, and atomically
  replace the local store. Capacity-only changes leave outage/account limits,
  keys, encoding, paths and bytes untouched; no stop/restart or relocation.
  Only new jobs/new plans use changes; immutable existing plans stay unchanged.
  Declarations remain PC-local/not exported and must be repeated on other PCs.

- Fix GUI migration resume controls in both the active view and existing-migration
  list when archives are complete but drive archives are not ready or adopted.
  Clarify that only the archive phase is complete while the drive remains pending.
  No automatic retry, drive adoption, cleanup or storage-path changes are made.
- Add live controls to `pool migrate run`: archives at once, shard transfers
  and the run bandwidth limit can change while it runs, in the GUI run step
  ("Change while running") or with the new `pool migrate tune`, without
  restarting the run or touching the plan, journal or ids. Each run has its
  own control folder (`--control-dir`, GUI per-run folder) with a
  run-id/sequence-checked request and an ack; requests for another run, old
  requests and invalid values (e.g. a bad timetable) are rejected and the
  previous values stay. Archives at once apply at the next archive admission
  (lowering never cancels archives in progress), shard transfers to archives
  started afterwards, bandwidth to RPool's own transfers within about a
  second (open streams included) and to rclone copies between accounts from
  their next copy. Runs of earlier versions (e.g. 2.23.0-rc.3) are not
  controllable this way.

### Known limitations and validation scope

- Legacy copies without pre-write absence evidence and creation receipts are
  **not cleanup eligible**. Mixed base32/base32768 namespaces block cleanup.
  The seven-day abandonment grace, all-writers-stopped acknowledgement and
  complete workspace/reference review remain mandatory. Never bypass the
  preview or confirm a deletion you have not reviewed; keep independent backups.
- No automatic conversion of existing encoded data is provided. **Do not blindly
  flip filename encoding.** Encoding inventory/guards are limited to direct
  SFTP/SMB/local standard-crypt locations; they are not a repair or integrity claim.
- NAS limits of 1 archive / 1 shard transfer are a conservative mitigation, not
  an under-load-proven root-cause fix. Protected PC-sync conflicts remain
  unresolved. Capacity declarations are PC-local and must be redeclared on
  other PCs.
- Runtime, GUI and actual cleanup behavior have not been validated for these
  changes. Per owner request, validation is **release builds only**, with no
  automated tests or independent QA. The local Windows GNU build excludes
  WinFsp; distributed Windows binaries use the existing default-feature MSVC
  workflow with WinFsp. CI builds are not Windows/runtime qualification.
- An already running rc.3 process cannot gain rc.4 live tuning retroactively.
  Intermittent-disconnect causality and Windows runtime behavior remain
  unconfirmed; this release does not claim that all errors are resolved.

## 2.23.0-rc.3 — 2026-11-18 (prerelease)

- Add individual crypt storage-location rename in CLI and GUI: change the real
  crypt name while preserving every encryption option and key. Retain the old
  name as a compatibility alias for legacy archives, drive events, journals and
  wrapper references; update current mutable pool/GUI targets, remote roots and
  capacity declarations without changing the backing account or outage policy.
- Add individual path editing: copy encrypted bytes, perform a download-based
  runtime integrity check, then atomically repoint only the selected crypt.
  Keep the original source after success; never automatically delete partial
  destinations after failure. Require a direct, readable empty destination and
  mounts/uploads/jobs stopped on all clients. Refuse encrypted configs and
  ambiguous, nested, overlapping or shared roots. Storage permissions are never
  changed automatically; this feature does not fix provider write-permission
  failures. See docs/PROVIDER_LOCATIONS.md for compatibility and restore limits.
- Continue to include the GUI tray/Dock restoration and multiple encrypted
  provider locations/capacity groups from the previous release candidates.

Limits: Local pre-release builds for these edits ran on macOS. No runtime or GUI
validation is claimed; platform release builds are produced by GitHub Actions. Windows runtime validation remains pending.
Intermittent-disconnect causality remains unconfirmed. Portable formats are
unchanged; import requires matching target crypt definitions and independently
restored legacy aliases, which import does not create automatically.

## 2.23.0-rc.2 — 2026-11-18 (prerelease)

- Restore the existing GUI window directly from tray actions before resuming
  rendering/background polling, and handle macOS Dock reopen through the same
  path. Mounted drives and running jobs are left untouched.
- Retain the multiple encrypted provider locations and capacity-group features
  introduced in 2.23.0-rc.1 below.

Limits: The reported long-background GUI restoration failure's cause and runtime
resolution remain unconfirmed. This release does not claim to resolve off-screen
window placement, renderer failures or intermittent disconnects. Windows runtime
and GUI interaction validation remain pending.

## 2.23.0-rc.1 — 2026-11-13 (prerelease)

- Add multiple named encrypted disk locations on one connected provider, using
  explicit physical roots in CLI and GUI without moving existing data or
  replacing authentication, defaults or existing keys. Locations remain
  individually selectable in pools and uploads.
- Add explicit filesystem-location capacity groups while preserving the backing
  connection's outage identity, rate limits and shard caps. Shared/account-wide
  quotas are not multiplied; conflicting identities for one root are rejected.
  Capacity declarations remain PC-local (not carried by portable configuration
  packages). Import restores keys only into matching target crypt names and
  structures; recreate locations with matching explicit paths first. Existing
  defaults, keys, pool membership and stored data remain unchanged.
  See docs/PROVIDER_LOCATIONS.md.
- Includes the 2.22.2 off-lock immutable event-projection and recovery-adoption
  improvements below, accumulated since the latest public release, 2.22.1.

Limits: Windows runtime and GUI interaction have not been validated for this
release candidate. The cause of intermittent disconnects remains unconfirmed;
no fix for those disconnects or Windows/cloud performance gain is claimed.

## 2.22.2 — 2026-11-09

- Pool status and capacity reuse immutable full event projections outside the
  foreground namespace lock. Uploaded commits prepare and warm their projection
  off-lock, then revalidate or rebase onto current unrelated state before the
  existing durable save. Uploader preparation is serialized separately from
  foreground writes; real event churn remains retryable. No metadata
  format, conflict/ancestry or fsync guarantees change.

- Preserve verified Reprocess recovery adoption separately from strict upload
  completion checks, with concurrent-state and crash/replay regression coverage.
- Local tests and cross-target compilation pass; the local synthetic latency
  comparison is not a claim of Windows mounted or live-cloud speedup.

## 2.22.1 — 2026-11-05

- Native drive edit starts reuse already durable ancestry instead of saving an
  unchanged namespace again. First-base persistence, fsync/seal guarantees and
  recovery-checkpoint rotation remain intact; failed ancestry saves can be
  retried. Spool-directory creation no longer holds the drive namespace mutex.
- WinFsp case-insensitive lookups reuse bounded directory name indexes; exact
  existing paths avoid repeated component walks. Paged directory enumeration
  reuses sorted listings and builds attributes only for emitted entries. Local
  edits and peer changes invalidate the caches without extending kernel TTLs.
- Add durability, cache-invalidation, marker-order and core-lock regressions,
  plus local comparison harnesses. See `docs/MOUNT_IDE_PERFORMANCE.md` for
  reproducible checks, observed work-count reductions and remaining limits.

Validation: the full local suite (1,196 passed, 65 ignored; the
process-global closed-pipe console test run in its own process), the three
ignored release-mode synthetic benchmarks, a warnings-denied release build and
warnings-denied Windows and Linux GNU cross checks passed on macOS. Against the
identical 2.22.0 harness, 20 direct saves need 21 instead of 40 namespace
saves and 20 temporary-file replacements 41 instead of 100. These are local
work counts, not a Windows speedup measurement: no WinFsp mount, Windows VSCode
or cloud run has been performed yet; that is the next verification step.

Compatibility: no format, protocol or settings changes. WinFsp's outer
create/rename guard, required flush/hash/copy work and uncached cloud latency
remain.

## 2.22.0 — 2026-11-05

- Seeks no longer wait for a whole shard. A drive read that starts more than
  1 MiB past where a missing shard's download stands (video seek, random
  access) is served by ranged requests in aligned 4 MiB chunks held in memory
  (at most 24), and the next two chunks are read ahead in the background. The
  full download keeps running and is still the only way bytes enter the
  verified shard cache. A ranged read that fails or returns a different length
  falls back to the full download and its reconstruction. Applies to WinFsp,
  FUSE/macFUSE and WebDAV.
- New drive option "Download only the needed parts" (Drive › Options › Cache &
  pending writes › Seeks; `rpool mount --seek-ranged-only`), off by default and
  saved per pool: a seek then reads only the needed chunks and does not start
  the shard's full download, for sparse access with less traffic. Those chunks
  are not cached. Reads from a shard's start and sequential readahead still
  download whole shards.

Integrity: ranged chunks are authenticated per 64 KiB block by rclone crypt
(tampered bytes are rejected), the same trade-off as serving a download's
prefix; the shard's BLAKE3 check still guards everything that enters the cache.

Validation: the full local suite (1,174 passed) including new tests for seeks
into a stalled shard, reads near the download, short ranged responses and the
ranged-only option; a real rclone crypt ranged read matched the source and a
tampered object was rejected; a warnings-denied release build and
warnings-denied Windows and Linux cross checks passed. The ignored real-rclone
test `daemon_reads_equal_subprocess_reads` fails on its md5 stat with this
machine's rclone, as on 2.21.0. Not yet run against the live pool.

Compatibility: no format changes. One new per-pool GUI setting
(`seek_ranged_only`, default off); older versions ignore it.

## 2.21.0 — 2026-10-30

- Placement is now a method plus one switch. Every placement picker (pool
  form, reprocess, upload options, Settings) offers four methods — round
  robin, free-space ratio, even spread (read speed first), capacity first —
  and one "Provider-outage protection" switch, off by default. With free-space
  ratio and protection on, "Count by declared outage groups (strict)" selects
  the former Resilient policy.
- New protected combinations: round robin, even spread and capacity first
  with at most max(M, even share) shards of a coding group per backing
  account. The pool form warns when protection cannot hold (9+3 needs at
  least four accounts).
- CLI: every `--placement` value still works; `spread` and `capacity` are
  aliases of `proportional` and `capacity-first`; `--outage-protection` is
  new on `pool set`, `pool capacity` and `put`.
- Rebalance (`pool migrate plan --rebalance`, GUI "Rebalance existing data")
  with the even-spread method now spreads each coding group's data shards
  evenly over the accounts after repairing account limits — reads fetch data
  shards first, so this is what makes them parallel. A data shard moves to an
  account with room or swaps places with a parity shard of a full account
  (every account keeps its shard count). Free-space-ratio balancing runs
  after that and never undoes the spread. The plan notes now list every
  account's data and parity shards and free share before and after.

Notes: with 9+3 over three accounts every complete coding group already sits
at 4/4/4, so rebalancing changes where data and parity sit but cannot move
usage ratios; that needs more accounts or another coding. Relocating an
archive rewrites all of its shards (server-side where the provider supports
it, otherwise through this PC); check the plan's transfer estimate.

Validation: the full local suite (1,170 passed) including new tests for the
data spread, the protected allocators and the pool-file compatibility, a
warnings-denied release build and warnings-denied Windows and Linux cross
checks passed. Not yet run against the live pool.

Compatibility: pool files keep the pre-2.21 policy name in `placement` and
add `outage_protection: true` only for the new protected combinations; older
versions open such pools and upload with the unprotected method. Update every
PC that uploads to a pool before turning protection on for round robin, even
spread or capacity first.

## 2.20.0 — 2026-10-30

- Closing the GUI window no longer unmounts the drives (Windows and macOS).
  While a drive is mounted or a job runs, closing hides the window to the
  notification area (macOS: menu bar) and the drives keep working. The tray
  icon reopens the window (left click or "Open RPool"), its menu shows the
  mount status, and "Unmount drives and quit" stops every drive gracefully
  and exits as closing did before. With nothing running, closing quits right
  away. If the work ends on its own while the window is hidden (a mount
  failed or a job finished), the window comes back to show the result.
- Settings › General › "Keep mounted drives running in the tray" (on by
  default) restores the old close behaviour when turned off.
- Quitting by any route (including macOS Cmd+Q) now also stops mounts
  gracefully.
- Linux has no tray icon (tray-icon needs GTK there and Wayland cannot hide
  windows): closing the window still unmounts and quits.

Known limits: starting RPool again while it sits in the tray opens a second
window; use the tray icon instead. On macOS the Dock icon does not reopen a
hidden window; use the menu-bar icon.

Validation: the full local suite (1,161 passed) including new tray tests, a
warnings-denied release build and warnings-denied Windows and Linux cross
checks passed; the Linux build pulls in no GTK. Closing to the tray and
reopening were not exercised on a desktop before release.

Compatibility: no format changes. One new GUI setting (`close_to_tray`,
default on); older versions ignore it.

## 2.19.1 — 2026-10-16

- Resuming an interrupted upload no longer downloads every shard it already
  stored to check it. On native-crypt pools a stored shard is now proven by the
  provider's own hash: RPool reads the object's 32-byte crypt header,
  re-encrypts the local bytes with that nonce (which reproduces the stored
  ciphertext exactly) and compares the provider's hash (for example `sha1sum`
  on an SFTP server, computed on its own disk). Providers without hashes
  (SMB), rclone crypt pools, `RPOOL_UPLOAD_VERIFY=readback` and any doubt keep
  the full read-back. This applies to the upload journal check before a
  resume and to the "already stored?" probe of resumed writes.

Validation: a new real-rclone test proves a stored native-crypt shard by the
local backend's hash and refuses changed local bytes, changed stored
ciphertext and an rclone crypt pool. The full local suite (1,158 passed), the
real-rclone storage tests, a warnings-denied release build and the Windows and
Linux cross checks passed. Not yet run against a live SFTP server.

Compatibility: no format or setting changes.

## 2.19.0 — 2026-10-16

- Provider storage manager: `rpool provider storage list --remote CRYPT`
  shows everything RPool keeps on one crypt remote, grouped by owner (in use
  by a pool, older drive generations, pools not configured here, migration
  leftovers, unknown or incomplete uploads, speed-test leftovers, data
  outside RPool's layout), with object count, size, whether it may be
  deleted and why. `rpool provider storage clean --remote CRYPT --group ID`
  deletes only groups no configured pool needs, fail-closed: archive folders
  are grouped by what names them (drive events of every generation
  including checkpoints, every manifest on every account of the pools,
  the inventory, drive uploads in progress, migrations); any mention keeps
  data in use, only the content manifests of older generations or other
  pools make it deletable, and `put` archives with a manifest never are.
  Generations no recorded migration replaced need
  `--include-unconfirmed-generations` (and count as in use while written in
  the last 14 days), pools not configured here `--include-foreign-pools`;
  metadata here of a pool this PC configures without this provider is kept
  except older generations by that pool's own records, which also need
  `--include-unconfirmed-generations`. An unreadable
  source, or migration records that do not explain the generations found,
  makes nothing deletable. Preview by default; `--confirm` publishes marks
  on the provider (`.rpool-sync/storage-cleanup-v1/`, seen by every PC) and
  deletes after the drive cleanup's grace period, re-checking every
  reference first, with the mass-delete guard (`--force`); `--mark-only`
  marks without deleting anything. Speed-test leftovers older than a day
  are marked too and deleted one hour later. GUI: Storage › Providers ›
  card › Manage storage….

Compatibility: Nothing changes for existing pools or drives; the storage
manager only reads until a cleanup is confirmed. Its marks live in a new
`.rpool-sync/storage-cleanup-v1/` journal that older versions ignore, so run
cleanups from 2.19.0 or later. The `pool migrate retire` and drive-history
cleanup now also treat an unreadable inventory manifest on the provider as
uncertain (postponed) however its remote path is spelled.

Validation: macOS `cargo check --all-targets`, a warnings-denied release
build, the Windows cross check and the full local suite (1,158 passed, 61
ignored, one long randomized trace filtered) passed, including 28 storage
manager tests and an ignored end-to-end run with real rclone over local crypt
remotes (two generations, grace, re-check, delete, the newer generation still
readable). An independent adversarial review's nine findings are fixed with
regression tests. A read-only `list` against a live three-account pool gave
the same groups before and after those fixes. The GUI dialog was not clicked
through and no live cleanup was run.

## 2.18.0 — 2026-10-16

- Fix the macOS macFUSE frontend, which never mounted: with macFUSE 5,
  libfuse's `fuse_mount_compat25` fails at once, so every macFUSE mount failed
  and `--frontend auto` (the GUI default) silently used WebDAV over rclone's
  NFS server instead. RPool now mounts through `fuse_mount`:
  - The kernel backend is tried first; FSKit only when its extension is
    enabled (a disabled one made macFUSE wait forever). Each attempt is
    bounded (30 s).
  - macFUSE ejects the whole drive when one request stays unanswered longer
    than its `daemon_timeout` (default 60 s; reproduced: "Socket is not
    connected"), so one slow cloud download would unmount it. RPool now
    mounts with `daemon_timeout=600`, and reads, writes and resizes (which
    may download a file first) reply from up to 16 worker threads, queue
    beyond that, and are answered with `ETIMEDOUT` after 480 s while the
    download continues. Other requests on the volume no longer wait for them
    (macFUSE serves the session on one thread).
  - The mount counts only once macOS lists it; an attempt macFUSE never
    answers ends the process instead of falling back to WebDAV at the same
    mountpoint. fuser serves a duplicate of libfuse's descriptor, which
    libfuse may close itself after a late mount failure.
  - A Finder eject is a normal stop. A disconnected volume left by a killed
    mount process is removed by the next mount instead of blocking it (also
    through symlinked paths such as `/tmp`).
  - rclone is started by absolute path, so Rust spawns it with posix_spawn;
    the fork it used otherwise made macFUSE's libfuse print "forking a
    threaded process is unsafe" hundreds of times a minute.
- Fix macOS mounts that unmounted by themselves after a while and left
  Finder, terminals or the whole Mac hanging:
  - Console output never panics any more. When the GUI that started a mount
    was closed or force-quit, the next log line of the mount process panicked
    on the closed pipe; unwinding skipped the graceful stop and dropped the
    WebDAV backend while rclone still served the NFS volume. A panic in the
    mount loop now also goes through the normal stop.
  - When rclone's NFS server ends without RPool's quit request (crash,
    signal, eject), RPool releases the volume it leaves behind (force-unmount
    once the server is gone) instead of leaving a hard NFS mount that hangs
    every app touching it. A Finder eject stops the mount normally. Only a
    dead rclone NFS volume (from `localhost`, served by no running rclone) is
    ever force-unmounted; live or other volumes are refused or left alone.
  - After a mount that did not stop cleanly, the next mount (CLI and GUI)
    reopens the workspace by itself once no rclone process of it runs and no
    dead volume of it is left (one at its recorded mountpoint is released
    first); a recorded PID that was reused by another program no longer
    blocks it. Before, every such start was refused until the lease file was
    removed by hand. An orphaned rclone of the workspace is first unmounted
    normally, so the kernel can flush pending writes into it, and only then
    stopped.
  - Mount macOS NFS volumes with `locallocks`: rclone's NFS server has no
    lock service, so every lock waited for a timeout and fed "server not
    responding".
  - The WebDAV backend runs namespace work (listings, stat, mkdir, delete,
    rename, quota) off its two async workers, so a request waiting for the
    namespace lock no longer stalls all others. It limits concurrent
    requests (32, each until its response is sent) instead of connections:
    the 33rd connection used to be dropped unanswered, and idle keep-alive
    connections no longer hold a slot.
  - The GUI no longer resolves mountpoint paths on the file system every
    frame; that stat froze the window when a mounted volume hung.
- Keep a mounted drive's folders after their last file is deleted or moved:
  promote the file's implied parent folders into the local, durable namespace.
  Replicate explicit folders through a separate immutable cloud record tree, so
  other updated PCs and the unmounted Library see them too. Explicit folder
  deletion propagates; pool-account backfill and drive-generation migration
  carry the records. Older clients keep syncing files but do not see or
  publish empty folders. Unreadable folder records do not stop file syncing;
  the folder snapshot remains strict during drive migration.
- Reduce long-running GUI load: use scheduled refresh instead of task and
  migration-status spinners requesting immediate redraw, process at most 256
  child events per frame, bound all console diagnostics to 2,000 lines, and
  lay out only visible console log rows. Continue polling task output and
  completion in eframe's logic pass while the window is minimized, and keep
  the next poll scheduled after a visible UI action starts a task.
- Avoid a second full-size temporary copy when re-uploading a completed,
  private restore during pool conversion. The restored file and coding work
  space are still required.

Compatibility: Empty folders sync only between PCs running 2.18.0 or later;
older versions keep syncing files but do not see or publish them, so upgrade
every PC sharing a drive. On a Mac with macFUSE installed, `--frontend auto`
(the GUI default) now really mounts with macFUSE instead of falling back to
WebDAV over NFS; use `--frontend dav` (GUI: WebDAV) to keep the previous
frontend. The macFUSE kernel backend needs its kernel extension allowed. A
mount that stops because the drive was ejected now exits successfully. On
macOS and Linux, lease recovery after an unclean stop lists processes with
`ps -A -ww`.

Validation: macOS `cargo check --all-targets`, a warnings-denied release
build, the Windows cross check and the full local suite (1,127 passed, 60
ignored, one long randomized trace filtered) passed, plus the real-rclone
storage (77) and loopback WebDAV (3) tests. A new DAV test stalls on the
previous server and passes now. The five kernel-level FUSE tests passed on a
Mac for the first time (macFUSE 5.4 kernel backend, macOS 27), and an isolated
end-to-end mount with local rclone crypt remotes passed: writes, renames,
upload without plaintext, clean stop, read-back after a cache cleanup, Finder
eject and restart after `kill -9`. With rclone throttled to 16 KiB/s a 3 MB
read took 182 s, returned correct bytes and the drive stayed mounted while
other files answered in milliseconds. Empty-folder sync passed the two-PC
in-memory, Library and migration tests. Not yet tested: a live cloud pool,
the FSKit backend, a real dead-NFS-server force-unmount, Linux `ps -A -ww`,
and Windows runtime (WinFsp, GUI load changes).

## 2.17.0 — 2026-10-12

- Add explicit `pool migrate plan --reapply-placement` (also in the GUI) to
  restore and re-upload existing archives and included drive files using the
  saved placement policy. Unlike `--rebalance`, it reapplies the allocator even
  when the coding, shard size and accounts are unchanged. Originals remain
  until migration verification and retirement; review the full transfer,
  storage and local work-space estimates before running it.
- Show per-storage upload/download rates, transferred bytes and failures while
  migration runs or drive data is adopted, retaining the last task's totals.
  Streamed `rclone copyto` moves are counted at completion; provider-side copies
  are shown separately.
- Name the affected storage in Monitoring when an upload reports explicit
  provider-full evidence or quota preflight finds no upload space. GUI task
  traffic is visible even without a mounted drive. Generic API/daily upload
  limits are not labeled as full storage.
- Clarify when changed placement takes effect: new direct uploads use the
  saved policy, running drives use their mounted policy until a safe remount,
  and pending plans retain their original targets. Guard against starting a
  stale GUI migration plan and against retaining free-ratio shard groups that
  violate the current backing-account cap.

Compatibility: Existing migration plans still load, but older binaries cannot
read plans created with `--reapply-placement`; upgrade every PC that may inspect
or run those plans first. Update the GUI and mount binaries together for the new
Monitoring alerts, since an older GUI may not read a status containing them.

Validation: macOS `cargo check --all-targets` and 1,105 local tests passed
(60 ignored; one long randomized trace excluded from the final rerun). This
Mac has no live RPool pool: other-PC placement migration, cloud transfer rates
and a real full-provider response are not yet runtime-validated.

## 2.16.0 — 2026-10-11

- Add `free-ratio-unbounded` placement (GUI: "Free-space ratio (no provider-outage
  guarantee)"). It prioritizes the highest remaining free-space percentage
  without the built-in M-shard per-account limit, while retaining quota checks,
  similar-percentage sharing and explicit account shard limits. The existing
  `free-ratio` policy is unchanged. Older binaries cannot load a pool saved
  with the new policy; upgrade other PCs before selecting it.
- Show pending online-drive uploads in the GUI and allow selected local pending
  writes to be cancelled safely.
- Classify unknown rclone write outcomes with stable reasons for permission,
  authentication, full storage, missing folders, connection, timeout and
  modification-time failures, without exposing provider error text.

## 1.0.0 — 2026-10-01

Major version: the old drive modes were removed (see the first entry), so
this release is incompatible with workspaces and options of earlier modes.

**Migration notes.**
- Only the v6 pool-sync virtual drive remains. Workspaces created with
  v1 ("this PC only"), v3 (shared root), v5 (bounded shared), v7 (peer
  snapshots) or as a full local replica do not open ("removed drive mode;
  create a new workspace"). Copy their files out with the previous version
  first, then mount the pool with a new workspace and copy them in.
- Removed options are rejected: `--virtual-drive`, `--pool-sync` (now
  implicit), `--pool-retention`, `--pool-history-limit`,
  `--diagnostic-read-only`, `--bounded-shared`, `--shared-coordinator`,
  `--shared-keep-previous`, `--shared-root`, `--worker-name` (use
  `--pool-worker`), `--retention-report`, `--apply-retention`,
  `--exclusive-archive-ownership`, `--keep-previous`, `--migrate-excluded`,
  the hidden `--root` of `provider ensure-encryption`/`encrypt`, and
  `rpool config export|import` (use `rpool export|import`).
- Version history moved to the trash/versions/rollback feature with per-pool
  retention (`rpool drive retention`), and unreferenced data is reclaimed by
  `rpool drive cleanup` (automatic, with a grace period).
- Saved GUI settings keep loading; removed fields are ignored and the PC name
  is kept.

- **Drive cleanup: deleted and expired data frees cloud space.** Archives
  that only expired versions or purged/expired trash entries still name are
  marked, wait a grace period (default 7 days, all PCs see the mark), are
  re-checked against every reference (all drive generations incl.
  checkpoints, inventory, other manifests, migrations, this PC's pending
  state) and then deleted, manifests first, resumably; a mass-delete guard
  (50 % or 10,000 objects) needs `--force`. Runs automatically from the mount
  (daily, after 30 minutes) unless turned off. CLI `rpool drive cleanup
  [--confirm] [--force] [--cancel]`, settings `rpool drive retention set
  --auto-cleanup --cleanup-grace-days`; GUI: "Reclaimable space" in the
  "Trash & versions" card.
- **Docs**: historical design/step documents removed; README, MOUNT,
  PEER_SYNC, compaction, history, migration and other docs describe the
  single drive mode; Docker scripts use the current CLI.

- **One drive mode.** `rpool mount` always runs the virtual drive with pool
  sync (v6). Removed, with their code, options and GUI: the v7 peer-snapshot
  format (`--pool-retention`, `--pool-history-limit`,
  `--diagnostic-read-only`), v5 bounded shared workspaces (`--bounded-shared`,
  `--shared-coordinator`, `--shared-keep-previous`), v3 shared roots
  (`--shared-root`, `--worker-name`), the "this PC only" drive with offline
  retention (`--retention-report`, `--apply-retention`,
  `--exclusive-archive-ownership`, `--keep-previous`), the full local replica
  (`rpool mount` without `--virtual-drive`, `--migrate-excluded`), and the
  now implicit `--virtual-drive` / `--pool-sync`. Removed flags are rejected;
  workspaces of removed modes do not open ("create a new workspace"). Trash,
  versions and rollback (Files › Library) replace v7's history settings;
  the Drive page loses its mode, History and v7 options. The PC name is
  `--pool-worker` (old GUI profiles keep it). Drive migration names drive
  payloads `virtual-*`. About 12,000 lines removed; clippy is clean.

- **Trash, file versions and rollback for the drive.** Nothing destroys
  history: restoring and rolling back publish new revisions that older RPool
  reads as ordinary edits.
  - **Trash:** deleted files and folders, with original folder, size, when
    and by which PC, and expiry (default 30 days). Restore to the original
    place (`name (restored).ext` if taken) or into a chosen folder
    (`--into`), delete permanently, empty. Purges are marks published to
    every PC.
  - **Versions:** every revision of a file, newest first, including
    deletions and conflict copies (default: 20 versions / 90 days kept);
    restore one as the current version or as a copy.
  - **Rollback:** a folder or the whole drive back to a time (presets or a
    date), previewed first (reverted / restored / moved to the trash /
    skipped), applied only with `--confirm`; a rollback can itself be undone.
  - Works on mounted drives (the mount process carries out the request), on
    an unmounted workspace, and from the cloud without a workspace. Times
    come from the cloud listing (records carry none). v7 keeps the data of
    trash entries and kept versions once retention is set for the pool; v6
    never deletes data (purge/expiry only hide entries and report the bytes
    that could be freed).
  - CLI: `rpool drive trash list|restore|purge|empty`, `rpool drive versions
    list|restore`, `rpool drive rollback`, `rpool drive retention show|set`.
    GUI: Files › Library gets a Files/Trash toggle, a Versions panel and
    "Roll back…"; Storage › Pools gets a "Trash & versions" card.
    Design: `docs/DRIVE_HISTORY_DESIGN.md`.

- **Drive metadata no longer blocks a new PC (checkpoints and compaction).**
  v6 events and v7 snapshots are covered by content-addressed checkpoint
  objects (`<root>/checkpoints/{chunks,heads,marks}`) written by any PC after
  2,000 records or 16 MiB; a fresh PC reads the checkpoints plus the newer
  records, in pages, so the old 10,000-record / 64 MiB bootstrap failure is
  gone. Old records are deleted only after a one-time
  `rpool pool compact <NAME> --enable-deletion` (which makes older RPool
  versions stop on that pool, loudly), a 14-day grace and a newer checkpoint
  on every replica. `rpool pool compact [--dry-run]`, automatic compaction in
  the mount maintenance loop, a `metadata-<pool>` doctor row, a
  `MetadataGrowing` monitoring alert, and a "Drive metadata" card on
  Storage › Pools. Design: `docs/METADATA_COMPACTION_DESIGN.md`.
- **Account limits and lifetime.** Per-account rolling 24 h upload budget
  (Google Drive default 750 GB; others none; overridable), shared by every
  RPool process on the PC; when exhausted, uploads to that account wait
  ("resumes in 3 h 05 min") instead of failing and Drive's own limit errors
  pause it too. Last activity per account with inactivity warnings (Drive 18,
  OneDrive 9 months by default) and keep-alive (manual or automatic every 7
  days while mounted; providers decide what counts as activity). Bandwidth
  timetable in rclone syntax (`"08:00,512k 18:00,30M"`, `UP:DOWN`) applied
  to subprocesses, the read daemon and an overall cap, plus per-account
  `--tpslimit`. CLI `rpool provider limits show|set|reset|bandwidth|keepalive-days`
  and `rpool provider keepalive`; GUI: provider cards (uploaded today,
  last activity, Limits…, Keep alive now), Settings › Network, and an
  `UploadLimit` badge on the Monitoring page.
- **Pool migration phase 3: the drive moves too.** `pool migrate plan`
  includes the mounted drive's files (`--no-drive` to skip), `run` migrates
  them after the archives under the same claims and journal, and the new
  `pool migrate adopt --id ID [--accept-lost] [--workspace DIR]` publishes
  them as a new drive generation that every PC opens — also a PC without the
  old workspace. Old-generation workspaces are refused at mount with the
  exact adopt command; while a drive part runs the drive is frozen (changes
  stay in the local spool). Nothing is deleted. GUI: drive part in the plan,
  run progress and a new Adopt step.
- **Pool migration phase 4: clean up.** `pool migrate retire --id ID
  [--dry-run|--confirm]` lists, quarantines and later deletes replaced
  originals and orphan copies of a complete migration: a fresh reference
  check (inventory, every manifest replica, all drive metadata of every
  generation incl. checkpoints, local workspaces, other migrations) keeps
  anything referenced or uncertain; quarantine is a journal record with a
  7-day grace and `pool migrate restore`; deletion re-checks everything,
  is journaled for other PCs and resumable; a mass-delete guard (50 % of the
  pool or 10,000 objects) needs `--force` or a second GUI confirmation.
  GUI: step "5. Clean up" in the migration wizard.

- **rclone version check.** `rpool doctor` adds an `rclone-support` row:
  FAIL below rclone v1.64.0 (every mount passes `--vfs-cache-min-free-space`
  and the diagnostics bundle uses `rclone config redacted`, both added in
  v1.64.0) and WARN below v1.74.3 (fixes CVE-2026-49980 in `--rc-serve`,
  which RPool's helper daemon uses). The GUI shows a banner under the top bar
  when the configured rclone is missing or too old.
- **Diagnostics bundle.** `rpool doctor --bundle FILE.zip [--local-only]
  [--json]` (GUI: Settings › General › Export diagnostics…) writes a ZIP with
  versions and build info, the doctor report, `rclone config redacted`, RPool
  settings and mount registry entries without secrets, bounded tails of the
  operation history and of each known workspace's mount logs, and its
  monitoring status/history. RPool redacts every file again (secret-named
  fields and flags, URL credentials, bearer tokens, private keys, age
  identities, token-shaped strings, e-mail addresses); `manifest.txt` lists
  the files, what was left out and the rules. Stored (uncompressed) ZIP
  written without a new dependency. Tests plant fake secrets in every source
  and check that none reach the archive.
- `scripts/ci-local.sh` runs fmt, check, clippy (report-only), tests,
  ignored tests when rclone and age are installed (no FUSE/`e2e_*`), and a
  Windows cross check when that target is installed.
- Docs: DEVELOPMENT.md describes the current Git/build workflow and GUI
  areas; README "Current limitations" updated; the Crypt Secret Portability
  state file is marked historical with the 2026-09-24 B6 results.

- **Fix: uploaded data was downloaded again right after its upload was
  verified.** The same process read every new shard back 2 times (v6) or 3
  times (v7): once after the upload (kept), again in the post-upload verify,
  and again when publishing a v7 snapshot. A process-wide record of objects
  already fully verified now skips the full read when a fresh stat shows the
  same size and modification time; the first readback of every upload and
  explicit `verify`/scrub/repair/migration reads are unchanged. Measured in
  Docker (FUSE, RS 2+1): received bytes during upload went from 2–3x sent
  to sent + a few KB; idle traffic stays at the event-folder listing
  (≈1–2 KB per remote per sync) with no shard reads
  (`scripts/linux-docker/idle-traffic-e2e.sh`).
- **Fix: a workspace could not be mounted after changing upload options**
  ("finish existing upload/snapshot plans with the previous pool layout…").
  Pending uploads now finish with the previous layout during that mount and
  the new shard size/placement/K/M applies on the first mount with nothing
  pending; CLI and the Drive page say so. Membership changes still need
  "Apply pool changes" (`scripts/linux-docker/layout-change-e2e.sh`).
- **Files › Library works like a file explorer** (names only): path bar,
  Back/Forward/Up, folders first, sortable Name/Size/Type, double-click to
  open a folder, List or Icons view, search in the folder or the whole drive.
- **Storage › Providers shows connected providers as a grid of cards**
  (1–4 columns by window width) with usage, type, encryption status and the
  crypt remotes on each provider.

- **Network monitoring of mounted pools.** Every mount process counts the
  bytes it moves to and from each account (in the rclone layer): sent,
  acknowledged by the provider, verified by readback, and received, plus
  1 s / 10 s rates, running transfers, ok/failed/retried operations and the
  last error. It writes `<workspace>/.rpool/net-status.json` every second,
  per-minute history to `.rpool/net-history/<day>.jsonl` (kept 90 days),
  and registers itself under `<config>/mounts/` while it runs. Alerts:
  uploads waiting but nothing sent for 3 minutes, errors in the last minute,
  an account failing for a minute. Only mounted pools are monitored.
  - GUI: a new **Monitoring** page (left menu) with a card per mounted pool
    (also pools mounted from the CLI): queue, last sync, alert banners and,
    per account, an Uploading/Downloading/Idle badge, a 10-minute rate
    chart, totals and errors; a History tab with 1 h / 24 h / 7 d / 30 d.
  - CLI: `rpool mount monitor [--pool P | --workspace W] [--watch] [--json]
    [--history-minutes N]`.
- **Several pools mounted at once from the GUI.** Each mounted pool has its
  own session; switching pools on the Drive page never stops another one,
  a "Mounted pools" strip lists them with Unmount/Show, and closing the
  window stops all. Starting is refused when the pool, the workspace (also
  nested) or the mountpoint is already used — by this GUI or by a mount
  started from the CLI or another GUI — and a free drive letter is offered.
- WebDAV `423 Locked` answers to a write are retried with backoff (the
  write was refused before anything was stored).
- Checked: Linux FUSE in Docker with two pools mounted at once
  (`scripts/linux-docker/monitor-e2e.sh`: traffic, drained queue, registry,
  CLI text/json, cleanup and history), plus the pool sync, migration and
  server-copy suites with and without native crypt.

- **Fix (Windows): files written to a WinFsp drive were not saved**
  (`RPool WinFsp cleanup/close of <file>: Access is denied (os error 5)`).
  Sealing a written file flushed it through a read-only handle; Windows'
  `FlushFileBuffers` needs write access (Unix `fsync` does not), so every
  written file failed to seal. The flush now uses a write handle on Windows
  (no create/truncate; Unix unchanged), the same pattern is fixed in rename
  and workspace/peer-snapshot state saves, namespace/intent replacement
  retries briefly on transient sharing errors (antivirus, indexers), and
  the log names the failing step and path. Compiled for Windows here; to be
  verified on Windows by copying a file (also 4 GiB) to the drive.

- **Storage speed test: find the slow account of a pool.** `rpool pool
  speed-test <NAME>` and `rpool provider speed-test --remote R…` write random
  test files to every account (one account after another), read them back,
  verify them (BLAKE3) and delete them, then report per account: first
  operation (provider cold start, e.g. Drime ~32 s), latency, upload and
  download rate (KB/s below 1 MB/s; files/s for many-file runs), the upload
  and download bottleneck and, for a pool, the expected pool speed from its
  RS coding and placement. `--size-mib` 1–4096 per account and `--files`
  1–4096 choose one large file or many small ones; data is streamed (never
  held in memory or staged), free space is checked first, Ctrl-C stops and
  still cleans up, and folders that could not be deleted are listed.
  `--json` prints the report the GUI shows.
  - GUI: a "Speed test" card in Storage › Pools (selected pool) and
    Storage › Providers (ticked remotes) with Quick / Large file (256 MiB–4
    GiB) / Many small files / Custom presets, a confirmation from 1 GiB,
    live progress, and per-account bars with bottleneck and slow-start
    badges.
  - Real accounts: 7 accounts at 16 MiB; a 4-account cloud pool (Drime is
    the bottleneck: 0.4 MB/s up, 32 s cold start); 1 GiB single files on
    SMB/SFTP; 64 small files. No test folder left behind.

- **Fix: uploads into a new folder no longer race to create it.** Parallel
  shard uploads let rclone create the same new parent folder several times
  at once, and some servers reject the loser: `put` to a pool with an SFTP
  server on Windows failed every time (`mkParentDir failed`), and WebDAV
  answered `423 Locked`. RPool now creates each parent folder once per
  process, one at a time per remote, before uploads and copies; when that
  `mkdir` fails the upload runs as before. Checked: SMB + SFTP pool put/
  verify/get 6/6 (old build 0/3), real-cloud migration e2e with the SFTP
  remote kept (8/8), Docker WebDAV e2e with 8 workers.

- **Faster cloud operations (migration, put, reads).** Measured on real
  clouds (Dropbox, Koofr, Drime, Filen; 3 archives of 2–4 MB, RS 2+1, 8
  runs): `pool migrate run` 1,650–1,940 s -> 136–232 s (8–12x), `put` of the
  three files ~470 s -> ~265 s, `pool migrate plan` ~137 s -> ~57 s.
  - One persistent `rclone rcd` per RPool process serves read-only calls
    (stat, ranged reads, listings, hashes) over a private unix socket
    (Windows: localhost TCP with random credentials in the environment).
    Some providers pay a ~30 s cold start in every new rclone process (Drime:
    32 s first read, then ~1 s); readbacks and journal reads now pay it once.
    Writes stay subprocesses. Any transport problem falls back to a
    subprocess for that read; `RPOOL_RCLONE_DAEMON=0` turns it off. The
    daemon is stopped on exit (`core/quit`, also through wrapper scripts)
    and a crashed run's daemon is removed by the next start.
  - `pool migrate run --parallel N` (GUI: "Archives at once"; default up to
    4, max 16) migrates several archives at once; each archive keeps its
    claim -> build -> verified -> switch order, and N=1 is the old behaviour.
    Archives that end unknown after a provider error get one automatic
    retry in the same run.
  - Journal records, plan reads and manifest replicas are written/read on
    all remotes at once; a journal record is no longer read back twice.
  - Per-remote limits: at most 16 rclone calls at once per remote
    (`RPOOL_RCLONE_PER_REMOTE`), and one write at a time on Dropbox, which
    rejects concurrent writes (`RPOOL_RCLONE_WRITES_PER_REMOTE`). A write the
    provider rejects for rate limiting (`too_many_write_operations`, 429, …)
    is retried with backoff; other failures stay "unknown outcome".
  - Known: the Windows daemon path compiles but has not been run; a daemon
    killed with SIGKILL together with RPool lingers until the next start.

- **Pool change migration phase 2: server-side copies.** Relocation now
  copies the shards it keeps with `rclone copyto` inside the same remote,
  which the provider performs server-side when it supports it (Dropbox,
  Koofr, Drime, WebDAV COPY, …); otherwise rclone streams the object. Such a
  copy is verified by the ciphertext hash the crypt's base remote reports
  (md5, dropbox hash, …) and read back only when the provider has no hash.
  Shards of a removed account are streamed while readable and rebuilt from K
  shards when not. The plan notes how much is copied server-side.
  `RPOOL_MIGRATE_NO_COPY=1` restores phase 1 (download + upload), and
  `RPOOL_MIGRATE_FULL_SCAN=1` re-reads every source shard before copying.
  - Real clouds (Dropbox, Koofr and Drime kept, Filen removed; 3 archives,
    RS 2+1): data through the PC fell from 30.6 MB to 3.9 MB (Filen
    readable) and from 28.6 MB to 5.9 MB (Filen gone), with rclone crypt and
    native crypt; every replacement restores byte-identical and the old
    objects are unchanged (`scripts/cloud/migrate-server-copy-cloud-e2e.sh`).
  - Docker (`scripts/linux-docker/migrate-server-copy-e2e.sh`, local WebDAV
    server): 49.5 MB -> 10.5 MB and 53.1 MB -> 14.1 MB.
  - Known: a hash match proves a faithful copy but also copies a source
    corruption; use `RPOOL_MIGRATE_FULL_SCAN=1` when in doubt. On bucket
    backends `put` to crypt still fails (a missing key stats as a directory).

- **GUI languages:** English (default), 한국어, 日本語 and 中文（简体）, chosen
  in Settings › General › Language. The change applies immediately and is
  saved with the settings.
  - Every GUI text goes through `tr()`/`trf()` and the JSON tables in
    `src/gui/i18n/`. A test fails if any wrapped text lacks one of the three
    translations.
  - CJK glyphs come from installed system fonts (Malgun Gothic, Meiryo/Yu
    Gothic and Microsoft YaHei on Windows; Apple SD Gothic Neo, Hiragino
    and STHeiti on macOS; Noto CJK on Linux). The selected language's font
    is tried first, so shared Han characters use its glyph forms. Korean,
    Japanese or Chinese file names no longer render as boxes.
  - The CLI, task names in the activity list, log lines and backend messages
    stay in English.

- **Pool change migration (archives).** `rpool pool migrate
  plan|run|status|lost|abandon` moves uploaded archives onto a pool's saved
  policy after accounts or coding change. `plan` publishes a frozen plan to a
  cloud journal; `run --id` works lowest-margin first, builds every
  replacement as a new archive, verifies it, indexes it and records
  `verified`/`switched`, so any PC can resume. Nothing is deleted; provider
  errors are `unknown` (retried), never lost. `pool set` now hints when a
  change affects stored data. The drive is not migrated yet.

- **Browse a pool's drive without mounting.** `rpool pool browse <NAME>
  [--json]` lists the folders and files of the pool's drive (v6 or v7)
  straight from its cloud metadata, read-only and with no workspace. In the
  GUI, Files › Library now picks a pool (no "All pools") and shows that
  drive as a folder tree with search and sizes. The uploaded-archive
  inventory is the second tab, limited to the selected pool.
  After "Apply pool changes" the listing follows the newest metadata
  generation (`epochs/<epoch>`), found in the cloud without a workspace. Checked in
  Docker for v6 and v7, with and without native crypt: remotes are
  byte-identical before and after, and the listing equals a fresh mount.

- **WinFsp is part of Windows builds by default** (`default = ["winfsp"]`;
  its dependencies are Windows-only, so other targets are unchanged). Build
  with `--no-default-features` on a Windows machine without the WinFsp SDK.
  At runtime RPool probes WinFsp's DLL (registry `InstallDir`): without it
  `--frontend auto` (CLI and GUI) uses WebDAV, an explicit `--frontend winfsp`
  says to install WinFsp or use `--frontend dav`, and the Drive › Options hint
  links to the WinFsp download.

- **GUI redesign: grouped by task, responsive, per-section scrolling.**
  - Navigation: Overview, **Drive** (was Storage › Mount), Files, Storage,
    **Health** (was Maintenance), Activity, Settings. Below 960 px the
    navigation shows icons only; the console folds to one line on short
    windows and opens while a task runs.
  - Drive: status and actions, then Connection and Capacity side by side,
    recovery report, conflicts and log. Options, History cleanup (a
    preview → confirm → delete stepper), Import (RPool archives and rclone
    paths) and Maintenance are tabs instead of one "Advanced" list.
  - Storage › Account changes gathers what is done together when an
    account changes: drain a provider, reprocess archives, apply the changed
    pool to a drive, recover after losing an account.
  - Health › Archive check now holds Verify and Status (moved from Files).
  - Settings: General, New-pool defaults, Encryption & paths, Portable
    configuration.
  - Cards, page headers, pill tabs and badges, accent primary buttons and
    red destructive buttons, refined dark and light palettes, and a theme
    switch in the top bar.
  - No page scrolls sideways. Pages scroll vertically, and lists, logs,
    tables and side-by-side panes scroll on their own. Two-column layouts
    stack below about 1060 px.
  - New GUI coverage of CLI options: `provider health --remote`,
    `manifest verify|replicate --remote`, `repair --quick` (follows the
    scrub depth), `doctor --local-only`, and per-upload `put --pool`
    overrides that no longer change saved defaults. Doctor runs off the UI
    thread.
  - Fixed: importing from rclone failed when archive imports were listed.
  - A test renders every page and tab at 580, 960 and 1600 px wide, in
    dark and light, and fails on any content wider than the window. Debug
    builds can save screenshots of every page at three sizes with
    `RPOOL_GUI_SNAPSHOTS=<dir> rpool gui`.

- **Import files stored with plain rclone** into a drive: `rpool mount
  --virtual-drive … --import-from remote:path [--import-to folder]
  [--import-batch-gib N] [--import-conflict skip|rename]`, and in the GUI
  (Mount → Advanced).
  - The source is only read.
  - Uploads run in batches, so local disk holds one batch.
  - A journal resumes an interrupted run without duplicates.
  - Existing drive files are never overwritten.
  - Progress is written to `import-status.json` for the GUI.
  - Checked end to end in Docker (`scripts/linux-docker/rclone-import-e2e.sh`,
    single PC and v6 with a second PC).

- **Unsaved WebDAV writes are recovered, not stranded.** When a WebDAV
  mount stopped before rclone wrote its cache back (a crash or kill), the
  next native mount, or the next pool-sync mount, imports those writes
  itself:
  - Only entries rclone marked dirty and holds completely are imported.
  - A file goes back to its own path when the WebDAV session read it first,
    when its current version is this PC's own unsynced write, or on a
    single-PC drive. Otherwise it becomes `name (recovered <id>).ext` next
    to the original. Nothing is overwritten, and peers' concurrent edits
    stay v6 conflicts.
  - Incomplete, unreadable or unnamed entries are kept in
    `recovered-native-cache/<id>` and listed. A cache with nothing to keep
    is removed.
  - Recovery keeps a journal, so an interrupted run resumes without
    duplicates.
  - The CLI prints a summary. The GUI mount screen shows the restored files,
    the copies to review and the kept entries.
  - Checked end to end in Docker (`scripts/linux-docker/cache-recovery-e2e.sh`,
    single PC and v6 with a peer edit).

- **Native by default.**
  - `rpool mount --frontend` now defaults to `auto`, in the CLI and the GUI.
    It uses the native frontend where available (Linux FUSE; Windows WinFsp
    in `winfsp` builds), otherwise WebDAV. Pass `--frontend dav` to keep the
    previous behaviour.
  - Native frontends now serve pool-sync (v6) workspaces. Open files keep
    their revision while peers update them, and edits descend from the
    bytes they were built on, so concurrent edits become preserved
    conflicts.
  - Native frontends also serve v7 (pool sync with history deletion).
    Renames, including atomic saves (temp file renamed over the target),
    keep the file's identity, so a save becomes the next revision instead
    of a delete plus a new file. A rename v7 cannot express safely returns
    EXDEV/EBUSY (`STATUS_NOT_SAME_DEVICE`/`STATUS_DEVICE_BUSY` on Windows),
    so applications fall back to copy and delete.
  - Bounded shared and shared-root workspaces stay on WebDAV.
  - FUSE seals a file on its last close (`release`) and on `fsync`, not on
    every `flush`, so `open; dup2; close` no longer seals an empty file.
  - New GUI pools default to native crypt.

- Native crypt now covers mounted drives. For pools with `native_crypt`,
  RPool encrypts the virtual drive's shard and manifest uploads and its
  pool-sync (v6) and v7 snapshot metadata itself: content and names, in
  rclone crypt format. Readback still goes through the rclone crypt
  remotes. Verified end to end with rclone over local directories, plus a
  routing control: a crypt remote the native gate refuses is never written
  when native crypt is on. The legacy shared root keeps rclone crypt.

- Mounted drives no longer report 0 bytes free for long stretches:
  - `sync` no longer clears the capacity snapshot.
  - Capacity refreshes in its own worker, at least every 60 s, instead of
    waiting behind uploads.
  - The last snapshot keeps serving until the next one completes.
  - Account quotas are queried concurrently.
  - Reporting stays conservative: a snapshot expires after 120 s, reports no
    additional space once pending writes or namespace events change, and a
    failed refresh reports none.
- The mounted volume is labelled with the pool name (`--volname`) instead of
  rclone's generated `webdav{…}` name.
- GUI: the Mount screen is reorganized. The top shows the status and the
  primary actions, followed by the essential drive settings and a capacity
  verdict ("Writable" or "Not writable yet" plus reasons) with a per-account
  table. Account identities are edited as a table, and everything else sits
  under Advanced. CLI arguments and saved settings are unchanged.
- GUI: account capacity/outage identities are now edited in Storage › Pools,
  directly under the pool capacity estimate they drive. The table lists the
  pool's backing accounts (resolved even when a quota query fails) with
  their backend type. **Suggest** fills empty fields (each account
  independent, one outage group per provider type) for review before
  saving. Saving updates only those accounts and recalculates the estimate.
  The Mount screen shows only a summary with an "Edit in Pools" link.
- GUI now covers the remaining CLI-only features:
  - Settings › Portable configuration: package export/import (`rpool
    export`/`import` with age, with a dry-run validation and a confirmation
    before import), the legacy JSON `config export`/`import`, and the
    active settings paths (`config paths`).
  - Mount › Advanced › History cleanup: `--retention-report` preview, then
    `--apply-retention --exclusive-archive-ownership --keep-previous`.
    Deletion is enabled only after a successful preview for the same pool,
    workspace and limit, plus a confirmation.
  - Mount › Advanced › History: a one-time `--diagnostic-read-only` mount for
    v7 pools.
  - Maintenance › Metadata: `inventory add` for a single manifest.
- GUI: the Mount screen offers the native frontend (FUSE on Linux; WinFsp in
  `winfsp` builds) and a read-only option for local online drives, saved per
  pool.

## 0.8.0 — 2026-09-30

- Native Windows WinFsp frontend (opt-in build `--features winfsp`, WinFsp
  installed): `rpool mount --virtual-drive --frontend winfsp`. It is compiled
  and statically checked but not yet run on Windows; see
  `docs/NATIVE_MOUNT_CRYPT_PLAN.md` "M4 status". Also fixes a phantom file
  in the filesystem core after a failed final seal.

- Native Linux FUSE frontend (opt-in): `rpool mount --virtual-drive --frontend
  fuse [--native-read-only]` mounts a local virtual-drive workspace through the
  filesystem core, with no rclone mount or WebDAV loopback. `close`/`fsync` are
  the local durability points; sync stays asynchronous. Pool-sync and shared
  workspaces keep the DAV frontend, which remains the default.

- Internal: `src/mount/fs_core`, a protocol-independent filesystem core with
  handle APIs over the virtual drive (native mount milestone M3a). `fsync`
  is the local durability acknowledgement; upload never gates it. No frontend
  uses it yet; DAV directory create/remove now share the drive's rules.
  M3b adds test-only crash points, a crash matrix, randomized model traces
  and a stalled-uploader test; they fixed `rename(x, x)` of a missing file and
  sibling conflicts for files recreated after a pending delete.

- `rpool config paths` prints the active settings file paths as JSON (no file
  contents). Portable config bundles now carry the GUI encryption preferences
  (entropy bits, filename/directory encryption, never passwords); import
  validates them, and bundles without them keep the local preferences.
  `scripts/portable-config-path-test.nu` checks this against the real CLI in
  an isolated home.

- Opt-in native crypt writes per pool (`pool set --native-crypt`, GUI
  "Encrypt in RPool"). `put --pool` and reprocess encrypt shards in RPool in
  rclone crypt format and upload them to the crypt remote's base; readback
  still uses rclone crypt. Unsupported crypt options, wrapping bases and
  `RCLONE_CRYPT_*`/`RCLONE_CONFIG_*` overrides are refused. Mounts and other
  commands keep using rclone crypt. Pools without the flag are unchanged.
  Milestone M2 of `docs/NATIVE_MOUNT_CRYPT_PLAN.md`.

- Internal: `src/crypt`, an rclone-crypt-compatible format library (keys,
  obscure/reveal, streaming and ranged data, standard/obfuscate/off names).
  It is milestone M1 of `docs/NATIVE_MOUNT_CRYPT_PLAN.md`, verified two-way
  against rclone on local directories. Nothing uses it yet; behaviour is
  unchanged.

- Safer native mount shutdown. Before quitting rclone, RPool now asks rclone to
  upload its delayed (60 s) write-back queue into the still-running WebDAV
  backend and waits up to 90 s for it to empty. rclone writes its output to a
  private `.rpool/rclone-mount.log` (the previous session is kept as
  `rclone-mount.previous.log`) instead of pipes, so it cannot be killed by
  SIGPIPE if RPool exits first. When a macOS NFS stop is uncertain, the WebDAV
  backend now stays up until rclone exits instead of disappearing under a live
  kernel mount.

- Default data shard size is now 64 MiB (was 220 MiB). Saved pools keep their
  stored `shard_mib`; existing manifests are unaffected. Shard sizes are
  limited to 1–4096 MiB in CLI, GUI and pool validation, and MiB→bytes
  conversion is centralized. The mount capacity search now simulates up to
  262,144 physical shards, so multi-TiB pools are not under-reported with the
  smaller shards.

- Pools accept an optional `max_object_bytes` provider object limit
  (`pool set --max-object-bytes`, GUI "Provider object limit"). Encrypted
  (rclone crypt) shard object size is checked before upload; coded manifests
  reject data shards larger than `shard_size`.

- Pool capacity now foregrounds summed independent account storage after
  data/parity overhead. Unverified backing accounts get a separately labelled
  independence what-if estimate; actual admission/OS free space remains
  conservative. Resilient partial stripes no longer show a false zero upper
  bound merely because a full stripe needs more outage groups.

- Pool provider selection now adds discovered crypt remotes at `name:` without
  appending the GUI default folder. Existing saved destinations are unchanged.

- Provider health now probes encrypted remote roots rather than appending Pool
  storage prefixes, preventing false missing-directory failures. A Windows-only
  unused-argument build warning in pool transition durability handling is fixed.

- Added selectable `capacity-first` placement for heterogeneous account quotas.
  It prioritizes the largest remaining account budget without Resilient's
  provider-outage bound; parity remains but a provider outage may be unrecoverable.
  Existing `resilient` placement and saved defaults retain their behavior.

- Documented the phased online-write/native-frontend plan and added aggregate
  DAV write diagnostics. Content-Range now validates received body length before
  sealing; local tests distinguish one fragmented write from repeated full PUTs.

- Per-pool machine-local mount profiles restore workspace, automatic history deletion, cache and other options on pool selection. Save explicitly or on launch; legacy global cache settings remain safe defaults.
- Existing online workspaces use validated current upload policy for compatible configuration edits. Explicit source-preserving Apply pool changes stages a fresh metadata generation for changed membership and keeps the selected pool/workspace path. Current known files and sealed writes are verified before activation; historical/native recovery data stay in a retained backup, not silently discarded or claimed migrated.

- Online mount startup separates required metadata refresh from pending uploads/GC and moves capacity reporting off the control loop. Online unmount cancels supervised remote work and retains pending local data instead of forcing a final full cloud sync. Explicit sync remains available; legacy bounded coordinator bootstrap and replica mode retain their existing behavior.
- Mount adapter releases its OS lease explicitly on drop, preventing an inherited file descriptor from delaying immediate remount; durable surviving-process fences remain enforced.

- Completed Reprocess plans can supply exact verified replacement archives to recovery without duplicate uploads; full mounted paths are retained. Explorer no longer receives unsupported quota properties when capacity is stale/missing: the DAV bridge reports known usage and zero verified additional free space until a fresh sample is available, avoiding rclone's synthetic 1 PiB fallback.

- Explicit account-failure recovery to a differently named writable pool/workspace on remaining accounts, preserving the source. GUI/CLI expose verified-copy recovery and explicit read exclusions; unresolved data remains reported. Ordinary membership/retention guards remain in place. Mount startup stages are logged before cloud synchronization so a running process is not mistaken for a mounted drive.

- GUI mounts default to online/on-demand files with automatic pool metadata sync; explicit replica mode and legacy workspace guards remain. Cache limits and online/replica preference persist locally via Save or mount/sync launch. Cleanup reporting includes bytes reclaimed on cache startup. Existing replica files and uncertain native recovery data are never silently migrated or deleted.

- Configurable native mount cache size/free-disk targets, GUI pending-spool budget, and access-based clean-shard LRU with pre-download admission. Dirty/open native data stays protected; native limits are soft and replica files/recovery data are not cache-evicted.

- Automatic pool sync (`--virtual-drive --pool-sync`): immutable metadata replicated inside existing encrypted pool destinations, no shared-root setup or coordinator PC. New namespace/workspace v6 preserves original + every worker-labelled concurrent edit and exposes structured GUI conflict groups. Publication is acknowledged only after all configured metadata replicas verify it. Per-workspace `history_limit` config is saved for future retention, **not enforced**; append-only peer history/bootstrap limits remain. Revision-changing reads require remount to fence unconditioned native range requests. No automatic legacy migration or real-cloud/native validation.
- Cloud-authoritative shared drives now require successful startup synchronization before mounting; GUI/CLI default to zero previous revisions. File contents remain lazy downloads; stale edits remain local recovery data.
- Opt-in bounded shared virtual-v5 history, GUI/CLI: one designated coordinator activates complete checkpoints, retains latest + configurable previous versions (default 0: latest only), and journals exact owned-object reclamation. Offline clients no longer pin historical cloud data; stale unsynced operations are isolated locally. Publication is not acknowledgement. Attempt-ledger sweeps track interrupted/late uploads, and durable high-water checks reject rollback before GC. NEW workspaces required; legacy/imported archives are not auto-deleted. Prior native cache is isolated intact on bounded restart. Real multi-PC/native deployment remains unverified.

- Opt-in metadata-first virtual drive via authenticated persistent loopback DAV: lazy verified shard reads, group-local RS recovery, bounded clean cache, durable write spool, live causal metadata exchange and worker-labelled conflict copies. Incoming replacements of already served paths appear as copies until remount; native handle-coherent replacement and real WinFsp/FUSE deployment remain unvalidated.
- Provider quotas are queried dynamically. Non-secret account/outage declarations separate overlapping budgets from correlated failures; capacity/admission use the selected placement and exact per-domain budgets. Virtual usage excludes parity/cache and is exposed through DAV quota. Explicit spool export and clean-cache trimming retain remote history; bounded-v5 retention is a separate opt-in policy. No automatic corrupt-checkpoint rollback.

- Quota-aware mount writeback excludes unknown/unavailable accounting targets without changing Pool policy or old reads. Mount panel displays exclusions, local logical usage and conservative parity-aware capacity estimates. Explicit unmounted migration copies and verifies affected active archives, switches references with durable receipts and publishes manifest-only shared successors; originals/history remain stored. OS filesystem capacity remains local-disk-based.

- Delayed bounded hedged RS downloads: passive stall/progress estimates, verified per-read staging, early per-group recovery and cooperative cancellation of losing requests. Two-group staging window and reserved parity slots remain within the worker cap. Superseded slow candidates are retained for required recovery; parent cancellation/deadlines and fatal adapter errors remain visible. Single-worker reads retain non-speculative recovery. No real-cloud latency claim.

- Fair bounded upload/download dispatcher, cross-group direct restores, worker-free retry backoff, overlapping bounded parity generation/uploads and immediate per-shard checkpoints. Restore-only parity fallback now includes exhausted timeout/transient/rate-limit errors; local-output and auth/cancel failures remain terminal, and acknowledged writes are not replayed after readback failure.
- Optional Resilient placement resolves known backing aliases and rejects per-group target concentration above the parity budget. Compatibility round-robin balances configured names; free-ratio no longer silently exceeds its balanced group ceiling. Existing Pool policies are unchanged. Live multi-cloud speed/outage validation remains outstanding.

- Optional shared workspace namespace with encrypted immutable revision exchange, causal offline-edit detection, worker-named conflict copies, shared logical deletion and edit/delete preservation. GUI/CLI accept a shared root and worker name. Incoming filesystem changes are applied only during cache-empty unmounted reconciliation; mounted mode exchanges revisions without replacing files. Catalog v2 protects shared ancestry from older binaries; interrupted applies retain recovery copies.

- Read/write Pool drive via a persistent local workspace and rclone/WinFsp/FUSE. Independent GUI mount task, explicit verified imports, atomic local catalog, verified background archive versions, retained deletion history and restart-safe cache handling. Full local disk space is required; no on-demand/distributed namespace claim.

- Reprocess supports provider/policy drafts, changed-layout summaries, verified-copy readiness estimates, persisted plans and safe per-item resume. Original archives remain intact; completed replacements are revalidated before reuse.
- Reprocess completion receipts and inventory replacement are atomic; OS locks prevent duplicate plan execution and concurrent inventory-add races.

- New crypt remotes now point directly at the provider's configured remote default path: `/data` becomes `provider:/data`, without an encryption parent or unique child directory. Existing crypt paths and keys are unchanged.
- Removed the redundant encryption parent-folder controls. Historical `root` settings/CLI arguments remain accepted but ignored. Version stays 0.6.0 until the next batched update.

## 0.6.0 — 2026-09-28

- Bundled provider connection and automatic missing-crypt provisioning, with existing keys preserved.
- Added Settings encryption defaults (1024-bit password entropy by default), configuration status indicators and automatic refresh after the connection wizard exits.
- Added encrypted-provider pool picker and explicit-source, copy-only reprocessing.
- Fixed crypt provisioning to resolve the provider's remote default path before adding the relative encryption parent and unique child folder.
- Fixed Windows-only unused-mut warning in reprocessing directory creation.
- Source changes are managed directly in Git; versions are batched according to docs/VERSIONING.md. No archive-format migration or existing crypt relocation.
- Validation: macOS default 189 passed and optional OpenDAL 200 passed (12 ignored in each), release build passed with warnings denied. Windows/Linux GUI and live-cloud execution were not validated for this batch.

### Storage implementation carried into this batch

- Introduced storage contracts, synthetic Memory/Unix Local adapters and optional test-only OpenDAL Memory.
- Unified rclone execution, verified read/write/repair/migration and admin/diagnostic boundaries.
- Preserved crypt portability and legacy root domains; explicit manifest replication/recovery now retains source bytes.
- Removed retired bridges and unused historical files using an explicit cleanup list.
- Validation and limitations: docs/architecture/verification.md. No release readiness or Windows/Linux execution claim.
- The former 0.5.16 reservation is superseded by the batched semantic-version policy.

## 0.5.15

### Crypt Secret Portability — B1-B7

- Added a strict schema-v1 `SecretBundle` that stores only rclone-obscured `crypt` `password` / optional `password2` values; no deobscure API is provided.
- Added in-memory `rclone config dump` extraction that ignores credentials from non-crypt remotes and never writes the full dump to disk.
- Added streaming age encryption to `secrets/rclone.age` with no plaintext secret temp file and no exported private identity.
- Added exact `--no-obscure` restore with schema/name/type/structure validation and byte-for-byte obscured-value verification.
- Added format-aware transaction/rollback handling for encrypted and plaintext rclone configs, including encrypted recovery snapshots and fail-closed interrupted recovery.
- Added ignored real-tool B6 tests for local+crypt sentinel recovery, wrong/missing age identity, corrupted vaults, optional password2, multi-remote behavior, and idempotency.
- Added top-level `rpool export` / `rpool import` orchestration. The artifact binds `config/portable-config.json` to `secrets/rclone.age` by BLAKE3 digest so mixed exports are rejected before mutation.
- New crypt-secret generation uses independent 1024-bit OS randomness for each remote's `password` and `password2`; existing crypt keys are never auto-rotated or backfilled.
- Retained legacy `rpool config export/import` as JSON-only portable-settings commands that intentionally refuse crypt-aware bundles.

### Maintenance UI — C1

- Added a persistent integrity summary written by scrub and repair operations.
- Maintenance > Integrity now shows the last recorded healthy, missing, corrupt, recoverable, and unrecoverable counts.
- Integrity summaries survive GUI restarts and refresh automatically when a scrub or repair task finishes.
- Split the Integrity screen into state, summary, and action modules in preparation for the remaining Maintenance redesign steps.

### Maintenance UI — C2

- Rebuilt Scrub as a dedicated workflow with Library-file or direct-manifest target selection.
- Added explicit Quick and Full BLAKE3 modes plus a pre-run summary describing target, coding, original size, and worker count when known.
- Added shard-count structured progress events so scrub progress is shown independently from raw rclone logs.
- Persist integrity snapshots now retain non-healthy shard details for restart-safe result inspection.
- Added a last-check issue table listing shard, status, coding group, remote, and diagnostic detail.
- Kept Repair available as a compatibility control pending the dedicated C3 workflow.

### Maintenance UI — C3

- Linked Repair directly to the most recent Scrub result and require the selected target to match that snapshot.
- Added persisted per-group recoverability analysis so provider-error, recoverable, and unrecoverable groups remain distinct after restart.
- Added group selection plus select-all/clear controls; only proven recoverable groups can be selected.
- Added `rpool repair --group <N>` for safe repeated group-scoped repair.
- Selected-group repair performs a Full BLAKE3 pre-check even when the previous Scrub was Quick, and verifies the selected groups again after reconstruction.
- Provider/transport errors block only affected selected groups instead of being silently treated as erasures.
- Added item-count progress for the reconstruction phase and reset item progress cleanly between scan/repair phases.
- Removed the legacy Repair control in favor of the scrub-linked workflow.


### Maintenance UI — C4

- Consolidated Maintenance into Integrity, Metadata, and Diagnostics work areas.
- Moved manifest replica verification/repair/recovery and inventory rebuild into a single Metadata screen.
- Reworked Doctor into an in-GUI diagnostics table with OK/WARN/FAIL/INFO status presentation.
- Added integrity-snapshot readability to Doctor so damaged local maintenance metadata is surfaced explicitly.
- Kept inventory and integrity snapshots rebuildable/advisory; manifests and remote shards remain the source of truth.
- Added obsolete Maintenance single-file modules to the upgrade cleanup list.


## v0.5.14 (in development)

### GUI redesign — Storage

- B1: Rebuilt Storage > Providers around a single physical-provider table with capacity, used/free values, reachability, and latency.
- Reused the existing asynchronous usage refresh to collect provider health and quota in one pass instead of launching a separate child command.
- Kept virtual rclone layers (union/crypt/chunk/chunker) out of the capacity list; rows represent resolved physical capacity targets.
- Moved provider migration controls behind a collapsed tools section while preserving the existing drain command path.
- Migrated the Providers screen to a folder module in preparation for the provider-details step and added the retired single-file module to upgrade cleanup.
- Added provider selection and a details pane showing the physical backing path, configured default root, used/free/total capacity, latency, health errors, and linked crypt remotes.
- Extended the background provider refresh with crypt-to-physical backing mappings so the details pane does not run rclone discovery on the UI thread.
- On Windows, default GUI launches and explicit `rpool gui` invocations relaunch as a `CREATE_NO_WINDOW` child, while CLI commands retain normal console behavior.
- Rebuilt Pools as a list/details workflow showing crypt targets, unique failure domains, Reed-Solomon policy, placement, raw backing capacity, estimated usable free space, and single-provider failure-safety status.
- Counted multiple crypt remotes that resolve to the same physical backing as one failure domain for pool safety analysis.
- Replaced the direct provider drain button with a four-stage migration workflow: Preview, backend validation, explicit confirmation, then execution.
- Migration preview runs the real `provider drain --dry-run` path, captures the exact shard move plan, and is invalidated whenever migration inputs change.
- Risk-reducing overrides and source deletion now require a validated preview plus explicit confirmation; source deletion remains last after copy, full verification, manifest update, and replica write.

## v0.5.13 (in development)

### GUI redesign — Jobs / Progress

- Unified task and upload queue states under the shared `JobStatus` model.
- Split task metadata/progress from raw stdout/stderr logs.
- Added a structured internal progress protocol enabled only for GUI-launched child operations.
- Added logical completed bytes, actual network bytes, transfer rate, ETA, and batch position to `TaskProgress`.
- Added upload progress for data/parity work and restore progress for direct/reconstructed shards.
- Reworked the bottom operation panel so progress is primary and command/raw logs live under collapsed Details.
- Added a reusable exact-width task progress widget.
- Fixed the Nushell cleanup message syntax that previously treated `file(s)` as interpolation.
- Rebuilt Jobs into separate Running, Queue, and History sections.
- Integrated the upload batch queue with the shared `JobStatus` presentation.
- Switched GUI history viewing/pruning to direct local history access so it does not consume the single child-operation slot.
- Added automatic Jobs/Dashboard history refresh when GUI-launched operations finish.
- Added reusable job-status badges plus shared operation-name, truncation, and duration formatting.
- Migrated Jobs to a folder module and added the retired `src/gui/screens/jobs.rs` path to upgrade cleanup.
- Added expandable current-task details with the exact command preview plus raw stdout/stderr/system output.
- Added selectable History details with recorded failure messages, timing, target, and job ID.
- Added safe in-session Retry for failed/cancelled jobs by retaining the exact original GUI invocation in memory.
- Integrated upload retry with the existing batch queue so a failed/cancelled upload item is returned to the queue and the batch can continue after a successful retry.
- Deliberately do not reconstruct executable commands from persisted history records; stored history remains descriptive unless the original GUI-session invocation is still available.

## v0.5.12

### Build hotfix and upgrade cleanup

- Explicitly typed GUI pool-name collection as `Vec<String>` to prevent slice inference errors during `collect()`.
- Updated egui 0.36.2 drag-and-drop handling from the removed `DroppedFile.path` field access to `DroppedFile::path().to_path_buf()`.
- Added `scripts/update-cleanup.nu` with `--dry-run` support for removing obsolete GUI source files left behind by in-place upgrades.
- Kept the existing explicit folder-module paths as a second layer of protection against stale source files.
- No storage, crypt, manifest, or upload-policy behavior changed.

## v0.5.11

### GUI module-layout hotfix

- Fixed Rust `E0761` module ambiguity when older single-file GUI modules remain beside newer folder-based modules after an in-place ZIP update.
- Pinned the migrated `state`, `dashboard`, `maintenance`, `inventory`, and `upload` modules to their explicit `*/mod.rs` paths.
- This keeps in-place upgrades compatible even when stale legacy `.rs` files are still present.
- Removed the unused unsized `capacity_bar` wrapper; the dashboard continues to use the shared sized capacity bar.
- No storage, crypt, manifest, upload, or GUI workflow behavior was changed.

## v0.5.10

### GUI redesign — patch 6

- Reworked Files > Upload around storage pools as the default destination model.
- Added multi-file selection and desktop drag-and-drop with a visible per-file queue.
- Added sequential batch execution through the existing `rpool put` path; failures/cancellations pause the batch while keeping remaining files pending.
- Moved manual one-off destinations plus shard/worker/retry/placement/RS controls under a collapsed Advanced section.
- Kept custom Archive ID available only for single-file uploads; multi-file uploads generate IDs automatically.
- Added a compact upload preflight summary for files, target, coding policy, and encrypted destination count.
- Added shared preflight validation that blocks upload for missing files, invalid pool/manual policy, invalid RS parameters, or known non-crypt destinations.
- Kept low-level crypt enforcement authoritative when GUI crypt discovery is temporarily unavailable.
- Cached pool definitions in GUI state so the upload summary does not reread pool configuration every frame.
- Kept archive format, CLI storage behavior, manifest v2, and crypt write enforcement unchanged.

## v0.5.9

### GUI redesign — patch 5

- Rebuilt Files > Library as the primary inventory-backed file browser.
- Added search across file names, archive IDs, manifest locations, pool labels, and storage remotes.
- Added pool and erasure-coding filters plus sortable Name / Size / Pool / Coding / Created columns.
- Added file selection with a dedicated details pane for archive ID, manifest source, coding, remotes, size, and inferred pool.
- Added direct Restore / Verify / Status transitions that prefill the selected manifest and reuse the existing command workflows.
- Kept live health explicit: inventory entries show `Not checked` because the rebuildable inventory cache does not store current remote health.
- Pool labels are shown only when resolved remotes and coding parameters match a configured pool; ambiguous matches are labeled `Multiple`.
- Preserved inventory rebuild access in a compact, collapsible maintenance row.
- Extracted reusable relative-time formatting for Dashboard and Files.
- Kept CLI, archive formats, crypt enforcement, and storage behavior unchanged.

## v0.5.8

### GUI redesign — patch 4

- Rebuilt the Dashboard as a summary-first storage console instead of a provider-card list.
- Added top-level Storage / Files / Health metrics sourced from quota, inventory, and local operational metadata.
- Replaced dashboard provider cards with a compact capacity table using the shared exact-width capacity bar.
- Added pool readiness rows that flag empty pools or references to missing configured crypt remotes.
- Added an Attention section for quota, local metadata, and pool-configuration warnings.
- Added the five most recent task-history records with concise status and relative completion time.
- Added direct navigation links from Dashboard sections to Storage and Jobs.
- Kept storage behavior, CLI behavior, crypt enforcement, and existing work-area screens unchanged.

## v0.5.7

### GUI redesign — patch 3

- Centralized GUI density, spacing, control heights, corner radius, and semantic status colors in `src/gui/theme.rs`.
- Added reusable `capacity_bar`, `status_badge`, `section_header`, and `toolbar` widgets.
- Moved provider usage rendering to the shared capacity bar while preserving exact `used / total` pixel-width behavior.
- Applied the shared status badge to provider availability and task-console state.
- Applied the global GUI style once from the eframe creation context while preserving the active light/dark theme.
- Kept screen ownership, storage behavior, CLI behavior, and navigation structure unchanged.

## v0.5.6

- Replaced the feature-by-feature GUI sidebar with six top-level work areas: Dashboard, Files, Storage, Jobs, Maintenance, and Settings.
- Grouped Inventory/Upload/Restore/Verify/Status under Files without changing their command behavior.
- Grouped Providers/Pools under Storage.
- Added a Jobs area for the current operation and history actions; raw task output remains in the existing bottom console.
- Grouped Integrity/Manifest/System diagnostics under Maintenance; moved inventory maintenance into Files.
- Reorganized GUI screen source files into `screens/files/`, `screens/storage/`, and `screens/maintenance/` folders.
- Preserved existing storage, crypt, manifest, task-runner, and CLI behavior.

## v0.5.5

### GUI refactor — patch 1

- Started the staged GUI redesign without changing visible workflows or storage behavior.
- Split the former monolithic `src/gui/state.rs` into `src/gui/state/app_state.rs`, `persistence.rs`, and `selection.rs`.
- Extracted sidebar navigation ownership into `src/gui/navigation.rs`.
- Added `src/gui/theme.rs` as the single owner for shared GUI layout constants.
- Moved persisted startup-state assembly out of `app.rs`; `app.rs` now focuses on eframe lifecycle and top-level screen orchestration.
- Added `GUI_REDESIGN.md` to keep the multi-patch GUI migration plan in the repository.

## v0.5.4

### GUI as the default entry point

- Running `rpool` without a subcommand now launches the native GUI.
- Global options remain usable with the default GUI path, e.g. `rpool --rclone <path>`.
- `rpool gui` remains supported for scripts and existing wrappers.
- All explicit CLI commands keep their previous behavior.

## v0.5.3

### dotpush/dotpull configuration portability

- Added `rpool config export <file>` and `rpool config import <file>` with `--dry-run` validation.
- Portable bundles contain named pools, `remote_roots.json` data, and portable GUI defaults.
- Machine-local `rclone` executable/path is preserved during import.
- Inventory, task history, resume journals, and rclone credentials are intentionally excluded from the portable bundle.
- Import validates the bundle before writes and attempts rollback to the previous local configuration if an apply step fails.
- Added the `rconfig` Nushell wrapper and `examples/dot-rpool-sync.nu` adapter for pre-`dotpush` capture and post-`dotpull` restore hooks.
- Existing dot-side `rclone.conf` age encryption remains the owner of rclone credentials; rpool does not duplicate those secrets.

## v0.5.2

### Per-remote base paths

- Added persistent `remote_roots.json` configuration for provider-specific default/base paths.
- Added `rpool remote-root list|set|remove` and the `rroots` Nushell helper.
- GUI Settings can add/remove per-remote default paths; crypt target discovery uses the per-remote value before the global GUI fallback folder.
- Capacity discovery now applies provider-specific base paths to physical remotes.
- Fixed crypt/chunker capacity resolution so a configured backing path such as `Instance:/data/crypt` is preserved instead of being collapsed to `Instance:`.
- Bare pool/CLI destination bases inherit configured defaults; explicitly supplied paths remain unchanged.
- Provider health, usage, free-ratio placement, manifest target resolution, and provider drain share the same remote-base resolution rules.
- `rpool doctor` validates remote-root configuration and warns about entries for unknown rclone remotes.
- The mandatory rclone-crypt write boundary from v0.5.1 remains unchanged.

## v0.5.1

### Encrypted storage enforcement

- Remote writes now require an rclone `crypt` destination with data encryption enabled at the storage I/O boundary. This covers data shards, parity, manifest replicas, repair uploads, and provider migration destinations.
- `put` validates all target remotes before planning/upload; pool creation rejects non-crypt destinations.
- Provider drain validates the destination crypt remote before copy, and validates a retained source when it would receive an updated manifest replica.
- Doctor reports pools that reference non-crypt storage targets.
- GUI upload, Pool, and manifest-recovery destination discovery now shows only configured crypt remotes.

### Capacity reporting

- Added rclone backend-type discovery from `rclone config dump`.
- Capacity views exclude `union`, `crypt`, `chunk`, and `chunker` virtual layers.
- Crypt/chunker targets resolve to their physical backing remote for usage, status, provider quota, and free-ratio placement.
- Quota normalization can derive total/free/used from the other two reported fields when a provider omits one value.
- Free-ratio placement shares quota accounting between crypt remotes that resolve to the same physical backing remote.
- Replaced the GUI stock progress bar with an exact pixel-width `used / total` bar.

## v0.5.0

### Continuous integrity

- Added `rpool scrub` with full BLAKE3 verification by default, quick size/existence mode, JSON reporting, recoverability summaries, and optional automatic repair.
- Added `rpool repair` for explicit Reed-Solomon reconstruction of missing, wrong-size, or corrupt physical shards. Repair covers both data and parity shards, validates reconstructed BLAKE3 locally, and verifies the archive again after writes.
- Added `--dry-run` for repair planning.
- Automatic repair refuses to treat transport/provider probe errors as erasures; provider health must be restored before repair proceeds.

### Provider operations

- Added `rpool provider health` for accessibility, latency, quota, pool-scoped checks, and JSON output.
- Added `rpool provider drain` with copy-first migration, full BLAKE3 verification at the new location, atomic local manifest replacement, manifest replica refresh, and optional source deletion.
- Source deletion is opt-in with `--delete-source` and occurs only after copy verification and metadata update.
- When the source provider is retained, its manifest replica is refreshed to the new layout so stale valid manifests are not left behind.
- Provider drain requires manifest v2 and reports that limitation explicitly for legacy v1 metadata.
- Drain refuses layouts that weaken single-provider failure safety unless `--allow-risky` is explicitly supplied.

### Resume and journals

- Added upload completion journals so interrupted uploads retain per-shard completion metadata in addition to the deterministic upload plan.
- Upload journal entries are fully revalidated against remote object size and BLAKE3 before reuse.
- Restore resume state is versioned and stores the expected original size/update timestamp.
- Restore resume now re-hashes every previously completed output range against the manifest before skipping it, automatically invalidating damaged partial output.

### GUI and architecture

- Added GUI **Integrity** screen for scrub/repair workflows.
- Added GUI **Providers** screen for provider health and drain/migration workflows.
- Added dedicated `maintenance/`, `provider/`, and `journal/` domains plus feature-specific CLI/GUI files.
- Manifest format remains v2; v0.5 maintenance features do not require archive migration.
- Cargo check/build remain outside the requested project validation workflow.

## v0.4.1

### Packaging

- Converted the package to an explicit binary-only Cargo target with `autolib = false`, `autobins = false`, and one `[[bin]]` named `rpool`.
- Moved the former crate entry/dispatch from `src/lib.rs` to `src/application.rs`; `main.rs` now registers root modules and starts the application.

### Compatibility fixes

- Updated the GUI for eframe/egui 0.36.2: `eframe::App::ui`, `egui::Panel::{top,left,bottom}`, and `&mut egui::Ui` panel roots.
- Replaced the removed panel `default_width/default_height` usage with `Panel::default_size`.
- Updated the v2 content-root `None` coding branch to an explicit block.
- Removed unused module re-exports and an unused presentation import reported by Rust.

## v0.4.0

v0.4.0 starts the manageability and metadata-safety phase documented in `ROADMAP.md`.

### Pools

- Added persistent named storage pools in the shared rpool config directory.
- `rpool pool list|show|set|remove` manages pool definitions.
- Pools contain remotes plus shard size, workers, retries, placement, and Reed-Solomon K+M defaults.
- `rpool put --pool <name>` resolves the complete upload policy from the pool.
- Explicit put options can override pool defaults; `--pool` and explicit `--remote` are mutually exclusive.
- The GUI Upload page can select an existing pool and then delegates upload policy to that pool.
- Added a GUI Pools screen for creating, loading, editing, and removing pool definitions using the same pool-domain code as the CLI.

### Manifest replicas

- Extracted manifest replication into reusable manifest-domain code.
- Uploads continue to place a full manifest replica on every configured destination.
- Added `rpool manifest verify` to validate and compare provider copies against a reference manifest.
- Added `rpool manifest replicate` to repair/add replicas.
- Added `rpool manifest recover` to restore a local manifest from surviving provider copies.
- Added reusable remote-object read support under `storage/`.
- Added a GUI Manifest replicas screen for verify/replicate/recover workflows.

### Inventory

- Added a local JSON inventory derived entirely from manifests.
- Upload and manifest recovery automatically refresh the cache when possible.
- Added `rpool inventory add|rebuild|list|find|info`.
- Rebuild recursively indexes `.rpool.json` and `manifest.json` candidates and skips invalid candidates.
- The inventory remains a cache; manifests remain the source of truth.

### Task history

- Added append-only JSONL operation history.
- Commands record operation id, type, target, start/end timestamps, status, and a compact error summary.
- CLI argument strings, credentials, and tokens are not persisted.
- Added `rpool history list` and `rpool history prune`.
- GUI child operations are automatically covered because they execute through the same CLI path.

### Doctor

- Added `rpool doctor` and `rpool doctor --json`.
- Added a GUI Maintenance screen for Doctor, inventory list/rebuild, history list, and history pruning.
- Diagnostics cover rclone availability/version, configured remotes, pool validity and remote references, config paths, inventory readability, and history readability.

### Architecture

- Added `ROADMAP.md` as the persistent development plan.
- Added reusable application config path handling under `config/paths.rs`; GUI settings now use it too.
- New domains follow the feature-per-file/folder grouping rule: `pool/`, `inventory/`, `history/`, `doctor/`, nested command folders, and feature-specific CLI schema files.
- Cargo check/build is intentionally not part of this project's requested validation workflow.

## v0.3.0

- Added the native egui/eframe storage console.
- Added Overview, Upload, Restore, Verify, Status, and Settings GUI screens.
- Added background child-process execution, live stdout/stderr, and process-tree cancellation.

## v0.2.0

- Added Reed-Solomon erasure coding and provider quota reporting.
- Added automatic restore reconstruction and failure-domain analysis.

## v0.1.0

- Initial sharded rclone storage implementation.
