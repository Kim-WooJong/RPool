# Scoped local schedules (R9)

The final source measurement uses the larger of the authenticated dry-run figure and the verified rescan's file lengths. After the durable intent and final input recheck, the worker checks the dispatch clock against that specific daily window, expiry and preview lifetime. A clock reversal or a missed boundary at this late stage prevents startup and leaves the intent held for investigation, not a retry. A window limits admission, not an already running process. The growth limit is not an OS quota: an unexpectedly large committed result is preserved and stops further saves pending review.

A scoped schedule is the existing dedicated local restic schedule
([RESTIC_SCHEDULE.md](RESTIC_SCHEDULE.md)) with one additional immutable
bound recorded in its standing grant. It narrows that grant and never widens
it. It adds no target, transport, service, network access, unlock, deletion,
credential handling or AI writer.

## Build and platform gate

- Cargo feature `restic-assurance` (implies `restic-scheduled`), off by default in Cargo but included in the macOS and Linux downloads.
- macOS and Linux only; everywhere else the scheduler reports `Disabled`.
- `enrol-scoped` and `scope-review` are refused before any I/O unless the
  build has the feature. A build with `restic-scheduled` but without
  `restic-assurance` refuses `run-due`, `watch` and `renew-after-boot` for a
  scoped job rather than running it unbounded. `status`, `retention-preview`,
  `freeze-preview` and `freeze` keep their existing meaning; none of them saves.

Nothing here installs or starts a timer or a service. `run-due` and `watch`
remain explicit, operator-started commands.

## Enrolment

```text
rpool protection schedule --repo REPO enrol-scoped \
  --source SOURCE \
  --executable BIN --sha256 HEX \
  --password-file PASSWORD_FILE \
  --interval-seconds 86400 \
  --window-start-utc 01:00 --window-end-utc 05:00 \
  --expires-at EXPIRY_UNIX \
  --max-source-bytes 50000000000 \
  --max-growth-bytes 5000000000 \
  --confirm-dedicated --allow-unattended-backup
```

(`enroll-scoped` is an alias.)

| Flag | Meaning |
| --- | --- |
| `--window-start-utc HH:MM` | Daily window start, UTC, inclusive. Strict two-digit `HH:MM`. |
| `--window-end-utc HH:MM` | Daily window end, UTC, exclusive. Earlier than the start wraps midnight (`22:00`–`02:00`). Equal to the start is refused. |
| `--expires-at SECONDS` | Unix seconds. Must be later than enrolment plus one interval and at most 366 days after enrolment. |
| `--max-source-bytes N` | Maximum logical source bytes processed by one save (N ≥ 1). |
| `--max-growth-bytes N` | Optional. Maximum repository growth per save: the larger of restic's `data_added` / `data_added_packed` estimates, and the actual packed bytes of the reconciled save (N ≥ 1). |

All other inputs, both consent flags, the create-only journal and the
physical pins (profile, repository, config, source, executable and password
file identities) are exactly those of `enrol`. The repository must be new and
empty. The enrolment preview (equivalent to the first save) must already fit
the byte caps, otherwise nothing is enrolled.

An existing unscoped job cannot be scoped, and a scope can never be changed or
removed; enrol a new dedicated job (new repository and parent) instead.

## Enforcement on every `run-due` / `watch` heartbeat

The existing order is unchanged: verify the journal, keep holds, sample the
clock and boot session, check journal room. Clock, boot and storage pressure
failures fail closed exactly as before. Then:

1. **Claim.** Grant expired → the heartbeat is committed (so a later clock
   rollback below the expiry is detected as `ClockBackwards`) and the command
   stops with a redacted message. A due slot outside the window is not
   claimed; `watch` checks again every 30 seconds and claims the newest due
   slot once the window opens, recording older slots missed as usual.
2. **Preview.** After the authenticated R2 preview and the stability check,
   the clock is sampled again and the whole scope is checked against the
   preview's `total_bytes_processed` and growth estimates.
3. **Dispatch barrier.** Inside the existing `save_bound` barrier, after the
   final source rescan has re-verified the approval (so the same
   preview-bound tree is being saved), the final room check, the journal room
   check and a fresh trusted clock sample, the identical check runs again
   immediately before intent is committed.
4. **Receipt.** After exact-ID reconciliation, the logical bytes and the
   actual packed growth are checked again.

Outcomes:

| Cause | Where | Result |
| --- | --- | --- |
| Expired or window closed | preview or barrier | Slot recorded missed, no save started, job stays `ready`. |
| Expired | claim | Nothing claimed; command stops. |
| Source or growth cap | preview or barrier | Job held in `scope-held`; no save started. |
| Source or growth cap | receipt | Save recorded as saved; job held in `scope-held` in the same commit. |

Alerts on stderr carry only a fixed category, never a path, size, time,
snapshot ID or approval. A scope stop can never turn an armed (intent)
dispatch into a skip or a success: anything after intent is `uncertain` as
before.

## Human review

```text
rpool protection schedule --repo REPO scope-review --confirm-reviewed
```

- Only releases `scope-held`. `uncertain`, `intent`, `preview-failed`,
  `policy-changed`, clock and boot holds are never released.
- Requires the same profile, an unchanged repository generation and pins,
  journal room, a readable boot identity and a clock not behind the journal.
- A claimed but unsaved slot is recorded missed once; it is never replayed.
- After a reboot the job lands in `boot-changed` and still needs
  `renew-after-boot --confirm-renew`.
- The scope is unchanged. If the source has simply outgrown it, the next due
  slot will hold again; enrol a new dedicated job with a new scope instead.

## Status

`status` for a scoped job uses schema `rpool.restic.schedule.scoped.v1` and
adds a `scope` object (`window_start_utc`, `window_end_utc`, `expires_at`,
`max_source_bytes`, `max_growth_bytes`, `window_open`, `expired`,
`review_required`). `due` is true only inside the window and before expiry.
`window_open` and `expired` are `null` when the clock is not trusted. Unscoped
status output is unchanged.

## Compatibility

- Unscoped policies keep format 1 and byte-identical JSON, so their binding
  key and checkpoint checksum are unchanged, and current readers default an
  absent scope to none.
- A scoped policy is format 2 with a mandatory `scope`. Older readiness
  readers (including 2.31.0) reject this format rather than treating the
  grant as unrestricted. The updated [readiness reader](RESTIC_READINESS.md)
  checks the policy and checkpoint together, and distinguishes an expired
  job, a closed window, and a hold for review. It does not approve a run or
  reveal the selected paths or numeric bounds. The operator's `status`
  command is still the place to check the exact bounds.

## Limitations

- The cap compares both `total_bytes_processed` and the sum of file lengths
  from the final verified rescan. This cannot constrain changes made by an
  unrelated writer after the scan. Keep the source idle during a capture;
  the reconciled receipt is checked as well.
- Growth is an estimate before the save; the reconciled receipt uses restic's
  reported `data_added_packed`, not a filesystem measurement.
- The window uses the trusted wall clock in UTC. There is no timezone or
  daylight-saving handling.
- A closure before intent costs the slot. A closure observed after the intent
  checkpoint but before launch blocks dispatch and requires investigation.
- Review waits while the clock is behind the journal or the boot identity is
  unreadable. Drift of the pins or the repository generation is permanent;
  the remaining path is a new dedicated job.
