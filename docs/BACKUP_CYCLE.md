# Periodic PC folder backup with `run-due`

**Development only.** This command requires `strict-sftp-candidate` and is
disabled in the release binaries. Use manual [folder backup](PC_FOLDER_BACKUP.md)
and the [verification schedule](SESSION_MAINTENANCE.md) in released builds.

An external scheduler or the [opt-in GUI session](SESSION_MAINTENANCE.md) can
invoke this one-shot command periodically. RPool does not install an OS
scheduler, run a background service or persist an armed calendar.

```text
rpool backup --pool POOL --name JOB --sftp-routes ROUTES run-due SOURCE --since-unix SECONDS
```

Use the [strict SFTP setup](PC_FOLDER_BACKUP.md) on macOS or Linux. There is
no legacy fallback. Use a **dedicated NAME** for one source folder, one PC,
one account/configuration directory and one schedule in this pool. Keep the
pool label, source folder identity, routes, trust inputs, keys and effective
policy stable. Do not mix `create`, legacy writers, or another PC into this set.
A manual strict `create` can change which run is current.

## Choosing the bound

`SECONDS` is the **inclusive start** of the desired period, in whole Unix
seconds (UTC), positive and not in the future. The scheduler computes it and
passes the **same value** to every invocation for that period, including
retries. For example, for a UTC daily backup, poll periodically with the Unix
time of that day's 00:00 UTC, not the current time or a sliding lookback. For
local calendar days, handle timezone and daylight-saving transitions outside
RPool. Advance the bound only for a new period.

The comparison uses the millisecond creation time encoded in the snapshot ID
(assigned during planning), **not** the upload completion time, file timestamps,
or the time the command was launched. There is no upper period boundary or
queue of missed intervals. A later snapshot also satisfies an earlier bound.

## What one invocation does

The same local pool/NAME lock protects selection, reconciliation and publication.
A concurrent strict invocation that finds the lock busy fails rather than
waiting or creating another snapshot. Retry later with the same bound.

| Current local strict run | Result |
| --- | --- |
| No run yet | Start one snapshot. |
| Completed, ID time at or after the bound | Return `snapshot=… already_completed=true` for the same ID. No source inventory or new upload. This is not a remote integrity check; strict route setup can still require provider access. |
| Completed, ID time before the bound | Start one new snapshot using the normal incremental path. |
| Unfinished, **any age** | Resume only that ID using its frozen tree, plans and dispatch records. Never start a successor in this invocation. |

For example, if yesterday's interrupted run succeeds on today's first poll,
that success confirms **yesterday's ID only**. Poll again with today's same
bound to start today's snapshot. Further polls with that bound return its ID
once complete. This is why a scheduler should poll repeatedly even after a
successful recovery, not assume every zero exit produced a current-period ID.

## Failure boundaries

- On a failure, preserve the original source and protected `backup-runs-v1`
  journal (including sidecars and dispatch records). Correct the problem and
  retry with the same bound. An unfinished run requires unchanged source
  contents. A different source identity, incompatible journal, changed policy,
  trust or keys blocks even a rollover from a completed run.
- Unfinished work never expires automatically. A potentially dispatched final
  write must be verified under its original identity; an absent, damaged or
  unverifiable result is not permission to resend it or create a replacement
  snapshot. Stop and investigate persistent failures. Do not delete records to
  force progress. Partial publication may already be visible in `backup list`.
- This is **local** deduplication, not a distributed lock or an exactly-once
  guarantee. Selection uses the current journal, not the remote catalog. A
  missing pointer with nonempty generations is refused, but losing, rolling
  back or changing the whole journal can look like a first or older run. A
  different PC, user, config directory or pool label can act independently.
- Keep the PC clock accurate. A future bound or future current ID is rejected;
  clock errors and period boundaries crossed during scanning can still assign
  work to a different period. Neither the local clock nor the journal is an
  independent proof of remote durability. No retention or cleanup is implied.
