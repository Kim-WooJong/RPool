# Automatic metadata read cooldown

## Scope

The normal drive opener binds `Tracker::with_catalog` to the existing catalog and the effective workspace metadata roots. The recovery-only opener does not participate. `placement_target` must resolve to the same nonempty backing section in this catalog. Unknown, aggregate or cyclic targets remain separate. No quota domain, backend type or name similarity is used. The tracker retains only ordinal groups for this open drive; there is no cross-process coordination.

## Policy

Only `Maintenance::poll_pull` gates work, for both writable and read-only mounts. The normal cadence and every required hold must be satisfied. A held tick starts no attempt, advances no timer, and does not sleep or report an empty list. Startup, strict/manual and history reads are not gated. As in the original tracker, newer completed observations supersede older ones. Complete success clears holds; partial observations do not acknowledge full success. A hard failure may not have queried all later replicas.

Per actual failed round and group: confirmed rate limit 30 s doubling to 15 min; transport/timeout 5 s doubling to 5 min; refusals/authentication 60 s doubling to 15 min without relabeling a 403 as a rate limit. No extra delay for cancellation, invalid records, missing records or unknown local failures. A recognized read refusal/limit carrying an explicit numeric delay or IMF-fixdate uses at least that wait, capped at 24 h. Longer normal mount intervals still apply. `ReadRefusal.read_wait` is diagnostic only and retains the previous operational kind. No change to mutation classification, generic scheduler waits, write replay or readback policy.

Admission uses `Instant`; monitor timestamps are projected onto UTC at sample time. `reception.read_waits` reports the contributing replica and `next_retry_unix` is the first possible automatic retry including cadence. Both fields are optional for older samples. This is a lower bound, not a promised start. Neither the account mapping nor provider text is serialized.

## Boundary

The mount hands the tracker a completed round, not every individual transport result. This admission gate does not interrupt an already-running call or suppress additional best-effort folder/checkpoint reads **within** that round. A successful checkpoint fallback can hide the original refusal. If per-operation enforcement is needed, pass an explicit automatic-only admission context from `src/mount/pool_sync.rs::receive_metadata` through its event, folder and checkpoint transports to `src/mount/shared_transport.rs::{entries,read_verified}`. Preserve the original typed error, never convert a hold to `NotFound`, and do not install a process-wide gate on all rclone calls.

Regression scenarios are in `cooldown.rs`, `read_signal.rs` and `maintenance.rs`.
