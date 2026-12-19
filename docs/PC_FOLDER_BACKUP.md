# Incremental PC folder backups

Back up one local folder to an existing RPool pool that uses encrypted rclone
remotes. Choose a distinct backup name per PC folder within the pool (1–32
lowercase ASCII letters, digits or hyphens). Use the same name and folder for
subsequent runs. No drive mount is needed.

Release binaries support manual `create`, `list`, `restore` and [read-only
checks](BACKUP_AUDIT.md) through encrypted rclone remotes on Windows, macOS and
Linux. These writes are not resumable. `--sftp-routes`, `resume` and `run-due`
are unavailable in this release. Do not reuse a strict development job name
for manual backup; omitting the route file selects the normal writer.

```text
rpool backup --pool MyPool --name pc-documents create "C:\Users\me\Documents\Work"
rpool backup --pool MyPool --name pc-documents list
rpool backup --pool MyPool --name pc-documents restore SNAPSHOT_ID --to /path/to/new-folder
```

### Explicit SFTP support (developer builds only)

The `strict-sftp-candidate` build feature is off by default. The following
protocol notes are for isolated qualification, not released functionality.

The shared feature enables the candidate on macOS or Linux only. The [separate Windows manual candidate](WINDOWS_STRICT_BACKUP.md) additionally requires `windows-strict-backup`. The [assistant interface](ASSISTANT_CLI.md) provides structured results and preview in standard builds. Only the separately enabled fixed transport supports pinned resume.

The strict writer requires a pinned OpenSSH client, round-robin or free-ratio-unbounded placement, and a complete one-to-one mapping of the pool's
`alias:` crypt roots to protected, distinct SFTP destinations. It does not write
to mixed pools or silently omit any destination. The legacy rclone crypt
section must map directly to the same host, port, user and absolute backing
root so the archive remains readable. This candidate uses standard crypt name
and directory encryption. The protected local JSON file is owner-only (`0600` on Unix, restricted DACL on Windows);
its entries contain paths, not key material:

```json
{"version":1,"routes":{"archive":{"ssh_executable":"/usr/bin/ssh","host":"backup.example.invalid","port":22,"user":"backup","identity_file":"/home/me/.ssh/backup_key","known_hosts_file":"/home/me/.ssh/backup_hosts","sftp_root":"/srv/archive"}}}
```

Use a dedicated trusted publisher account. The provider must pre-provision each
protected canonical root and its owner-only `.rpool-stage` (`0700`), on the same
filesystem as the final archive paths. Untrusted accounts must not be able to
modify the roots, their ancestors, staging, or archive paths (including through
ACLs or alternate paths). SFTP v3 metadata checks cannot prove that contract.
Advertised `hardlink@openssh.com` and `fsync@openssh.com` are necessary, not
sufficient: qualify no-replace publication and exact read-back in an approved
disposable path on each provider/root before use. The candidate never deletes
remote entries; protected stage entries may remain after success or failure.
Stage retention/capacity and final directory-entry durability after a server
power loss must be handled separately. The resume guarantee is about client
interruption and uncertain link acknowledgments. Free-ratio-unbounded also
requires `statvfs@openssh.com` on each pinned root and uses the existing
capacity domains, per-account shard caps and free-space ratio algorithm. It
does not add an outage bound. An archive whose plan is already saved does not
query quota or change targets on resume; an archive not yet planned uses the
current verified quota under the original policy.

### Incremental snapshots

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

A snapshot's index is published last, after the referenced file uploads.
In **developer builds only**, if a run started with explicit `--sftp-routes` is interrupted, use `resume` on
the **same PC** with the same `--pool`, `--name`, `--sftp-routes`, source folder,
route/trust inputs, and encryption configuration.
Do not delete the protected `backup-runs-v1` folder from RPool's configuration
directory. Earlier versions' interrupted runs cannot be reconstructed.

RPool fixes the snapshot and object identities before sending data. It records
a possible dispatch immediately before attempting the final link. An interruption
during staging can resume without an existing dispatch marker; an interruption
after marker creation but before the link can leave an ambiguous run. On resume,
verified files are not uploaded again. A dispatched write whose response was
lost is checked under the same object identity. If it remains absent, damaged,
or unverifiable, RPool stops rather than sending the same write again. Restore
provider access and retry `resume`; if the outstanding write never becomes
verifiable, a different backup NAME can explicitly start a separate set without
changing the old run or removing any remote data. There is no automatic expiry
or cleanup. A partial set of matching index replicas can make the snapshot
visible in `list` before the command confirms all required replicas. Use the
same `resume` command to reconcile it; do not start a new run to recover that ID.

Keep the original source tree and pool binding unchanged while resuming. The
implementation scans file contents to validate the source and does not resume
across PCs or guarantee recovery of a partially written individual shard. Use
a protected local RPool configuration directory with enough temporary disk
space for the largest active file. A listing with an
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
