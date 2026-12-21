# Local backup readiness

Included in the macOS and Linux downloads. In source builds, `--features restic-readiness` is off by default. Alone it does not enable strict SFTP, add a scheduler, install a service, send notifications, or provide a way to save or restore data. The development reader handles both unscoped and scoped scheduler policies plus recovery records, not arbitrary restic repositories. No external restic executable or network connection is needed for these checks. The separately enabled [local executor](RESTIC_SCHEDULE.md) includes these readers. The [recovery wizard](RESTIC_RECOVERY.md) requires separate write and transport gates.

The Protection center offers explicit local checks and an interruption guide. Paths and expected selections are local inputs. Use a trusted machine: command arguments can be visible to other local processes. Never enter key or password contents in a command, log, or chat. Use real, owner-only local files and directories outside the RPool configuration tree. Do not use synced folders, aliases or mounted storage.

## Interrupted backup or missing original PC

In the Protection center, explicitly enable the **interrupted backup guide**. If the original PC is unavailable, choose that option; it skips local inspection entirely. Otherwise select the exact enrolled repository on the original profile. A local check is a single, read-only observation. Review the resulting guidance, preserve evidence and use the checklist only as a reminder. The navigation button opens a **blank** recovery record check, not a writer. It does not pass a repository path, an ID, a ticket or a prior approval.

```text
rpool protection readiness incident --repo REPO [--count-snapshots]
```

This is a separate **human-only** command, never an assistant action or background check. It verifies the enrolled checkpoint, current profile and the original physical repository and config binding. It observes the locks directory without taking or releasing a lock. It does not execute restic, inspect the source, read the password, load a recovery key or contact a pool. The optional count examines the names and metadata of at most 4,096 snapshot objects, not their contents. A missing, changing or unsupported listing yields no count, not zero. A pending checkpoint, wrong profile, changed repository or unusable journal cannot provide a trustworthy observation.

The `rpool.readiness.incident.v1` reply retains the recorded phase and slots. `owner` is `unknown`; `automatic_retry`, `remote_verified` and `restore_verified` are false. `locks` distinguishes `present`, `none_observed` and `unknown`. A lock can belong to an active job; absence does not prove exclusive access. A count is not the number of valid backups and cannot identify which point was saved. No paths, credentials or snapshot IDs are returned.

- **Preparing:** a worker may still be running. Check the original owner; do not start a second job.
- **Intent or uncertain:** a write might have happened even if the program never reported success. Keep every partial directory, lock and job record. A reboot, a later timestamp, or another snapshot name cannot resolve this uncertainty. Do not retry, edit the journal, or unlock as a shortcut.
- **Original inaccessible or locked:** leave it untouched. Obtain an independent copy, confirmation of the intended point and the separate recovery material. Compare the complete pool, archive and snapshot selection below. The [new-PC recovery wizard](RESTIC_RECOVERY.md#desktop-wizard) still requires independent verification and separate approvals for a fresh repository and a fresh file destination. Compare the restored contents with independently kept evidence before use.

## Has a scheduled backup been missed?

```text
rpool protection readiness schedule --repo REPO
rpool assistant protection schedule --repo REPO
```

Use the original RPool profile and exact repository path of the enrolled job. The reader checks the existing private sibling journal. It does not open the backup source, execute restic, probe storage or issue a retry. An unreadable or changing checkpoint is an error, not a successful empty result. A checksum helps detect torn or mixed checkpoints; it cannot prove freshness against deliberate rollback.

For a [scoped job](RESTIC_SCOPED.md), a trusted `clock` reads `window-open`,
`outside-window` or `expired`. An unreadable, reversed or different-boot
clock is never used to classify the window. The UTC window and expiry limit
**new starts**, not an already running backup. `due` is false outside the
window or at expiry; unrecorded misses are projected only when due. Do not
use the older clock enum to interpret a scoped response. The recorded phase
is independent. `scope-held` may follow a rejected preview **or** a saved
snapshot. Compare the last recorded slot and repository before any human
review. Review cannot extend the grant, change a cap or resolve `uncertain`.
The local alert kinds `scope_held`, `expired` and `outside_window` do not
authorize a retry. An unconfirmed save always takes priority.

- `phase` is what was recorded. `preparing` or `intent` might belong to a live worker. Never start a second one to investigate.
- `clock` describes the current time and boot observation. A reboot or a backwards clock requires investigation. `due` is not permission to execute.
- `missed_slots` counts earlier missed slots already recorded. `unrecorded_missed_slots` counts additional elapsed slots before the newest due slot, without writing the journal. For example, with the next slot at 100, an interval of 60 and a valid clock at 225, slots 100 and 160 have elapsed and slot 220 is due.
- `last_saved_slot` is a schedule boundary, not a completion time or proof of a working restore. The assistant's `ok` only means the status was read. Query `assistant capabilities` for `restic.schedule_status`.

## Local alerts

```text
rpool protection readiness alerts --repo REPO
rpool assistant protection alerts --repo REPO
```

The first returns `rpool.schedule.alerts.v1`; the second returns the same object inside the ordinary assistant envelope. `kind` and `action` describe the lead issue, not a command. Look at `phase`, `clock` and both missed counts too. `clear` means no current warning in this observation, not that a restore has been verified. `due` and `preparing` are informational. `unconfirmed` takes precedence when a save could still be active or committed. Check the owner and reconcile independently, never launch a blind retry. An unreadable journal is a failed observation, not an all-clear. Alerts cannot acknowledge, reset or unblock the job.

In the Protection center, explicitly start the optional monitor for one schedule. It checks while the card is visible, at most one request at a time, roughly 60 seconds after each completed check. Repeated alerts in one episode are grouped. Pausing, editing the selection, switching modes or leaving the screen stops the monitor. It is not persisted, does not schedule backups and does not notify other channels.

## Does the recovery record identify the expected backup?

```text
rpool protection readiness recovery --record RECORD --key-file KEY_FILE --expect-pool POOL --expect-archive ARCHIVE --expect-snapshot SNAPSHOT
```

Provide the existing authenticated recovery record and an independent private file containing its 32-byte binary key. Supply the exact pool name, full RPool transfer archive ID and full restic snapshot ID from a separately trusted source. Do not derive these expectations from the record you are checking. A valid old record can otherwise be mistaken for the desired one. A mismatch or invalid input fails without printing the selection. The assistant command surface cannot select a recovery key or request this operation.

Successful results use `rpool.readiness.v1`. A matching authenticated record is evidence only of the selected identifiers. Both `remote_verified` and `restore_verified` remain false. A separate drill must still retrieve the repository and restore the requested snapshot to a new location before checking its contents.

The reader pins both private files before reading, rejects aliases and
rechecks the parent directories, file identities and change metadata after
matching the trusted selection. This is not an atomic filesystem snapshot,
a lease, or authentication of a new PC. Verify the destination computer,
recovery media and server identity independently. Never take a replacement
trust anchor from the backup being checked.
