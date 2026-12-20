# R5 — opt-in foreground restic scheduler

For a new job with an expiry, daily UTC window and per-save caps, see [scoped local scheduling](RESTIC_SCOPED.md). This does not change existing grants. For independent evidence and non-destructive retention previews, see [recovery assurance](RESTIC_ASSURANCE.md).

The macOS and Linux downloads include this scheduler. In source builds, `restic-scheduled` is off by default, includes `restic-operations`, and requires macOS or Linux with local writes enabled. The manual operations feature alone does not enable any scheduler operation, even `status`. This is not an installed service. It starts neither on login nor when the GUI opens. Start with disposable data and verify a restore before relying on a schedule.

## Before granting standing consent

- Read [the R2 requirements and trust boundary](RESTIC_OPERATIONS.md). Use an already initialized, **empty**, dedicated local restic repository in a private, owner-only parent (normally mode 0700). No other job in that parent. No concurrent writers, manual saves, transfers, maintenance or external changes to this repository. Keep it outside RPool configuration and synchronized, virtual, temporary or network storage.
- Use the independently verified native restic **0.20.0** binary, its unarchived SHA-256, a separate owner-only password file and a stable physical source directory. All paths must be absolute and supported by the local bridge. No links, nested mounts, live application stores or mutable directory aliases. Keep sensitive state outside the source. Stage consistent ordinary files; source **contents** may change between slots, not the directory identity.
- The grant authorizes automatic local snapshots of **future contents** of this entire source, not merely today's preview. Choose a small enough source and a long enough interval for repeated hashing, dry-run, backup and reconciliation. No space reclamation is scheduled; monitor disk use and the R2 inventory and snapshot limits independently.

## CLI

Syntax examples with placeholders; `--repo` precedes the subcommand. Use exactly the same repository spelling on every invocation.

```text
rpool protection schedule --repo REPO enrol --source SOURCE --executable BIN --sha256 HEX --password-file FILE --interval-seconds 86400 --confirm-dedicated --allow-unattended-backup
rpool protection schedule --repo REPO status
rpool protection schedule --repo REPO run-due
rpool protection schedule --repo REPO watch
rpool protection schedule --repo REPO retention-preview --keep-last 10
rpool protection schedule --repo REPO renew-after-boot --confirm-renew
```

- `enrol` authenticates, checks the empty repository and runs a dry-run, **not** a save. Both consent flags are mandatory. The first slot is one interval after enrolment. Intervals are 60–31,536,000 seconds, based on Unix time, not a local time-of-day or DST rule. No overwrite, implicit reset or policy editing.
- Choose either periodic `run-due` invocations or a foreground `watch`. The latter retains the owner lock across sleeps and checks at most 30 seconds apart while idle. Neither detaches, installs an OS job, or starts a second owner. Stop the foreground process only while idle; forced interruption can require investigation. A failed or held run exits nonzero.
- `status` reads the checkpoint plus the clock and boot session. It does not run restic, check credentials, verify current repository health, or change the job. It can inspect an active watch; an overlapping checkpoint replacement can make the read fail closed. `journal.phase`, `next_due`, `last_attempt_slot`, `last_saved_slot`, `missed_slots` and `last_missed_slot` describe **recorded slots**, not exact backup completion times. Also inspect `clock_ok`, `due` and `unrecorded_missed_slots`. A successful status read need not mean the job is healthy.
- `retention-preview` requires exclusive job access and a ready, unchanged repository. It authenticates a fresh listing and prints only counts including `max(snapshots − keep_last, 0)`. This is hypothetical, not restic grouping semantics, a reclaimable-byte estimate, a deletion list or maintenance authorization.

## What a slot does

