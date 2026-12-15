# Single-outage estimates in `rpool status`

```sh
rpool status large.iso.rpool.json
```

After the existing status output (and the quota table if `--usage` succeeds),
`status` prints a `failure_model`, a `failure_baseline`, then one
`failure_scenario` per configured alias in the archive. Each row starts from
**the same current snapshot**, not the result of the preceding row. This is
read-only: no extra storage probes, provider discovery, quota requests, repairs,
or changes to configuration or manifests. The estimates do not change the exit
status, the earlier recovery summary, or `single_provider_failure_safe`.

## What the numbers mean

- `failure_model=size_only`: only shards that passed the existing size probe
  count as available. This is not hash verification, a restore test, or an
  atomic snapshot. Missing, wrong-size, corrupt and error results all count as
  unavailable. A provider error is **not proof of data loss**. The earlier
  `provider_error_groups` summary separates these groups; this conservative
  simulation includes them, so the counts can differ.
- `data_bytes` is the original file length. `parity_bytes` is the sum of all
  manifest parity shard sizes, including offline shards. `parity_overhead` is
  that sum divided by the original length as a percentage (`n/a` at zero).
  This can exceed the earlier nominal M/K ratio because even a short final
  group has full-size parity. It excludes encryption, metadata and provider
  accounting overhead.
- For a Reed–Solomon group with K data slots and M parity slots, a group fails
  if more than M **physical** shards are unavailable. The unused data slots
  of a short final group are known zeros. Without coding each real data shard
  stands alone with no parity: `uncoded_shards`, `unrecoverable_uncoded_shards`
  and `newly_unrecoverable_uncoded_shards` replace the corresponding group
  fields. An empty archive has zero units and no outage rows.
- `failure_baseline` counts existing failures. In each scenario,
  `lost_ok_shards`, `lost_ok_data_bytes` and `lost_ok_parity_bytes` describe
  only the additional, previously available shards taken offline. A fully
  offline alias still has a row, with zero additional losses.
- `unrecoverable_groups` is the **total** after the outage;
  `newly_unrecoverable_groups` counts only groups that crossed the limit.
  `exposed_data_bytes` is the full original data length of all failed groups,
  including fragments still readable. `unrecoverable_data_bytes` counts
  only unavailable data fragments in those groups. Both are totals, not
  deltas. Losing another readable fragment in an already failed group can
  increase the second number without increasing the failed-group count.
  Neither number includes parity or virtual padding. Even one failed group
  means a complete restore cannot be assumed.

For example, with K=2, M=1, two 10-byte data shards and a 10-byte parity
shard, suppose one data shard is already missing. Losing only the parity
shard takes zero additional data bytes offline, but causes one new failure:
20 data bytes are exposed and 10 are unrecoverable under this model.

## Simulate one NAS or another shared outage

`alias="disk1"` removes **all** `disk1:` paths together. Distinct aliases may
still share a NAS, account, credential, or other failure point. A manifest can
name a crypt location or wrapper, whereas the configured failure identity in
`provider_domains.json` belongs to the concrete backing connection. Status does
not guess that mapping from alias spelling, paths or capacity groups, even with
`--usage`. `physical_independence=unknown` always applies; zero failures in the
rows do **not** establish physical single-provider safety.

To also simulate explicit sets of aliases, pass inline JSON for this invocation
(POSIX shell example; the archive here uses exactly the three names shown):

```sh
RPOOL_STATUS_FAILURE_GROUPS='[{"id":"nas","aliases":["disk1_crypt","disk2_crypt"]},{"id":"cloud","aliases":["cloud_crypt"]}]' \
  rpool status large.iso.rpool.json
```

This environment variable is **JSON text**, not a file path or CLI flag.
Use non-secret labels. Each `id` must be unique and contain 1–64 ASCII letters,
digits, `_` or `-`. Each list must be nonempty. Include every configured name
before `:` in this manifest exactly once, case-sensitive, without paths or
colons. Include singletons explicitly. For overlapping hypotheses run separate
simulations with different partitions. The mapping is a user assumption, not
verified topology; only its structure and coverage are checked.

`grouping` explains the output:

- `not_declared`: default; alias rows only, no inferred domain rows.
- `user_simulation`: also prints `simulated_domain="nas"`, etc. Each such row
  removes all members of that set together, leaving other sets at baseline.
- `invalid_declaration`: the entire declaration is ignored, not partially
  applied. Alias rows remain. Check JSON, IDs, duplicate names, exact coverage,
  and unexpected fields. The raw input is not echoed as an error.
- `unresolved_alias`: at least one shard has an ambiguous configured name or
  its location and probed object disagree on the name. Only the model and
  baseline are printed, not a misleading subset of outages. Configured names
  must pass rclone address parsing, have no surrounding whitespace, and contain
  neither `,` nor `=`.

Legacy v1 only validates a plain layout. If a v1 document instead supplies
coding metadata or parity entries, the added diagnostic reports
`failure_model=unknown reason=unsupported_legacy_layout` rather than trusting
unvalidated group information.
