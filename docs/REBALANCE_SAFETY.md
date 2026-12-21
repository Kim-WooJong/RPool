# Rebalance safety and move order

`rpool pool migrate plan POOL --rebalance` (and the GUI rebalance option) plans
logical, after-retirement moves. The order in which one shared budget is spent
decides how many bytes a disk addition or replacement writes. No flag, command,
JSON field or plan format changes.

## Staged batch (planner only)

The integrated planner also reserves the estimated **physical** cost of
the remaining mandatory copies in each batch before optional work. This
is separate from logical capacity after retirement. It is not a reservation
against another process or a different batch: the complete storage preview
and fresh execution checks must still admit the plan.

Archives, and separately the drive's files, are classified first. Their
rebalance decisions are then made as one ordered batch:

1. Every unit's mandatory departures (removed remote, outage bound, shards on
   remotes outside the pool) are placed and charged, in enumeration order.
2. Optional moves (limit repair, read spread, free-ratio balance) of units that
   are written anyway (relocating or departing).
3. Optional moves of the other units. With minimal transfer: enumeration
   order. With the default full copy, where touching an archive rewrites every
   shard: units with policy (limit/spread) moves first, then by previewed moved
   bytes per copied byte, the cheaper unit first, then enumeration order.

Before, each unit ran all phases before the next unit. An early unaffected
archive could balance toward a new disk on a budget that did not yet include
later departures; those departures then landed on the gap balance just made.
The replacement scenario in `rebalance_tests` describes a case with one
departing archive and one unaffected archive. Its expected write counts are
not a measurement of provider traffic or a guaranteed reduction.

## Physical peak gate

Rebalance scores moves on logical space *after* the originals are retired,
but every copy is written while the originals are still there (they go only
at clean-up). With the default full copy, touching an otherwise unaffected
archive also rewrites its kept shards on their own account, usually the full
disk the balance is trying to relieve. A plan whose optional balance did not
fit at that peak was rejected as a whole by the storage preview ("no fit"),
so a disk replacement could not even start its mandatory departures.

The planner now keeps a second, physical ledger per capacity domain, seeded
with the same free bytes (originals retained):

1. A unit's mandatory work (departures; the whole unit when it is written
   anyway) is always charged, exactly as planned.
2. Its optional moves (limit repair, read spread, balance) are previewed on a
   scratch copy of the logical budget and charged with what that unit would
   then create: every shard in full copy, only moved shards in minimal
   transfer, each at the crypto bound, plus one metadata object per account
   (the bound `exact` freezes).
3. They are kept only if no domain they add bytes to drops below zero.
   Otherwise the unit keeps exactly its departures, its logical budget is not
   spent, and later units may still balance within what is left.

Plan notes: each affected entry says `rebalance deferred: N optional shard
move(s) left out ...`, and the rebalance summary ends with
`physical peak: optional balance deferred for N unit(s) ...` naming the
short domains and how to continue: run the plan, finish clean-up, plan
`--rebalance` again (or `--minimal-transfer`, which writes only moved
shards but needs every PC upgraded and stopped). The GUI review shows the
same as a recommendation. The gate only removes optional moves; it adds no
move, flag, default, plan field or journal change.

The gate is enabled by `Rebalancer::with_peak_gate` where the real planner
builds its rebalancer; unit tests that construct a bare `Rebalancer::new`
keep the logical-only behaviour they describe.

## Unchanged guarantees

- Every committed move passes the same `transition`: no same-capacity-domain
  destination, checked logical capacity, no new or worse group/backing/
  outage/spread limit violation. Gap threshold (5 points) and no-overshoot rule
  are unchanged.
- Previews run on a scratch copy of the logical budget and only choose order.
- The peak gate never admits a write either: it is a planner-side estimate.
- Logical credit never admits a physical write. Exact object contracts,
  `storage_preview`/`storage_budget` admission with zero retirement credit,
  fresh quota checks and reservations still decide execution.
- Move scoring is in memory. Creating a migration plan still publishes a new
  journal entry in the cloud, including comparison plans; it does not copy
  file data. Existing frozen plans, adoption, retirement and borrowed-object
  fences are retained. Execution re-validates frozen contracts as before.

## Limits

- The ordering is a heuristic: fewer bytes are typical, not guaranteed minimal.
- Archives and the drive are still separate batches: archive optional moves
  are decided before the drive's mandatory departures.
- Full-copy relocation still copies every shard of a touched archive; only
  minimal transfer borrows unchanged shards.
- The peak ledger sees only units this rebalancer plans. Re-encoded entries
  are not charged, and archive optional moves are still decided before the
  drive batch's departures; the storage preview stays the authority, so such
  a plan can still be blocked ("no fit"). The gate keeps or drops a unit's
  optional moves as a whole; a smaller subset that would fit is not searched.
  The cost mirrors the frozen bound; a different relocation layout can make
  it differ slightly from the preview at the margin.
- Previews add planner CPU (about one extra optional pass per unaffected unit).
  The gate adds one scratch copy of the per-domain budget and one cost pass
  per unit, no extra optional pass.
  With rebalance on, drive classification, probes and estimates now run in
  parallel again; only the in-memory decision is sequential.
