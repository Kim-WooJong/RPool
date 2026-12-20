# Recovery status and rehearsal (R7)

**Available in the macOS and Linux downloads.** Source builds need `restic-assurance` for the local operator commands and the Protection center's manual status view. It includes `restic-scheduled`; it does not select a transport or start a job. `verify-remote` is development-only and requires `strict-sftp-candidate`; it is not in the downloads. None of these assurance commands are assistant verbs. No operation installs a service, sends a backup, removes a lock, deletes a snapshot or activates a restore.

## Before starting

- Use an idle, trusted local repository, the supported native restic 0.20.0 executable and its independently verified SHA-256. Follow [the local path and credential rules](RESTIC_OPERATIONS.md). Stop `watch` while idle first. A registered job must still match its owner, generation and healthy checkpoint. Do not bypass a hold. A separate verified copy is preferable for a drill.
- Select the exact pool name as the scope of the evidence, even for local observations. This label does not contact a pool, prove account ownership or configure a route.
- Prepare an existing, private, dedicated directory outside the protected data, repository, credentials, app state, sync roots and output locations. Select one consistent directory for this repository and pool. Keep a separate owner-only file containing a dedicated 32-byte random binary authentication key, never a password or the recovery-record key. Use physical absolute paths without links and protect the parent directories. Do not put secret bytes in command lines. Paths and IDs can appear in local process listings.
- The evidence is a private local history, not a global registry or a guarantee against removal, rollback, time changes or forgery by an operator who controls the key. Protect it independently. Do not combine histories or silently replace a missing directory. Lack of evidence means unknown. A record from a different pool, a missing referenced snapshot, an invalid clock or an untrusted input can make a report unavailable.
- Each evidence directory holds at most 4,096 authenticated receipts of up to 1,024 bytes. Their opaque names hide the IDs, but their bodies are authenticated, **not encrypted**, and contain IDs and times. Protect the directory itself. Do not place other files there. On macOS it must be on the staging volume. If it is full or damaged, keep it intact and investigate before another drill.

In the examples, replace the capitalized placeholders. `BASE` means this entire prefix; the flags belong **before** the subcommand:

```text
rpool protection assurance --executable BIN --sha256 HEX --repo REPO --password-file PASSWORD_FILE --pool POOL --evidence-dir HISTORY --evidence-key-file HISTORY_KEY --confirm-idle
```

## Three independent observations

```text
BASE status
```

`newest_local_snapshot_at` is the newest snapshot timestamp in the authenticated local inventory, **not** the scheduler's due time or a measured completion timestamp. `last_remote_verified_at` records a successful remote encrypted repository recovery through this workflow. `last_rehearsed_at` records a successful plaintext rehearsal through this workflow. Times are Unix seconds; missing observations are `null`. These events may refer to different snapshots. `remote_matches_newest` and `rehearsal_matches_newest` require an unambiguous matching snapshot, not just a later time. No timestamp establishes present remote availability, completeness of the source, or that an application will reopen the recovered data. Older transfers and ordinary R6 operations do not retroactively become evidence.

## Explicit plaintext rehearsal

```text
BASE rehearse --confirm-restore SNAPSHOT --to NEW_FILES
```

Use an independently selected full restic snapshot ID and an unused name in a private local parent. This performs the actual [verified restore](RESTIC_RECOVERY.md), not a simulation. The destination must not exist. The plaintext stays where the operator selected it; no application is launched. Check important application data and permissions independently. This command does not check a remote pool.

## Optional remote verification (developer builds only)

```text
BASE verify-remote --record RECORD --key-file RECOVERY_KEY --sftp-routes ROUTES --expect-snapshot SNAPSHOT --confirm-recover ARCHIVE --to NEW_REPO
```

`REPO` remains the reference repository. `NEW_REPO` is a separate unused destination. This is a full remote read and recovery of the **entire encrypted repository**, with possible network charges and local disk use. Supply the exact [R6 record and independently retained pins](RESTIC_RECOVERY.md). The fixed-route engine checks the ticket, archive, snapshot, repository and packs; the installed copy is also matched against the selected repository config and ticket inventory. A record seal alone is not evidence. No plaintext is restored by this operation. To rehearse from that copy, separately point `BASE` at it, use an appropriate evidence scope and explicitly approve a new plaintext destination.

## Failure and retention

When evidence or the final response cannot be confirmed, an output may already exist. Keep any staging and final paths. Inspect both the history and actual output; never start a second operation just because a reply is missing. Evidence is recorded only after the relevant verification; output installation and evidence persistence are separate commits. A later successful status read is not a new grant.

`BASE retention` uses the same trusted inventory and protected drill history for a [read-only retention and capacity preview](RESTIC_RETENTION.md). This is not maintenance, and the scheduler never runs it as a deletion policy. For restrictions on local automatic saves see [scoped scheduling](RESTIC_SCOPED.md).
