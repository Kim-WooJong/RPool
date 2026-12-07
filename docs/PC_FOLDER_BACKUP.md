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
instead of uploading that file again (even after a rename). RPool can read back
existing shards to verify their integrity before reusing them. Changed files are
uploaded in full; this is **file-level** incrementality. An empty file does not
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
Use ordinary pool migration for backup archives, not `--minimal-transfer`.
Keep original archives until you have verified a restore after moving them.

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
