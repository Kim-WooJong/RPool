# Assistant CLI

`rpool assistant` is a one-process interface available in standard builds. It does not install an agent, grant access to a pool, start a watcher or require a central service. Continue using the existing CLI or desktop directly if you prefer. There is no general command executor, unattended backup, delete, repair, arbitrary file move or body classification on this interface. The fixed SFTP and resume examples below require a separate developer build.

## Discover support

```text
rpool assistant capabilities
rpool assistant doctor
rpool assistant backup --help
rpool assistant new-id
rpool assistant status JOB_ID
```

Use the actual binary's capabilities, not a version guess. `doctor` detects a native driver, not permission to mount or successful I/O. `new-id` returns a random local correlation value; it does not reserve anything. For every changing call retain a fresh 32-character lowercase hexadecimal `--job-id` **before** launch. Do not put a filename, secret, human identifier or existing snapshot ID there. Read operations do not take this flag. `--rclone` can be supplied immediately before `assistant` or within the assistant command. Use a separately trusted executable; paths passed in command arguments can be visible to other local processes.

## One response

Expect exactly one UTF-8 JSON object followed by a newline, even for usage errors, and no human progress stream. Reject unsupported schemas, conflicting exit codes, wrong operations or unexpected job IDs. Keep ordinary output and machine output separate. Example shape (not a receipt):

```json
{"schema":"rpool.assistant.v1","operation":"backup.status","job_id":null,"outcome":"ok","code":"ok","retry":"none","exit_code":0,"data":{"scope":"local_journal","state":"no_evidence","snapshot":null,"journal_version":null,"remote_verified":false}}
```

- `0 ok` confirms only the requested observation or action. Inspect `data`: `status` can succeed in reporting a failed or unknown job. `2 usage` means invalid syntax. `10 error` means no success can be claimed.
- `11 partial` means a subset finished. `12 unknown` means reconcile first. `13 approval_required` requires attention, not automatic confirmation. `70` can indicate a delivery failure; **missing or malformed output on a changing call is unknown**, even if a process exited. Do not turn errors into empty listings.
- `retry` is guidance, never permission. Inspect a failed request, correct its inputs, obtain a new review when required, or verify actual state first. Do not blindly repeat a write under the same or a new ID. No raw exception, provider diagnostic, source path, filenames or argv are returned by the machine interface. Snapshot IDs include the backup set name. Keep IDs and preview material private. The caller, its command history and its logging policy remain part of the trust boundary.

### Local vs remote evidence

`assistant status JOB_ID` checks only the selected profile's `assistant-attempts-v1` record. The exclusive claim is made before changing work. Terminal records contain protocol labels, not names, paths, approval values or full payloads. `in_progress` is bounded evidence of a held local lock. `finished` includes the operation's separate `outcome`. `unknown` and `not_found` are **not** proof of remote absence. A crash can leave a consumed ID. Never remove claims to retry. Read the current journal and the remote catalog before deciding what remains to be done. There is no cross-profile lease, backup of the receipt store, protection against same-account tampering, rollback detection or guarantee of power-loss durability.

`assistant backup --pool POOL --name JOB status` reads the separate local resumable-backup journal only (`no_evidence`, `unfinished`, `completed`). A locked or damaged journal is not success. An ordinary non-resumable backup need not have this evidence. `list` queries the online catalog. `verify SNAPSHOT` reads the required payloads, not every redundant copy; parity health is not established. Restoring on a separate machine and checking application data is stronger evidence. Nothing here is acknowledgement from another PC.

## Backup workflow

```text
rpool assistant backup --pool POOL --name JOB list
rpool assistant backup --pool POOL --name JOB preview SOURCE
rpool assistant --job-id NEW_ID backup --pool POOL --name JOB create SOURCE --confirm REVIEW
rpool assistant backup --pool POOL --name JOB verify SNAPSHOT --expect-snapshot SNAPSHOT
rpool assistant backup --pool POOL --name JOB retention-preview --keep-last 3
rpool assistant --job-id ANOTHER_ID backup --pool POOL --name JOB restore SNAPSHOT --to NEW_FOLDER --confirm SNAPSHOT
```

