# Inspect a local restic repository

For local operator workflows, see [recovery evidence and rehearsal](RESTIC_ASSURANCE.md), [retention preview](RESTIC_RETENTION.md) and [scoped local scheduling](RESTIC_SCOPED.md). The macOS and Linux downloads include them; they require an explicit action. Windows and plain Cargo builds remain inspection-only.

**Restic is installed separately.** This is a bridge to a separately installed, trusted **restic 0.20.0** executable. It is not the [RPool folder backup format](PC_FOLDER_BACKUP.md). Inspection neither installs restic nor requires a pool, a mount or rclone. It does not contribute to native backup receipts or the protection score.

The macOS and Linux downloads cover [manual operations](RESTIC_OPERATIONS.md), [dedicated local schedules](RESTIC_SCHEDULE.md), [read-only status](RESTIC_READINESS.md) and local recovery. [Remote recovery on a clean profile](RESTIC_RECOVERY.md) requires a separate development build. The assistant's restic interface remains inspection-only even in those builds; it cannot authorize a save, enroll a job or access a recovery key.

On Windows, listing and checks are available, but preview is not. [restic 0.20.0 rejects device filtering on Windows](https://github.com/restic/restic/blob/v0.20.0/internal/archiver/exclude.go). RPool does not silently omit `--one-file-system`.

## Before you start

Use an existing, quiescent repository on a supported physical disk that you control. Stop every writer, including backup, copy, unlock, repair and prune. Do not point the tool at a live application database, a remote URI, a network drive, a synchronized placeholder, a mounted RPool volume or an adversarial tree. Inspect a protected local copy instead. An idleness confirmation is required for **every** run.

- Verify the [upstream distribution](https://restic.readthedocs.io/en/v0.20.0/020_installation.html) independently. When using a compressed release, verify the signed distribution checksum, extract the binary in a trusted location and establish the SHA-256 of the **unpacked executable** there. The hash of the downloaded archive is not the executable hash. Never approve an arbitrary binary by just copying its current digest.
- Choose the actual executable, not a symlink, shell script or wrapper. Provide absolute paths in protected local directories. The repository and source cannot overlap, and both must exclude the executable and password file. The preview scans one local folder on one filesystem. Stage a consistent copy outside protected application/configuration trees; this is not a hot database snapshot.
- The password file must be an existing private, single-link regular file, 1–4096 bytes. Use one password line without a BOM. On Unix use owner-only permissions and no extra ACL grants; Windows requires a private ACL. RPool passes an opened file as non-terminal stdin to restic. It does not supply a password string, store a password, invoke a password command or pass the password file name to restic. CLI path arguments may be visible to the OS; prefer the GUI for sensitive path names.
- Use a standard restic local layout (`config`, `keys`, `index`, `data/xx/`, `snapshots`). Missing `locks` is allowed for idle copies; any lock entry blocks inspection. No unlock or automatic recovery is attempted. The integration checks file identities, permissions, supported volumes, and the repository inventory. It deliberately rejects ambiguous layouts, extra entries in object directories other than ordinary `.DS_Store` files, links, and unsupported storage. Some system, cloud, key and application paths are refused by the shared physical-path policy. Do not weaken permissions to make a path pass.

## Desktop

Go to **Health → Protection center → Local restic repository**. Enable the session-only card, pick an operation and the files/folders, enter the independently trusted executable digest, and confirm idle access. Press **Run**. Changing an input clears the prior result and consent. Leaving the screen disarms an unused confirmation. A running inspection can be cancelled; no other process is stopped. No operation is scheduled or performed merely by opening the page.

## CLI

Example for a trusted idle local copy (replace each path and the hash). The four alternatives below are independent; choose only the required operation. Flags for the restic integration precede the action. Success returns one `rpool.restic.local-inspection.v1` JSON object on stdout. Failure is nonzero and production error text is reduced to a reason category.

```sh
rpool protection restic --executable /safe/bin/restic --sha256 "$TRUSTED_EXE_SHA256" \
  --repo /safe/repository --password-file /safe/credentials/repo.pass --confirm-idle snapshots
```

Replace the final `snapshots` with one of these actions:

- `snapshots` — full snapshot IDs and RFC3339 timestamps in descending time order. No host names, tags, usernames or source paths. A valid empty list is distinct from an interrupted listing. The ID set must also match the snapshot objects observed on disk.
- `check` — restic structural and consistency check. Does **not** read and verify every data pack.
- `check --read-data` — explicitly request a full pack read in addition to the structural check. May take a long time. A maintenance suggestion is informational only. Even success cannot establish that the original source was complete or the data can be restored on another PC.
- `preview --source /safe/documents` — restic `backup --dry-run --one-file-system -- <absolute folder>`. Shows file counts, logical bytes and estimated additional data/packed bytes. Restic chooses the comparison parent using its default host/path rules. If no matching parent exists this can resemble an initial backup. The estimate is not actual network traffic. A simulated ID is never returned as a new snapshot. This does not estimate replication of an already-packed repository to a pool.

## Boundaries and next gate

The bridge first invokes `--json version` with null stdin. Only after the executable and version checks pass does it connect credential stdin. It uses a cleared environment, fixed arguments, an explicit `local:` repository, private temporary working directory and `--no-cache`. Snapshots and check run with `--no-lock`; preview uses the 0.20.0 dry-run backend. This is **not** a storage-wide lock. RPool observes lock files and before/after metadata; it cannot prevent another principal from changing a path between checks. The trusted local tool reopens names, and the source tree itself is not frozen. OS access times and temporary working files are possible. No repository writes are requested.

The inventory limit is 250,000 entries under object directories. Snapshot output is limited to 4,096 entries. Other limits: 16 KiB for version output, 16 MiB for operation stdout, 64 KiB for stderr; subprocess deadlines 15 seconds (version), 3 minutes (snapshots), 15 minutes (structural check), 2 hours (full check or preview). No raw child output is displayed. An interrupted child, nonzero status (including partial exit 3), diagnostic stderr, invalid summary, exceeded bound or observed repository change cannot become success. No automatic retry. A hard application crash or a stalled filesystem is outside normal cancellation guarantees.

No `init`, real `backup`, `restore`, `copy`, `repair`, `unlock`, `forget`, `prune`, remote repository, mounted delivery, password vault, or unattended writer in this stage. Before adding writes, qualify a disposable two-generation repository, exact-ID restore and negative cases (changed binary, changed inputs, missing IDs, locks, failures, cancellation and output bounds). Then build local capture with explicit confirmation and exact-ID reconciliation. Remote delivery separately requires the [safe publication and recovery gates](PERSONAL_PLATFORM.md).

Contract references: [restic JSON and exit codes](https://restic.readthedocs.io/en/v0.20.0/075_scripting.html), [locking and dry-run backend](https://github.com/restic/restic/blob/v0.20.0/cmd/restic/lock.go), [backup JSON](https://github.com/restic/restic/blob/v0.20.0/internal/ui/backup/json.go), [check](https://github.com/restic/restic/blob/v0.20.0/cmd/restic/cmd_check.go).
