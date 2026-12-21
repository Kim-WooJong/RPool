# Using the redesigned RPool console

The left rail groups workspaces, storage administration, and activity. On a narrow window it uses vector marks with hover labels. **Disk changes** opens the existing migration wizard without creating a plan. Opening a page does not approve a pin, migration, backup or full hash scan.

## Overview and Drive

Home shows one card per registered run, not one row per pool name. Counts come from a fresh matching live report; `—` means unavailable and `+ ?` means only a subset reported. Queue, metadata publication and the local incoming file list are three independent signals. None confirms that another computer received a specific version or that a file is safe to remove. A freshness warning can also be caused by a long scan. The queue and performance links focus the selected run. Provider capacities can include aliases, so their sum is not the pool's writable budget.

On **Drive**, select the intended connection first. Check its workspace, actual or expected frontend and mountpoint. Connection settings, login choices and maintenance tools are separate from live stop controls. Keep the workspace and client cache when an operation is unresolved. See [mount semantics](MOUNT.md).

## Performance and smart read

Choose a running drive in **Monitoring → Performance**. The existing status feed refreshes about once per second. Network rates (1 s and 10 s averages, with a 10-minute trend) include metadata and readback. Read IOPS and throughput count successful nonempty cloud-revision reads, including cache hits, not local writes or bytes on the wire. Latency p50 and p95 use up to 128 recent successes in 60 seconds. A new session starts fresh. Missing or old status is not a zero reading.

Cache hits count requested slices immediately available on verified disk. An in-flight download or a range read is not a disk hit. Prefetch use counts the first consumption of a prefetched whole shard (up to 256 pending markers). Storage numbers follow pool order, up to 128 locations. A choice is not a receipt. Whole-shard timings include verification and sink writes.

**Drive → Options → Smart read** (`--smart-read`) is off by default. It applies to the next mount and can be disabled the same way. Sequential access earns up to four following shards and two aligned range chunks, subject to cache and worker limits. Seeks and pauses reduce lookahead. This does not cancel work already shared by another reader.

Only manifest-bound data with the same size and BLAKE3, or parity from the same recovery group, can compete. A different data source is read into a new private file and verified in full. No background speed probes, data movement or changes to write placement are involved. Recent load and temporary unavailability take priority; a speed preference requires at least three same-size samples on both sides and a median advantage of at least 20% and 2 ms. A file with no alternative has no speed race.

Smart read can incur different provider fees and delay the start of playback or a seek. It cannot be combined with **Download only the needed parts** (`--seek-ranged-only`). Turn one off to enable the other. If an old profile requests both, the GUI keeps the range-only preference. The CLI rejects both flags together.

## Explorer and offline copies

Select a published file and choose **File links…** for [shared virtual folders](FILE_LINKS.md). New links follow a single verified file history by default. Choose a fixed revision if a later edit must not replace the target. The file ID is independent of the link's own identity. Multiple PCs may need to refresh their listings. Review any competing paths; never repeat an unconfirmed change automatically.

Choose **File Explorer → Open workspace…** to manage a pool without an OS
mount. Use the same persistent local workspace and cache limits as Drive.
Close the drive first; opening the workspace resumes sync. A successful
online refresh is required. Add, rename or move files, or select 2–64
published sibling files with search cleared to review one logical deletion.
Review the exact paths and versions before confirming; other PCs update
later. Close the workspace before changing drive history or mounting the pool.

Double-click a published document, review it, prepare a verified private copy,
then choose **Open with default app**. No automatic launch, program execution
or edit write-back. [Workspace details and limitations](MOUNT.md#in-app-workspace).

Select one file or folder, then **Keep offline…**. A trusted cloud listing must match the exact stopped workspace, generation and file/folder versions. A cached listing alone is not evidence. A folder includes hidden-by-filter descendants. Review the space requirement; persistent plaintext and a possible network download require separate choices. After verification, opening the separate read-only window also requires explicit consent. Changing the selection or leaving the page invalidates unconsumed permissions. An operation already submitted may still finish; do not start a second copy just because the panel changed. See [offline storage](OFFLINE.md).

## Disk changes and protection

For a new disk compare leaving old data in place with spreading it. Plans can be published to the journal; reviewing an alternative does not retire an original. The progress strip distinguishes work with journal evidence from external steps such as physically removing a disk. The latter is never certified by this screen. See [disk changes](DISK_CHANGE.md).

**Protection center** presents file protection gaps, physical quota trends, verification and restore-drill receipts, and [session schedules](SESSION_MAINTENANCE.md). Choose a pool and request each report. A full hash check can read all file data. Appending a quota observation explicitly changes the chosen local history file. If interrupted, check the history before retrying. Existing results may remain visible with a notice, not as proof for the new selection. Backups and actual restore drills have different receipts. [Evidence levels](PROTECTION.md) · [Recovery drill](RECOVERY_DRILL.md).

## Performance

Filter by connection, then by active or affected accounts. The phase view separates first observed cloud-revision reads (including cache hits), local acknowledgements, publication, packing and incoming metadata. p95 is an upper bucket bound; low sample counts and no samples must not be read as reliable speed estimates.

`status.phase_timing.routes` is optional in `rpool mount monitor --json`. It reports process-local counts, errors, fallback signals and duration buckets for CLI spawn, CLI files-only listing and the existing resident `stat`, `read`, recursive `list` and upload calls. The spawn timer covers only the operating system's `spawn` call in the supervised command runner. It excludes daemon management and work after process creation. Listing time includes provider latency and overlaps spawn time. Daemon timings cover high-level calls after selection; a fallback signal is not a confirmed replay. No path, provider name, argv or credentials are collected by these counters. They do not change routing, limits, or write decisions.
