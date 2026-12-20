# Restic retention and capacity preview

`retention` is a read-only calendar preview for an authenticated, complete restic snapshot listing. Use the [assurance prefix](RESTIC_ASSURANCE.md) followed by `retention`. The parent command authenticates the local listing through restic. The planner never forgets, prunes or unlocks, accepts no individual IDs, and returns aggregate figures only. It confers no deletion authorization.

## Flags

| Flag | Default | Meaning |
|---|---|---|
| `--keep-last N` | 3 | Keep the newest N snapshots. The newest snapshot is always kept, even with 0. |
| `--keep-daily N` | 7 | Keep the newest snapshot of each of the latest N **UTC** days that have a snapshot. |
| `--keep-weekly N` | 4 | Same for ISO weeks (Monday start, UTC). |
| `--keep-monthly N` | 12 | Same for UTC calendar months. |
| `--keep-yearly N` | 0 | Same for UTC calendar years. |
| `--keep-within-days N` | 0 | Also keep every snapshot younger than N days at evaluation time (0 disables). |
| `--protect-verified all\|latest` | `all` | `all` protects every snapshot with an authenticated successful restore drill. `latest` protects both the newest verified snapshot and the snapshot most recently rehearsed, including time ties. These can be different backups. |

Counts are at most 10000 and `--keep-within-days` at most 36500. A snapshot is kept if any rule keeps it. Periods are counted among those that contain snapshots (like restic), not back from today. Snapshot times are converted to UTC before bucketing, whatever offset restic recorded. Snapshots with the identical newest instant are all kept; other ties go to the lower ID so the result never depends on listing order.

There is deliberately no flag for a snapshot ID, path or repository.

## What is always protected

- The newest snapshot.
- The newest snapshot with a successful authenticated drill **and** all snapshots tied for the latest rehearsal time. If no listed snapshot has a drill the preview is blocked. An invalid or foreign receipt or an absent referenced snapshot stops the outer evidence check before planning.

A restore drill proves that one snapshot restored at one time. It does not prove the repository will stay readable.

## Result

`status`:

- `candidates_available`: the evidence is complete and the rules leave snapshots outside every protection. `actionable` is true only here, and still only means "worth reviewing".
- `nothing_to_forget`: nothing falls outside the rules. Reclaim is a known 0 for this plan.
- `blocked`: `blockers` lists static codes and `plan` and `reclaim` are `null` on purpose. Codes: `no_verified_evidence`, `clock_implausible` (evaluation time before 2020 or out of range), `snapshot_in_future` (a snapshot is more than 5 minutes after the evaluation time), `snapshot_time_implausible` (before 2000).

`plan` reports kept and candidate counts, how many were kept by each rule (a snapshot can count for several), verified and unverified kept, verified candidates (only possible with `latest`), restore points and history span in days before and after, and the oldest kept and oldest/newest candidate times (Unix seconds). `snapshots` reports totals, verified count, restore records matching no snapshot, and how many snapshots are newer than the last verified one.

## Reclaim range

Snapshots share deduplicated, encrypted data, so the physical space freed cannot be computed without reading the repository with restic, which this preview does not do. `reclaim` therefore gives a labelled range from a read-only file inventory (names, sizes and modification times only), always `guarantee: estimate-only`:

| Field | Meaning |
|---|---|
| `min_bytes` | Sum of candidate snapshot object lengths, not a minimum physical saving. Actual freed disk blocks may be zero. |
| `likely_max_bytes` | `min_bytes` plus packs written while a candidate was the latest backup start. Data introduced there but still used by a kept snapshot is retained, and orphan or rewritten packs are missed, so this is an upper estimate, not a bound. `null` when most pack times cannot be placed (for example after a copy that reset times, or a later prune). |
| `ceiling_bytes` | All pack and index bytes plus the candidate objects. |

`null` means unknown, never zero. Space is only returned to the pack files by a later prune, which can briefly need extra space and may leave a small unused share. Any irregularity in the repository layout, a size overflow or the entry limit (250000) makes the inventory unknown rather than partial.

## Scope

Run only against a repository the caller has locked and revalidated for the whole operation. The preview does no revalidation of its own beyond checking that the listing equals the physical snapshot objects.
