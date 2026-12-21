# rpool development roadmap

The working plan for rpool. Update it when scope changes. Release history is in
[CHANGELOG.md](CHANGELOG.md); the current state is in `.project/STATE.md`.

## Recommended delivery sequence

The goal is an encrypted, recoverable drive across accounts, clouds, NAS and disks, without a central server. An assistant can help operate it without owning credentials or replacing the user's authority. The desktop and CLI must remain independently usable. Preserve original data and format compatibility, and distinguish local acceptance, remote publication, peer receipt and a verified restore.

- **2.29.0 — shipped:** shared labels and external restic inspection.
- **2.30.0 — shipped:** structured assistant CLI with previews, operation status and scoped confirmation. The Windows fixed SFTP writer and explicit resume remain opt-in source features pending Windows and destination qualification.
- **2.31.0 — shipped:** macOS and Linux [scoped local jobs](docs/RESTIC_SCOPED.md), [recovery rehearsals](docs/RESTIC_ASSURANCE.md) and [retention previews](docs/RESTIC_RETENTION.md). Windows keeps local restic inspection. Large local moves use one final projection and bounded folder publication. Remote restic delivery, recovery and coordinated cross-PC moves are separate qualification tracks.
- **2.32.0 — integrated release:** [shared links with logical file identity](docs/FILE_LINKS.md), [organization review and selected undo](docs/ON_DEMAND_ORGANIZE.md), [signed per-device folder observations](docs/PEER_RECEIPTS.md), [reconnect and conflict review](docs/CONFLICT_REVIEW.md), single-pass small-file pack gathering, adaptive read-ahead, indexed cache eviction and [physical peak rebalance planning](docs/REBALANCE_SAFETY.md). Keep mixed-client compatibility and real-device qualification separate.
- **3.0.0 candidate:** integrate scoped assistant tools, natural-language management, health reporting and anomaly response into the personal data platform.

These are recommended milestones, not a calendar or automatic release commitment. Adjust version numbers for compatibility and demonstrated readiness. A safety fix need not wait for its feature milestone.

## Backup and recovery milestones

- **R1–R4:** external restic inspection; local save, verification and restore on macOS and Linux. Fixed-route encrypted repository delivery is development-only.
- **R5–R6:** local foreground scheduling, alerts and frozen copies. The authenticated remote recovery workflow still needs independent hardware and provider qualification.
- **R7–R9:** distinguish evidence from current availability, protect rehearsed points in retention previews and limit automatic local saves by target, time and size. No automatic remote upload, cleanup or unconfirmed retry.
- **Stabilization in development:** scoped status and interruption guidance, paired recovery inputs and one-request target review. Actual device authentication, approved route qualification and a mixed-version rollout for coordinated moves remain open. Do not enable the [receipt experiment](docs/MOVE_BUNDLE_LAB.md) in a production pool.

## Development principles

1. One feature owns one source file wherever practical.
2. Reusable logic lives in shared modules rather than being copied between CLI and GUI code.
3. Related features are grouped into domain folders.
4. Storage metadata remains recoverable and portable; caches must be rebuildable from manifests.
5. Backward compatibility is preferred for manifests and command behavior unless an incompatible change is explicitly documented.
6. Validate in-scope changes with Cargo checks/tests/builds; distinguish local results from unverified platforms and real-cloud operation.
7. Batch version changes according to [version policy](docs/VERSIONING.md).
8. Every CLI change ships with the matching GUI change.

## Done

- **v0.4 manageability:** named pools, manifest replica verify/replicate/recover,
  rebuildable inventory, task history, doctor.
- **v0.5 continuous integrity:** scrub and repair (data and parity), provider
  health, provider drain, verified resume journals, encrypted-only writes,
  per-remote default paths, GUI-default startup, GUI redesign (work areas,
  theme, dashboard, files, upload, jobs, storage, maintenance UI), crypt secret
  portability (`rpool export/import`).
- **v0.6:** provider connection and automatic crypt setup, encryption defaults,
  pool selection, copy-only reprocessing.
- **v0.8:** native crypt writes per pool; filesystem core with crash and trace
  tests; native Linux FUSE frontend (Docker-verified) and Windows WinFsp
  frontend (built); `--frontend auto` default.
- **Unreleased (see CHANGELOG):**
  - one drive mode (virtual drive with v6 pool sync); all other modes removed;
  - enforceable failure-domain policy (resilient placement) and
    capacity-first placement;
  - snapshots/versioning for the drive: trash, file versions, rollback;
  - incremental uploads (dedup of unchanged shards/groups of the parent
    revision);
  - pool change migration phases 1–4 (archives, server-side copies, drive with
    epoch adoption, cleanup with quarantine) — the rebalance/move path;
  - metadata checkpoints and compaction;
  - bandwidth/API-rate scheduling: per-account daily upload budgets,
    bandwidth timetable, tpslimit, keepalive and inactivity warnings;
  - network monitoring of mounted pools, storage speed test, diagnostics
    bundle, rclone version check.

## Development checkout: implemented, not a release declaration

- [Task-oriented console](docs/GUI_WORKFLOWS.md): per-workspace home and
  connection controls, [offline Explorer](docs/EXPLORER_OFFLINE_GUI.md),
  comparative disk-change wizard, protection center, account filters,
  phase histograms and separate CLI/daemon observations.

