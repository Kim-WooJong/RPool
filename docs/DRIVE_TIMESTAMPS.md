# Drive file times

Native drive frontends (FUSE on Linux/macOS, WinFsp on Windows) used to report
the mount start time as every timestamp of every entry. They now report, per
file **version**, the best time RPool can prove from records it already stores,
and the mount start time only when no such record exists. Nothing in the pool
format changes: events, event ids, metadata publication, manifests, signatures,
conflict handling and older RPool versions are untouched.

Code: `src/mount/file_times.rs` (evidence, rules, in-memory `Book`),
`src/mount/fs_core/times.rs` (core API), `Generation::modified`
(`src/mount/fs_core/generation.rs`), frontends in `src/mount/frontend/`.

## Where a time comes from

| Version | Reported time | Survives a restart | Seen by other PCs |
|---|---|---|---|
| Unsealed write (open, being written) | Time of its last content change as the core saw it, or a time the user set | Yes, once sealed (stamped on the spool image) | No (not committed) |
| Sealed local write (spool image, not yet uploaded or kept until cleanup) | Same time; after a restart the spool image's modification time | Yes | No |
| Committed revision | `created_unix` of its content's archive manifest (see below) | Yes | Yes, the same value on every PC |
| Own write after its upload commits, this session | The local time it was served with before the commit | No: after a restart the archive time | No |
| Time set with `touch`/`utimensat`/`SetFileTime` on an already sealed version | The set time | No (session only) | No |
| Directories; committed revisions without a usable archive time | Mount start time (as before) | – | – |

All four timestamps (FUSE `atime/mtime/ctime/crtime`, WinFsp
creation/access/write/change) are this one version time. RPool stores no
separate access, change or creation times.

### Archive time (`created_unix`)

Every committed revision's content (`Content.manifest`) carries the
`created_unix` the uploading PC wrote when it built the archive. It is part of
the event's content-addressed id, so it cannot be changed without changing the
event. It means: *these exact bytes were archived in the pool at this time*.
It is **not** the editor's save time:

- Usually it is the upload time, seconds to days after the save (offline PCs
  upload late).
- A small-file pack gives all its members the pack's time.
- When a new write has the same bytes as content the drive already stores, the
  upload reuses that content (`same_content`), and the revision shows the
  **older** archive time. This includes reverting a file to an earlier content
  and copies of a file: like `cp -p`, not like `cp`.
- It uses the uploading PC's clock.

Rejected as evidence (mount start time instead): values before
2020-01-01T00:00:00Z (`0` and other placeholders, fixtures) and values more than
24 hours ahead of this PC's clock.

Moves and renames keep the content and so keep the time, as on a local disk.

### Local writes

The core stamps a time when a write or a size-changing truncate reaches the
unsealed generation (`Generation::modified`). An open for write that writes
nothing, or a truncate to the current size, does not change the time (the
spool image's own time then stands). At seal, before the
intent is published, the time is stamped on the spool image (best effort; a
failure never fails the seal), so the sealed version and a restarted mount
read back exactly the time the unsealed one was served with.

When this PC's own write commits, the core keeps serving the local time for
the resulting event (it checks `committed_intents` once, when a path that
served a local version starts serving a committed one). Without this, every
save would look modified again a few seconds later when its upload finished,
and editors that compare the on-disk time before saving (VS Code and others)
would report a conflict on the next save. After a restart the archive time is
shown instead.

## Setting times

- FUSE `setattr` with `mtime` (`touch`, `cp -p`, `rsync -t`): POSIX
  semantics, a later write replaces it. On a file with an unsealed generation
  the time is kept with the version (and survives a restart once sealed). On a
  sealed version it is kept in memory for this mount session only.
  `atime`, `crtime` and other times are ignored as before.
- WinFsp `SetBasicInfo` `LastWriteTime`: NTFS handle semantics. An explicit
  time survives later writes until the file is sealed (Explorer and
  `CopyFile` set the source time on the open destination before closing, so a
  copy keeps its source's time); `-1` freezes the current time, `-2` resumes
  updates, `0` changes nothing. Other times are ignored as before.
- Read-only mounts ignore time changes and succeed as before.
- Directories keep no time.

Times are never uploaded: a set time is not a content change, creates no
event or revision, and other PCs do not see it.

## WebDAV

The WebDAV frontend keeps its revision-derived pseudo time: a stable time
derived from the ETag (revision or intent id), not a real time. WebDAV and the
rclone VFS on top of it compare size and seconds-resolution modification times
to detect changes; two versions saved within one second with the same size (or
two revisions of one pack) would have equal real times and rclone would keep
serving stale cached bytes. Showing real times there needs a client that
validates by ETag.

## Caching

A cached WinFsp directory listing is tied to `ViewToken`, which now includes
the core's time epoch (`Book::epoch`), advanced by every write, truncate, time
change and commit carry-over. Name lookups (`same_names`) ignore it. FUSE uses
the existing 1 s attribute TTL.

## Limits

- No stored record says when a committed version was saved on its PC.
  Reported times of committed revisions are archive times, with the
  reuse/revert caveat above: a build tool on another PC (or after a restart)
  may see a reverted source file as older than outputs built from the version
  it replaced and skip a rebuild. Before, every file had the same mount start
  time, so such tools could not compare at all.
- The commit carry-over, and times set on sealed versions, are kept only for
  the mount session (bounded in memory; at 65,536 entries a map is cleared and
  the stored evidence applies again).
- A same-size overwrite inside an open file updates the time immediately for
  lookups; other PCs see only the archive time of the committed result.
- Real per-save times on every PC would need an optional time field in a
  future event version; that is a format change and out of scope here.

## Verification

- `file_times` unit tests: archive time bounds, FILETIME conversions and
  special values, spool image naming, commit carry-over and rejection,
  explicit times and the epoch.
- To add with the integration (core fixtures): a write then seal keeps the
  served time exactly (`lookup` before and after seal, after reopen); a
  same-size overwrite invalidates a cached listing; a commit keeps the local
  time this session; `set_modified_at` on unsealed, sealed and committed
  versions; a truncate to the same size keeps the time; listings and lookups
  agree (`view_cache_tests::agrees`).
- Manual: Finder/Explorer show per-file times; `touch -d`, `cp -p`,
  `rsync -t` and an Explorer copy keep the source time; a VS Code save
  followed by an upload and a second save shows no conflict dialog.