Use a dedicated, stable local source. `preview` reads the source and may read the remote catalog and retained data. It estimates logical and distinct new file bytes, not wire traffic, parity or metadata. A reused count can include identical files in this generation. The 15-minute confirmation binds the source identity and contents, set, pool, effective route/policy, prior snapshot and per-file reuse choices. Review the proposed counts before explicitly authorizing creation. The digest detects changes, not the identity of a person. File changes or a new previous index require a fresh plan; this is not a point-in-time filesystem snapshot. `restore` requires an exact ID repeated for confirmation and a new local destination. Preserve partial outputs. Retention preview only reports candidates and deletes nothing.

The approved backup review is also bound to the local profile and reserved once under `assistant-previews-v1` before dispatch. A fresh job ID cannot redeem the same review again. If the reservation is ambiguous, inspect the original catalog and journal; do not issue another write automatically.

Standard `create` is not resumable. For the separately gated [fixed SFTP candidate](WINDOWS_STRICT_BACKUP.md), repeat the same explicit `--sftp-routes ROUTES` before the operation for **every online command**, including preview/create/verify/restore. A lost connection is not a reason to omit the flag. After inspecting the original local journal, reconcile the original strict snapshot only:

```text
rpool assistant backup --pool POOL --name JOB status
rpool assistant --job-id FRESH_ID backup --pool POOL --name JOB --sftp-routes ROUTES resume SOURCE --expect-snapshot EXACT_ID
```

The original source and profile, transfer ID and pinned policy must remain available. Resume reads and verifies existing evidence. It is not a new backup. An already-completed local run is not a new remote verification; follow it with `verify`. Protection center → Manual backup assistant provides explicit read-only preview and local journal/receipt queries. CLI changes require a separate review and job ID. No GUI write worker is started by this card.

## Shared folder labels

`rpool assistant organize plan --pool POOL --folder Inbox --by year` returns counts only. Project, type and filtered custom labels follow [the same scope rules](ON_DEMAND_ORGANIZE.md). The assistant cannot retrieve detailed filenames or choose another subset at redemption.

1. The operator privately runs `rpool organize plan --pool POOL --folder Inbox --by year --details` and checks the exact rows. Do not send that output to a general chat or log.
2. Repeat the exact rule and authorize explicit numbers on the same trusted machine/profile. For example, after review of rows 1 and 3 only, use a **private local pipe**:

```sh
rpool organize approve --pool POOL --folder Inbox --by year --confirm PLAN_ID --select 1,3 --confirm-share | rpool assistant --job-id NEW_ID organize apply --approval-stdin
```

The left side reserves the plan instead of writing labels. The right side takes only a bounded approval object from non-interactive stdin. Its reference is a **private bearer**: never type it into argv, paste it into a chat, log or save the pipe, or use a terminal or recorder for that stream. The original ten-minute review lifetime, rclone selection, profile binding, complete revalidation and one-use claims still apply. A disconnected handoff can consume the review without a result. Inspect actual membership first. The interface is not a security boundary against an agent already able to run arbitrary commands as the owner. The profile retains protected ciphertext and replay markers. Confirmed registrations are shared labels, not moves, backups or proof of peer receipt.

## Other observations

If `capabilities` reports `restic.schedule_status: true`, `rpool assistant protection schedule --repo REPO` can [inspect a private local checkpoint](RESTIC_READINESS.md). A successful query is not evidence of a successful backup. The assistant cannot enroll, renew, run, retire or activate a schedule. Its restic preview never supplies a write approval, even when manual operations are compiled in. Repository delivery, key-file selection and recovery remain separate operator actions.

```text
rpool assistant protection files POOL --check metadata
rpool assistant protection trend POOL --history PRIVATE_HISTORY
rpool assistant protection restic --executable BIN --sha256 HASH --repo REPO --password-file FILE --confirm-idle snapshots
```

Protection files returns counts only, not the affected paths. `size` and `full` can contact storage and download data. Trend reads an existing history; it cannot append an observation. [Restic](RESTIC.md) uses a separate trusted 0.20.0 executable and idle local repository. Its `check --read-data` and `snapshots` are read-only. Preview is disabled on Windows. There is no restic backup creation, restore or transfer on this interface.
