# Check a backup without overwriting anything

Use a dedicated backup name for each source. See [verification schedules](SESSION_MAINTENANCE.md). The separate [write cycle](BACKUP_CYCLE.md) is for developer builds only. A successful backup is not an integrity check.

```text
rpool backup --pool POOL --name NAME list
rpool backup --pool POOL --name NAME verify latest
rpool backup --pool POOL --name NAME verify SNAPSHOT_ID
rpool backup --pool POOL --name NAME retention-preview --keep-last 3 --max-age-days 90 --max-logical-bytes 10737418240
```

`verify` requires a successful catalog scan. It validates the selected index and uses the restore reader, including relocated copies, to reconstruct one private temporary file per unique blob in turn, comparing its full length and BLAKE3. It can consume significant network and temporary disk space. This does **not** install files in a destination, repair missing shards, certify all parity or all index replicas, or prove an old source can be reconstructed if its credentials are lost. `latest` means the newest discoverable index ID, not necessarily the last completed scheduled job. Compare the expected ID with the output. A missing directory listing can block `verify` even if an exact-ID restore still works. An incomplete backup may already have a visible index.

`retention-preview` validates the discoverable indexes (not the payloads). It sums complete logical snapshots, not unique physical storage, and always protects at least the newest `--keep-last`. Older indexes beyond the age or cumulative logical budget are flagged for review. The age is calculated from the snapshot ID allocation time, not upload completion. A protected set can exceed the budget. No deletion, garbage collection or change to retention settings takes place. Never infer reclaimable space from these logical numbers. Do not remove blobs: snapshots may share them.

## Fresh-PC drill

1. Keep the [portable configuration and encrypted vault](CRYPT_SECRET_PORTABILITY.md) apart from the original PC. Protect the age identity separately. Keep provider access, host-key pins and account recovery material outside that package.
2. On a fresh PC, prepare the same named backing and crypt remotes with matching non-secret structure and authorized credentials. Verify the correct pool and paths. Validate `rpool import PACKAGE --age-identity IDENTITY --dry-run` before any approved import. Never give a scheduler the recovery identity simply to run backups.
3. Check the expected snapshot ID and run `verify`. Restore it with `rpool backup --pool POOL --name NAME restore SNAPSHOT_ID --to NEW_LOCAL_PATH` into a **new** protected folder. On macOS the parent must be on the private system temporary volume, not the temporary directory itself. Compare the file inventory and digests against an independent receipt. Verify before considering retirement of any storage.

`run-due` does not install a scheduler. The read-only checks can also be invoked periodically by an external scheduler. Do not schedule remote writes or retention changes merely because a preview succeeded.
