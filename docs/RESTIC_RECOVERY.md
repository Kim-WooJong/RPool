# R6 — recover a selected restic snapshot on a clean PC

**Development only.** All four commands, including local inspection, require `restic-operations` and `strict-sftp-candidate` on macOS or Linux. Use disposable data for qualification. This is not a settings export, a password manager, a remote availability check or an unattended recovery job. See [R2/R4 operations and storage requirements](RESTIC_OPERATIONS.md).

## What to keep separately

- Keep the original trusted R4 pool name, exact transfer ticket, RPool archive ID and full restic snapshot ID. Check them against your independently retained transfer selection; never seal values supplied only by the storage provider. Prefer a completed, verified delivery. A plan can have a valid ticket without being published.
- Provision a **dedicated cryptographically random 32-byte binary key file** independently. Not a restic password, text passphrase, hex/base64 string, or file with an appended newline. RPool does not generate, derive, store or recover this key. Obvious text and repeated-byte placeholders are refused; software cannot certify entropy or independent custody. Anyone with the key can forge a record.
- Store the record outside the protected pool. Keep the key separately and independently protected from the record, provider and backup. Both files and their immediate directories must be owner-only (for example `0600` and `0700`, no extended ACL on macOS), physical, local and outside RPool configuration. Use absolute paths, single-link regular files, no symlinks or synced placeholders. Use a private directory on the system temporary volume when sealing on macOS. Copy the record byte-for-byte; re-establish private permissions on the new PC.
- Independently retain the restic repository password, trusted native restic **0.20.0** executable digest, and the means to provision the same logical pool, crypt access and independently authenticated strict SFTP routes. None is in the record. Use separate files for the key, record, password, routes and binary, outside the repository and destinations. CLI paths and ticket arguments can be visible locally in history/process listings.

## Desktop wizard

After an interruption, first follow the [read-only incident guide](RESTIC_READINESS.md#interrupted-backup-or-missing-original-pc) if available. A missing sender PC does not require recreating its schedule. On the receiver provision independent pool access, verify the recovery record against the intended selection, then recheck that selection in the wizard. Never infer the desired point from the newest entry or a lock file.

Enable the restic card in the Protection center. Choose the independent record and key, verify the selection, check that the exact configured pool matches, and supply the trusted local inputs and protected routes. Confirm recovery to a new encrypted repository. Only its matching verified receipt unlocks a separate confirmation for the new plaintext destination. Both operations reauthenticate the record and check credential separation before dispatch. Leaving disarms pending approvals. Context changes invalidate the receipt; inspect prior outcomes before starting over. An ambiguous dispatch is not automatically repeated. This is not a tool to provision a missing storage account or recover a lost password.

The development wizard asks you to check the receiving computer, destination
and server trust settings separately from approving the recovery. This is
an operator confirmation scoped to the displayed request, not a device
certificate or a stored trust list. Editing inputs or leaving disarms it.
The record and its key are opened as a distinct pinned pair and rechecked
after authentication. A change invalidates the check, not the original backup.
The CLI keeps its independent selection and confirmation requirements. The
remote feature remains outside public packages.

## Four explicit operations

The placeholders below represent operator-selected values, not literal defaults. No operation automatically advances to the next one.

**1. Original trusted PC — seal a new record.** `RECORD` must not exist. A valid seal confirms the selection's internal consistency, not the remote data or its availability.

```text
rpool protection recovery seal --record RECORD --key-file KEY --pool POOL --ticket TICKET --archive ARCHIVE --snapshot SNAPSHOT --confirm-seal
```

**2. Clean PC — authenticate locally.** No old profile, cache, publisher journal, restic executable, pool access or network is required for this step. Compare the returned pool, archive and snapshot to independent expectations. Do not blindly copy IDs into confirmations: an older authentic record can be replayed. Stop on mismatch, an unknown version, a changed record or a missing key.

```text
rpool protection recovery inspect --record RECORD --key-file KEY
```

**3. Recover the encrypted repository.** Independently configure the named pool and strict crypt-over-SFTP access on this PC; do not import arbitrary settings from the record. Use a trusted binary, its independently checked SHA-256 and a separate private, one-line restic password file. Confirm the full **RPool archive ID**. `NEW_REPO` must be an unused name under an existing protected local parent, not an existing empty directory. Allow space for the **whole** repository, including other snapshots. Suspend concurrent activity.

```text
rpool protection recovery recover-repository --record RECORD --key-file KEY --executable BIN --sha256 HEX --password-file PASSWORD_FILE --repo NEW_REPO --sftp-routes ROUTES --confirm-idle --confirm-recover ARCHIVE
```

The R4 engine checks the exact ticket/index and inventory, checks [destination and temporary space](RESTIC_OPERATIONS.md#local-space-checks), reconstructs into private staging, checks the required snapshot and reads all restic packs before non-replacing publication. `recovered` means an encrypted repository was verified, **not** that files were restored. The plaintext step checks its own destination independently. No automatic fallback to a different pool, revision or transport.

**4. Restore files separately.** Use the verified idle repository from step 3, or another trusted local repository containing this exact snapshot. Repeat the full **restic snapshot ID**, not the archive ID. `NEW_FILES` must not exist. R2 checks snapshot membership and the supported layout, uses `restore --verify` and compares the output tree before non-replacing publication. This local operation does not contact the pool or re-attest the entire R4 archive.

```text
rpool protection recovery restore-files --record RECORD --key-file KEY --executable BIN --sha256 HEX --password-file PASSWORD_FILE --repo NEW_REPO --to NEW_FILES --confirm-idle --confirm-restore SNAPSHOT
```

`restored` reports the exact ID, file count and bytes. Verify expected content and application consistency independently before use. No merge, automatic activation, permission-equivalence or source-completeness guarantee.

## Failures and format

- A rejected record authorizes neither recovery step. Do not edit the JSON, substitute a provider's ticket or create a replacement key to try to open it. Preserve trusted originals. A failure after record installation may mean the name exists; inspect it instead of overwriting it.
- On a repository or plaintext recovery failure, preserve any `rpool-incomplete-*` and final names. A late failure can leave an installed result. Inspect before doing anything else; do not merge, automatically retry or reuse partial output. A new attempt needs a fresh destination and confirmation.
- v1 is at most 2,048 bytes of canonical compact JSON, with `version`, `selection` (only `pool`, `snapshot`, `ticket`, `archive`) and `mac`. The full keyed BLAKE3 tag authenticates the domain, version and ordered selection. Authentication is **not encryption**: pool and IDs are visible. There is no freshness service or signature proving who sealed it. Unknown/duplicate fields, alternate encodings and mismatched ticket bindings are rejected. No original local paths, credentials, route configuration, saved approvals or executable instructions are accepted.
