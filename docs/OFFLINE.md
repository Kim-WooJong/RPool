# Offline: pin a published drive revision

`rpool offline` makes a **separate, persistent, plaintext** snapshot on a supported local disk. It does not mount a drive, edit the workspace, change a cache policy, refresh a pool listing or synchronize edits. It is not a backup of pending work. A snapshot identifies the last confirmed view **in this workspace**, not necessarily the latest cloud state.

## Prepare before disconnecting

Use a trusted, synchronized v6 workspace. Unmount it cleanly first. Use an **absolute, unused directory name** under an existing protected local parent. After the first successful initialization, reuse that same store. Do not pre-create it or choose an existing empty folder. The examples use macOS paths; substitute your own absolute paths.

```text
rpool offline status --workspace /Users/me/DriveWork --store /Users/me/TripPins --path "Trip/maps"
```

`--path` is an exact, case-sensitive drive file or a recursive folder, not a local name or glob. Use `/` explicitly for the entire drive; otherwise omit leading and trailing slashes. A directory selection includes published explicit empty folders. Parent directories are also implied by file names. Review the JSON report and copy its **full 64-character `snapshot`**. Replace `ID` below with that value.

```text
rpool offline prepare --workspace /Users/me/DriveWork --store /Users/me/TripPins --path "Trip/maps" --snapshot ID --accept-plaintext
```

This form is **cache-only**. It refuses missing bytes without starting a network read or initializing the store. If fetching missing data is intended, additionally permit it for this invocation:

```text
rpool offline prepare --workspace /Users/me/DriveWork --store /Users/me/TripPins --path "Trip/maps" --snapshot ID --accept-plaintext --allow-network
```

Only this last form, and only when bytes are missing, consults live pool settings, takes the normal PC location-use lease, checks the configured pool roots against the workspace and uses the storage reader. Normal provider credentials, read accounting and transfer limits apply. No cloud write, cache population or cache eviction is requested. No parity reconstruction, automatic retry loop or background work is started by this command. A missing data shard can require ordinary online recovery first, even when the archive has parity.

### Read the report

- `ready` means that this particular receipt exists **and** its pinned bytes passed verification. A warm workspace cache alone is not a pin. `published` refers to a local snapshot receipt, not cloud freshness.
- Per file: `revision` is the workspace event ID; `stored_bytes` is reusable verified offline payload. `missing_bytes` is the remainder still needed in the store, split into `verified_cache_bytes` and `uncached_bytes`. A zero-byte file can require a receipt even if no bytes are missing.
- For the selection: `logical_bytes` counts full file sizes. `missing_unique_bytes` and `network_payload_bytes` deduplicate identical stored parts. Network payload is requested plaintext, not a provider traffic guarantee: encryption, range handling and protocol overhead may increase actual traffic.
- `additional_disk_budget` includes missing unique payload, receipt and conservative per-entry overhead. `shortfall_bytes` includes a 1 GiB free-space floor. Space must be measurable; it is checked before preparation and during writes. This is not a filesystem reservation. Other processes, quotas, allocation units or metadata costs can still cause failure. No old version is deleted to free space.

### Resume or change versions

Repeat the exact `prepare` command after interruption. Complete, rehashed data shards and complete pack members are reused, including across snapshots. An unfinished shard/member restarts; there is no partial-byte resume. For a packed file, only the selected member is stored, even if it spans shards. Empty files must have the correct BLAKE3 of empty content. Whole files are rehashed in order before a new receipt is published. A damaged existing object is never overwritten: preserve it for inspection and choose a fresh store. A missing object can be supplied again from an unchanged workspace.

If the selection, bound namespace, visible revisions or explicit folder heads change, the old ID is refused. Run `status` again and review the new ID. A successful new preparation **adds** a receipt; it never moves a `latest` pointer. Old IDs remain usable. Interruption can leave unreferenced parts or private temporary files, or a directory without a valid initialization marker. They are not treated as published snapshots. Use a fresh name for an incompletely initialized store. No automatic deletion, repair, pruning or retention policy is provided.

## Use while completely disconnected

These commands need **only the store**. They do not load a workspace, rclone config, pool catalog, account or cache and do not launch a viewer, provider, daemon or mount.

```text
rpool offline list --store /Users/me/TripPins
rpool offline list --store /Users/me/TripPins --snapshot ID
rpool offline verify --store /Users/me/TripPins --snapshot ID
rpool offline browse --store /Users/me/TripPins --snapshot ID --accept-plaintext
rpool offline open --store /Users/me/TripPins --snapshot ID --path "Trip/maps/route.pdf" | trusted-reader
```

`list` validates receipt identities and structure only (`payload_verified: false`); use `verify` to check all lengths, part hashes and whole-file hashes before departure. `open` checks every part **and the whole requested file before emitting a byte**, then reads from the same retained read-only file handles. Very fragmented files can exceed the open-handle limit and fail before output. The output is raw binary stdout, not JSON. A terminal is refused; `trusted-reader` denotes a local, binary-safe consumer chosen by you, not a bundled program. Use a pipeline that checks the producer exit code. The shell or destination program can overwrite files, save plaintext, use the network or leak contents independently of RPool; avoid redirecting into existing paths. There is no editable local pathname or OS mount in this command.

`browse` reconnects an exact pin in a standalone read-only RPool window. It
verifies the entire snapshot before showing it, and verifies the selected
file on opening a new range. It provides folder navigation and UTF-8/hex
preview, not a Finder/Explorer volume, media decoder or editable view. A new
4 MiB window can require another whole-file verification. No provider lookup,
external viewer or ordinary RPool GUI startup work is needed. Choose a language
at the top of the window; the choice is local to this process.

## Boundaries and limitations

- Pinning deliberately fails closed for the **whole workspace** on missing existing transition/virtual locks, active mounts, unsettled transitions or mount-process records, incomplete or stale journals, pending work, unpublished events (including unacknowledged peer events), unresolved conflict projections or folder ancestry, unverified spool/VFS data or a nonempty recovery area. Finish normal sync/recovery in the original workspace first. No fallback checkpoint or local write image is exported. Legacy layouts and nonstandard or out-of-pool shard keys can be refused.
- The store contains logical file/folder names, IDs, sizes, plaintext content, and hashes. It is not encrypted by RPool. Use a private encrypted local disk, **not** a shared, watched, cloud-synced, backup-synced or automounted folder. Names can also appear in command history and JSON output. Known sensitive/system paths, links, junctions, placeholder files and unsupported volumes are rejected; detection of all third-party sync software is not possible. OS path lookup itself may trigger automounters; choose ordinary local paths.
- Uses the existing protected local-export filesystem checks: supported local Linux filesystems, supported local macOS volumes, or fixed NTFS/ReFS on Windows. Linux overlay/FUSE/network volumes are refused. macOS and Windows installation uses protected same-volume user temporary staging. Use real paths, not symlink aliases (including macOS `/tmp`). New store ACLs/permissions are owner-only (plus SYSTEM on Windows); immutable files are marked read-only. Reopening checks protections. Only generated names are installed with no-replace semantics. Mounted or relocated storage, unsafe ancestors, hard links, changed permissions, reserved paths, deeply nested recovery trees and oversized receipts (64 MiB) can block use.
- Trust the local OS, the workspace, the current user and the configured remotes. Content hashes detect corruption, **not** a malicious same-user replacement of the entire store and the ID you selected. Keep the original ID separately. Read-only attributes and advisory locks do not prevent privileged or same-user tampering. This is not secure erasure or protection against a compromised account.
