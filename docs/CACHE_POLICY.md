# Workspace clean-cache policy (opt in)

These rules change how one [virtual drive](MOUNT.md) uses its existing
`clean-cache`. They do not select an SSD, relocate files, synchronize settings
to another PC, or make the drive available offline.

1. Initialize and sync the workspace normally. Stop the drive cleanly. **Do
   not pre-seed a new workspace**: initial creation still requires it empty.
2. In the existing **local workspace**, beside `virtual.json` (not in the
   mounted drive, `clean-cache`, or the pool), save a regular UTF-8 file named
   `cache-policy.json`. Example:

```json
{
  "version": 1,
  "rules": [
    {"path": "Projects", "mode": "working"},
    {"path": "Projects/Current", "mode": "keep"},
    {"path": "Projects/Current/render.mov", "mode": "online"},
    {"path": "Projects/Archive", "mode": "auto"}
  ]
}
```

3. Reopen the drive. To change or remove the policy, stop it, edit or remove
   **only this file**, then reopen. Removing protection can allow eviction on
   the very next open. Recovery-only openers with independent temporary caches
   do not use these rules.

Paths are exact, case-sensitive, portable **display paths** relative to the
drive root. Use `/` between components. No absolute paths, `.` or `..`, empty
components, trailing slash, backslash, wildcards or alternate root. A rule
matches the path and its descendants, not similarly named siblings. The
nearest matching ancestor or the file itself wins, regardless of rule order.
An explicit `auto` resets inherited preferences. An unmatched path, missing
file or empty `rules` list uses the normal policy. Unknown fields, versions or
modes, duplicate paths, invalid JSON, symlinks and files over 1 MiB are errors:
opening stops before cache trimming rather than silently losing protection.

## What each mode does

| Mode | Verified clean data on disk | Extra reads started by this cache |
| --- | --- | --- |
| `auto` | Ordinary LRU | Existing sequential shard and seek-chunk readahead |
| `online` | Ordinary LRU; **not** a disk-cache bypass | No following shards or extra ranged chunks |
| `working` | Evict eligible ordinary entries first, then working entries in LRU order | On sequential reads, at most one following shard per window, still within one quarter of the cache budget; no extra ranged chunks |
| `keep` | Exclude matching entries from startup trim, later cleanup, admission eviction and disk-pressure relief | No speculative downloads; **no initial fill** |

A demand read can still download whole intersecting shards in parallel, fetch
aligned 4 MiB chunks, join existing downloads or reconstruct a recovery group.
OS/application readahead is itself demand from the drive's point of view.
`online` does not clear prior cache contents or limit all network traffic.
Temporary read pins and the existing recent-access guard for background
eviction remain in force.

**Sharing:** retention is per physical data shard (BLAKE3 and size). A pack
member protects only shards intersecting its byte interval, but each such
shard is indivisible. `keep` beats `working`, which beats ordinary eviction,
even across identical data in different files. Readahead uses the archive
stream identity (archive ID and content root); the most restrictive window
wins for the entire shared stream. Thus one `online` member can disable
speculation for its neighbors without cancelling their retention. Separate
archives may still independently fetch identical bytes.

## Revision and capacity limits

Rules bind **once per open**, before startup trim, to the locally known visible
cloud revisions, using projected conflict names and excluding paths overlaid by
pending local writes or deletions. They also cover those shards when acquired
later in the session. No live reload or remote lookup occurs. A subsequent
sync, rename, upload, conflict resolution or deletion does **not** rebind the
plan. Old shard protection can persist until close; new content may have
ordinary behavior until the updated namespace has been saved and reopened.
On reopen, historical revisions are not protected just because an older
revision once matched. Paths absent at open have no effect that session.

`keep` does not reserve future capacity. Already acquired entries can exceed
a lowered limit (even zero). A new reservation that cannot fit alongside them
fails without waiting for them to expire. Temporary pins and flights retain
the normal bounded wait (up to 120 seconds per demand reservation); speculation
does not wait. When the plan includes keep shards, new clean-cache reservations
also require measurable free space above the 1 GiB disk floor after relief,
allowing conservatively for concurrent reservations. This check applies to
**all** new cache reservations in that workspace, not just `keep` reads. It is
not a filesystem quota: external writers, local saves, and OS allocation can
change actual free space. Leave room for the spool and recovery working sets.
If necessary, free disk space, increase the cache budget or relax the rules
and reopen. Do not delete workspace state or pending writes.

Only fully published entries are retained; existing validation still applies
on use, and missing or corrupt entries may require a download. A successful
partial read can come from memory or a still-unverified download prefix and
does not prove any complete shard was acquired. Mounting, metadata sync and
cache misses can still need connectivity. **This is not an offline copy or a
backup.** No manifest, cloud object, namespace schema or dirty-spool policy is
changed.
