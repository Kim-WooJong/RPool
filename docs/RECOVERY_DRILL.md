# Recovery drill and periodic read-only verification

Release builds use the commands below **without** `--sftp-routes`. The optional
route argument and `run-due` references apply only to strict development builds.

Two one-shot commands for an external scheduler or the GUI. They never write to
the pool, delete, prune, scrub, repair, fall back to an older snapshot, or store
a secret. They are separate from `rpool scrub`, which works on archive manifests
and can repair; nothing here calls it.

```text
rpool backup --pool POOL --name NAME [--sftp-routes ROUTES] verify (latest|SNAPSHOT) [--expect-snapshot SNAPSHOT]
rpool backup --pool POOL --name NAME [--sftp-routes ROUTES] verify-due --since-unix SECONDS [--snapshot (latest|SNAPSHOT)] [--expect-snapshot SNAPSHOT]
rpool backup --pool POOL --name NAME [--sftp-routes ROUTES] restore-drill SNAPSHOT --to NEW_LOCAL_PATH [--expect-snapshot SNAPSHOT] [--expect-inventory-digest HEX64]
rpool backup --pool POOL --name NAME receipts [--limit N] [--last-attempt]
```

Use the same `--sftp-routes` as the backups when the set is strict, so reads are
pinned and have no rclone fallback. `receipts` reads local files only.

## Exact or expected snapshot

`--expect-snapshot ID` fails unless the selected snapshot is exactly `ID`. With
`latest` this guards against checking a different (for example half-published)
index; it never tries an older one. For a scheduled cycle pass the ID that
`run-due` printed (`snapshot=ID`) as `--snapshot ID`.

## `verify-due`

Same payload check as `verify` (every unique payload is read through the restore
reader, length and BLAKE3 compared) but at most once per period:

- `--since-unix` is the inclusive period start (positive, not in the future), the
  same value for every poll of the period, as for `run-due`.
- A success receipt for exactly the selected snapshot finished at or after it
  satisfies the period: output `verify_due=already_verified payloads_read=false`
  and exit 0. With an exact `--snapshot ID` no remote access is needed for that
  decision; with `latest` the catalog is listed first to learn the ID.
- Otherwise it verifies and records a receipt: `verify_due=verified …
  inventory_digest=… verified_unix=… receipt=…`.
- Only a `verify` receipt satisfies `verify-due`; a restore drill does not.

## `restore-drill`

Takes an exact snapshot ID only. It restores into a **new** folder (a
non-existing leaf under an existing, protected local parent — the same rules as
`restore`; nothing existing is replaced, and on macOS the parent must be on the
private temporary volume). It then walks the restored tree and compares every
entry with the index: same entry set, same types, and for each file the length
and full BLAKE3 read back from disk. Output:
`restore_drill=ok … inventory_digest=… target_id=… verified_unix=… receipt=…`.

`--expect-inventory-digest` fails before restoring anything if the index tree
differs from a digest you recorded earlier (digest of paths, kinds, lengths and
BLAKE3, not archive IDs). It proves the snapshot index equals what you recorded,
not that the original source still matches.

A failed drill leaves its target in place for inspection; it is not deleted and
must not be reused (choose a new path next time). Plan free space for the whole
snapshot on the target volume plus one blob of scratch.

## Receipts

Kept under `<config>/backup-checks-v1/pool-<hash>/job-NAME/`:

- `receipts/r-<time>-<random>.json`: one immutable file per **success**, written
  no-clobber. They accumulate; RPool never removes them.
- `last-attempt.json`: the single latest attempt, success or failure, replaced
  atomically. A failure only names a coarse stage (`catalog`, `payloads`,
  `index`, `target`, `restore`, `compare`), never an error message.
- `check.lock`: held while a check runs.

A receipt has: `version, kind (verify|restore_drill), outcome, job, requested,
snapshot, started_unix, finished_unix, stage, integrity (payloads_readable |
restored_tree_matches_index | not_established), files, directories,
logical_bytes, unique_blobs, inventory_digest, target_id`. `target_id` is a hash
label of the restore path, not the path. No paths, file names, provider names,
keys or messages. `receipts` prints these as JSON lines, newest first
(`--last-attempt` prints the one attempt record).

Receipts are local bookkeeping, not signed: they do not prove remote durability
to a third party, and deleting or editing them only causes a check to be
repeated or reported missing.

## Concurrency and failure

- Checks of one pool/NAME take a non-blocking lock. A second concurrent check
  fails immediately ("a backup check is already running") without changing
  anything; retry later with the same `--since-unix`.
- The lock is independent of `run-due`/`create` (`backup-runs-v1`): a check may
  overlap a backup. Snapshots are immutable, so it still reads a consistent one.
- Any failure exits non-zero and records no success receipt. If a check passes
  but its receipt cannot be written, it exits non-zero and says so.
- A clock set in the future makes receipts untrusted and `--since-unix` invalid.
- `verify` and `verify-due` do not certify parity shards or all index replicas
  (`parity_health=not_assessed`). Use the separate scrub for that.