- Independent manual GUI mounts, per-run stop, transfer vs publication status,
  and [incoming list freshness and read diagnostics](docs/MOUNT.md#reading-the-status-before-unmounting).
- Same-path conflict resolution with preview and confirmation, and guarded
  drive-history payload cleanup with a preview. They are not automatic merges
  or a guarantee that all offline PCs released their references.
- [Opt-in cache rules](docs/CACHE_POLICY.md), [failure estimates](docs/FAILURE_SCENARIOS.md),
  [backup cycles](docs/BACKUP_CYCLE.md) and [verification](docs/BACKUP_AUDIT.md),
  [shared collections](docs/SHARED_COLLECTIONS.md) and [search](docs/LIBRARY_SEARCH.md).
- [Session-only GUI scheduling](docs/SESSION_MAINTENANCE.md), [verified restore drills](docs/RECOVERY_DRILL.md),
  [file-level exposure and 7/30-day forecasts](docs/PROTECTION.md). Writable mounts also have periodic metadata compaction.
- [Per-drive automatic read cooldown](docs/READ_COOLDOWN.md) and [bounded phase timings](docs/PHASE_TIMING.md).
- [Offline pins and read-only browser](docs/OFFLINE.md), foreground-first
  readahead, verified local duplicate restore and [parity scheduling](docs/PARITY_DOWNLOAD.md).
- [Disk-change wizard](docs/DISK_CHANGE.md) and [mandatory-first planning](docs/REBALANCE_SAFETY.md).
- [Native time evidence](docs/DRIVE_TIMESTAMPS.md), [protected price choices](docs/COST_PLACEMENT.md),
  [optional historical group reuse](docs/VERSION_REUSE.md) and [AWS crypt object reuse](docs/BUCKET_PUT.md).

## Personal data platform — next delivery gates

See the [prioritized platform plan](docs/PERSONAL_PLATFORM.md) for the user problems, current limits and acceptance criteria. The [local restic bridge](docs/RESTIC.md) starts with inspection and simulation only. Qualify an isolated two-generation restore before local capture. Do not enable unattended delivery before interruption-safe publication, receiver evidence and independent recovery are proven. This does not promote the strict SFTP candidate or change existing jobs.

## Open — ordered by evidence needed

### 1. Reliability and field qualification

- **Next GUI validation:** qualify narrow windows and both themes, native
  folder selection, stale-result handling, explicit local/network consent,
  cancellation and same-pool multi-session selection on both desktop OSes.
- **Architecture decision:** first compare resident non-recursive metadata
  listing with the existing files-only CLI, then qualify one read-only
  provider adapter if justified. No direct driver rollout or implicit backend
  switch; keep real drive semantics separate from sync-root alternatives.
- **Timing:** qualify client writeback, foreground seek latency, stutter and
  true peer visibility with two machines. Measure equivalent workloads both
  ways. A phase histogram is not an end-to-end trace or a throughput claim.

- **Windows runtime:** WinFsp frontend (listing, reads, stop, small writes,
  remount, recovery, 4 GiB 9+3 round trip), Windows seal/flush fix, Windows
  rclone daemon path.
- **macOS native frontend:** the macFUSE kernel backend has local-remote
  evidence; qualify FSKit and long-running real-provider behavior separately.
  Keep the WebDAV write-trace gates in
  [MOUNT_WRITE_ROADMAP.md](docs/MOUNT_WRITE_ROADMAP.md).
- **Real multi-PC validation** of drive migration adoption and long-running
  pool sync on real providers. Include reconnect, shared collections, conflicts
  and cleanup previews with an offline peer. Validate strict backup routes
  separately; synthetic SFTP success does not qualify real servers.

### 2. Data protection and everyday use

- **Offline readiness:** support parity reconstruction during pinning,
  encrypted local pins and a separately qualified read-only OS frontend.
  The existing browser is not a Finder/Explorer mount.
- **Recovery and capacity:** fresh-profile drills, authenticated local receipts,
  scheduling across app restarts and disk/network budgets. Never arm on update.
- **Backup and cache controls:** expose existing CLI or local policy functions
  in the GUI before adding new engines. Keep retention previews non-destructive.
- **Drive features:** exact cross-PC modification times need a compatible
  metadata design. For complex conflicts, offer side-by-side recovery copies
  before considering a merge. Keep shared classifications revision-bound.

### 3. Compatibility and efficiency

- **Bucket backends:** new object publication needs both atomic create-only
  support and coordination with concurrent immutable-namespace fences.
- **Efficiency:** qualify reuse under cleanup races, compare archive and drive
  moves in one budget, and consolidate checkpoint chunks only with verified rollback.

Metadata migrations must be added before format changes that require them.
Choose the next bounded task from user priorities; assign its version only
when a validated batch is ready.

## Long-term invariants

- A catalog/database may accelerate lookup but must be rebuildable from manifests.
- A single cloud/provider must never be treated as the only metadata authority.
- Corruption detection is checksum-based; missing/corrupt shards are erasures for recovery purposes.
- Repair and migration should preserve the configured failure-domain policy throughout the operation where possible.
- Destructive maintenance operations provide a dry-run or preview before deletion.