Successful saves write a private `save-<slot>.pin` commitment before publishing a ready checkpoint. This is not a remote backup. To review a complete encrypted generation for delivery, follow [the frozen-copy workflow](RESTIC_HANDOFF.md). It does not grant the scheduler network access. [Local alerts](RESTIC_READINESS.md#local-alerts) distinguish a due slot from a failed or uncertain save.

An owner waking late claims only the newest due slot. Earlier expired slots are counted as missed. Slots reached while a successful run is already busy are counted too; there is no catch-up queue. For example, with a 60-second interval and slots at 100, 160 and 220, a wake at 225 records two missed slots and tries only 220. While no process is running there is no live monitor or notification; gaps become durable on the next eligible owner check. Misses and holds use redacted stderr and checkpoint fields, **not** external delivery.

The owner persists `preparing` before preview. It verifies the pinned inputs and previous repository generation, obtains a **fresh R2 preview**, rechecks the approval, source, clock and local space, and durably records `intent` before dispatching the actual save. Only a reconciled `Saved` result and a new generation observation allow a success checkpoint. A saved slot is neither a verified restore nor remote protection. The scheduler cannot plan/send to a pool, forget, prune, unlock, delete snapshots, initialize repositories, or execute user-supplied command flags. There is no fallback transport.

### When space runs short

- A ready heartbeat requires 1 MiB of available space for the journal. If there is less, the owner does not claim a slot or report a new durable miss. `watch` warns once per low-space episode and checks again after 30 seconds. Clock and boot barriers still apply. A fresh claim is possible only after the check passes.
- A **measured shortage before intent** after claiming a slot skips that slot and counts elapsed slots once, provided the checkpoint succeeds. The last good snapshot and its witness remain intact. The cause is reported on stderr; the compatible journal records missed slots, not their cause. `watch` waits for the next regular slot and never queues a retry. For either shortage, `run-due` returns nonzero even when a status line is available.
- Insufficient and unknown are different. An unreadable measurement does not authorize a write. If preparation cannot be validated, the owner stops. Once intent has been attempted, an incomplete or unknown result remains blocked for investigation. An inability to write the journal cannot prove a skip, a save or a safe retry. See [local space checks](RESTIC_OPERATIONS.md#local-space-checks).
- The filesystem can still refuse a journal write even above the 1 MiB threshold. A journal allocation or writeback error (`ENOSPC` or `EDQUOT`) stops the operation and reports the cause without private paths. It is not a measured preflight shortage: preserve all records, verify what actually happened, and do not automatically retry.

## Private journal and holds

`rpool-restic-schedule-v1` is a fixed private sibling of `REPO`, never a repository object. Its `policy` file is also the local advisory owner-lock inode. Policy includes paths, interval, binary digest, boot-session commitment, file/directory identities and repository config commitment. Password bytes, approval tokens and snapshot IDs are not stored. Protect the paths as sensitive metadata: command-line arguments can appear in process listings. A checksummed `state` checkpoint binds the policy and journal identities to progress, alerts and the generation fingerprint. Updates use an exclusive `pending` file, sync, atomic same-directory replacement, directory sync and read-back. This is a bounded latest-state journal, not a full audit log, a signature, or protection against same-account tampering, wholesale rollback or an external writer.

**Stop and inspect, never replay blindly.** An observed backwards clock, changed/unavailable boot session, input drift, failed preview, abandoned preparation or unresolved save blocks automatic dispatch. `intent` after owner loss is uncertain even if no snapshot is obvious. A post-intent failure can leave an incomplete or complete snapshot. If storage fails even a new alert may be unwritable; the last durable phase, leftover `pending`, inaccessible or malformed journal must be treated as unsafe. Preserve the repository, journal and diagnostics. Verify no other process is active, investigate the clock and physical inputs, and independently inspect snapshots and test recovery using the manual bridge. Do not remove a lock, edit or discard state, or start another writer as a workaround.

**After a real reboot only**, review the saved policy, clock, latest snapshot and input locations. `renew-after-boot --confirm-renew` allows an explicit new boot binding only from `ready` or a clean `boot-changed` with no outstanding attempt. The original local profile, physical inputs, generation and authentication must still check out. It records elapsed slots as missed and saves no snapshot. Start `watch` separately. This cannot reset an uncertain or failed job; there is no force-repair command. A new isolated trial requires fresh consent and a separate empty repository and parent after investigation. No OS service is installed. Other profiles cannot run the grant; ordinary R2 saves and R4 planning/publication are refused for the reserved parent.
