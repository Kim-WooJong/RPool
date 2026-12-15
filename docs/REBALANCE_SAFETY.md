# Rebalance safety and move order

`rpool pool migrate plan POOL --rebalance` (and the GUI rebalance option) plans
logical, after-retirement moves. The order in which one shared budget is spent
decides how many bytes a disk addition or replacement writes. No flag, command,
JSON field or plan format changes.

## Staged batch (planner only)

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

## Unchanged guarantees

- Every committed move passes the same `transition`: no same-capacity-domain
  destination, checked logical capacity, no new or worse group/backing/
  outage/spread limit violation. Gap threshold (5 points) and no-overshoot rule
  are unchanged.
- Previews run on a scratch copy of the logical budget and only choose order.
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
- Previews add planner CPU (about one extra optional pass per unaffected unit).
  With rebalance on, drive classification, probes and estimates now run in
  parallel again; only the in-memory decision is sequential.
