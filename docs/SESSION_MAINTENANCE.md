# Maintenance → Integrity → Scheduled maintenance

Release builds offer verification, scrubs and restore drills. The strict backup
schedule and all pinned route fields below are **developer-build only**.

Schedules are opt-in and live only for this running GUI session. No service, OS login task or portable schedule is installed. A review is not an authorization. After **Enable for this session and run when idle**, the first period is due immediately when the GUI task runner is idle. Later periods are aligned to multiples of the interval since the Unix epoch (UTC; 168 hours is not a local Monday). There is no replay of missed periods. Pause stops future starts, not a job already in progress.

- **Strict folder backup** runs `backup run-due` with an absolute source path, a dedicated set and a pinned SFTP routes file. Use only on supported macOS/Linux destinations. Reconciliation of an older ID is not a receipt for the present period. After a successful older resume a subsequent check is due after five minutes. Errors or missing evidence pause this schedule, not a blind retry.
- **Verify latest backup** invokes `verify-due` on the newest discoverable index. It may download all payloads. This is not an attestation about every parity shard, nor a guarantee that the newest index is the expected scheduled ID. For exact ID binding use the CLI.
- **Full archive scrub** uses a local manifest path, two workers and no repair flag. It reads remote bytes and can update the normal local integrity record. It never schedules repairs.
- **Restore drill** takes one exact ID and a protected local parent. A daily or 168-hour schedule restores the chosen snapshot to a distinct `drill-ID-PERIOD` folder and verifies files against the index. It does not follow later IDs or clean up old copies. Allow space for each plaintext restore and scratch. Never use a synced destination. A collision or interrupted restore remains for inspection.

Use the same routes file as the source for strict backup checks. Strict routes, when supplied, are not silently downgraded. The scheduler holds its reviewed binding in memory; a detected change in the pool, route file, remote roots or executable setting requires a new review. This is not a cross-PC mutex. Do not run competing schedulers on the same job or change live credentials during work. Review the current task and `backup ... receipts` before restarting a paused job.

[Cycle semantics](BACKUP_CYCLE.md) · [Recovery drill](RECOVERY_DRILL.md) · [Storage audit](PROTECTION.md)
