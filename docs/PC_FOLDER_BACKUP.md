# Incremental PC folder backups

Back up one local folder to an existing RPool pool that uses encrypted rclone
remotes. Choose a distinct backup name per PC folder within the pool (1–32
lowercase ASCII letters, digits or hyphens). Use the same name and folder for
subsequent runs. No drive mount is needed.

```text
rpool backup --pool MyPool --name pc-documents create "C:\Users\me\Documents\Work"
rpool backup --pool MyPool --name pc-documents list
rpool backup --pool MyPool --name pc-documents restore SNAPSHOT_ID --to "C:\RecoveredWork"
```

The first run stores the regular files and folder tree. Later runs read and
hash the source files, but reuse identical content from the preceding snapshot
instead of uploading that file again (even after a rename). Before reusing
contents, RPool reads their stored shards and rechecks the full file hash.
Incremental runs save uploads, not necessarily network traffic or time; they
still read local files and can download as much as the retained data. Changed
files are uploaded in full; this is **file-level** incrementality. An empty file does not
require a separate data archive. Each snapshot is its own complete index;
deleting a file from the PC removes it only from future snapshots. Drive trash,
drive version retention, and drive cleanup do not control these archives.

A snapshot's index is published last, after the referenced file uploads. If the
command reports an unconfirmed publication, use `backup list` and the reported ID
before retrying. An interruption can leave encrypted archives without a snapshot;
there is no automatic expiry or cleanup in this version. A listing with an
offline provider can be incomplete, and a listed snapshot is not a full data
integrity test. Backups are not protection from losing the destination pool or
its encryption keys. Keep a recovery copy of the pool settings and crypt secrets
separately. On another PC, configure the same pool and crypt bindings, then list
and restore; the original source and local RPool history are not required.
Upgrade every PC that can migrate the pool before creating its first backup.
For backup archives use ordinary migration, never `--minimal-transfer` from any
version. Older RPool versions lack the guard. Keep originals during any
migration: verify the required snapshots by restoring from replacement archives
before any retirement. Local fixture coverage validates replacement-only
discovery and recovery, not a live provider's migration or retirement.

Creation requires the configured providers' catalog to be readable and the
latest index to validate. Fix an unavailable provider or damaged index first.
If a backup set remains unreadable, a **new NAME** can start a new full backup
without changing old snapshots (once the pool itself is reachable). Index
size is bounded (16 MiB), so split very large trees across backup sets.
Use a physical local folder, not cloud placeholders or a synced junction.

Restoration verifies file bytes and always creates a **new** folder under an
existing local directory. It never merges or overwrites. A failed restore can
leave the new folder with earlier, already verified files; use a new destination
for any retry. This version restores file data, names and empty folders, not
ACLs, timestamps, alternate streams or platform-specific file metadata. It
rejects links, junctions, unsupported file types and nonportable names rather
than silently following or skipping them. Use a supported fixed local file
system, with macOS and Windows restore output on the private temporary volume.
This is a manual CLI operation, not an OS-consistent snapshot: pause writers
when a whole folder must represent one application-consistent point in time.
