# Reusing data from older versions (not just the parent)

Historical selection is **off by default**. Only use `rpool mount ... --reuse-versions` on a coordinated set of compatible clients with accurate clocks, reliable listings and a cleanup grace of at least a day on every PC. A staged historical upload requires the same option to resume. Do not downgrade with pending work. No distributed lock is claimed.

An online-drive upload is incremental when the new file has the same size
and shard layout as its **edit parent**: unchanged stripe groups keep the
parent's shards, only changed groups are uploaded (`src/mount/incremental.rs`).
`same_content` additionally reuses a whole archive when a **current** file has
exactly the same bytes.

`src/mount/version_reuse.rs` extends the incremental base choice to **older
versions of the same file** (grandparent and further back, up to 32 versions).
Typical wins: a file reverted to an earlier state (A → B → A uploads only
metadata), fixed-size images or databases that oscillate between states, and
files whose parent is not a usable base (pack member, different layout, not
uploaded by this workspace) while an older own version is.

## What is chosen

For each pending write, before the upload starts (no staging yet):

1. Walk the file's history from the parent (same event path, newest first).
2. Keep only versions that a fresh upload could compose with: not a pack
   member, manifest v2, same size, exactly the shard size and coding the pool
   gives this size now, a placement that allows reuse (not Resilient,
   FreeRatioUnbounded, Proportional, CapacityFirst or their protected forms),
   published to this drive generation, and uploaded by **this workspace**
   (exact commit receipt and manifest fingerprint, the parent's rule).
3. Hash the new bytes once and count, per candidate and for the parent, the
   whole stripe groups whose data shards are identical.
4. An older version is used only when it keeps **strictly more** bytes than
   the parent (ties: the nearer version). Otherwise nothing changes.
5. Only for that winner the drive cleanup journal is read. Any `Mark`,
   `Deleting` or `Deleted` on a folder the version's manifest names, or an
   unreadable journal, keeps the parent route.
6. The choice is written to `spool/<id>/reuse-route.json` (checksummed)
   before the first incremental write.

The composed manifest is the same v2 manifest the parent route publishes;
no format, key, journal or cleanup rule changes.

## Preconditions for referencing an older version

Drive cleanup (`src/drive_history/cleanup`) deletes an archive folder only
after it published a `Mark`, waited the grace period (at least one day; any
PC's setting is at least that) and re-checked every reference right before
deleting, including drive uploads whose manifest no event names yet.

- At T0 the base's folders carry no mark → no deletion can happen before
  T0 + 1 day.
- The composed manifest is replicated only before T0 + 1 day − 6 h
  (`Fence::check`, called by `incremental::upload_guarded` right before each
  replication). From then on every cleanup re-check sees the manifest and
  keeps (or releases the marks of) the referenced folders.
- After replication every referenced object is verified again; a missing
  object keeps the intent pending with its local data.

The 6 h margin assumes smaller clock differences and listing lag. The implementation rechecks the generation and the cleanup journal immediately before attempting replication. It cannot compensate for stale or dishonest provider results, clock jumps or external object deletion.

## Retries

- `reuse-route.json` pins the base for the staging directory; a retry never
  switches bases (the incremental recipe would refuse it anyway).
- A resumed past route reads the journal again. A mark, `Deleting`/`Deleted`
  or a base missing from the local state abandons the route — but
  only if `publish-attempt.json` (written before the first replication) does
  not exist. Abandoning records `full-upload.json` and uploads the whole file
  under the same archive id; already uploaded group parts stay as unnamed
  drive uploads (kept, not deleted).
- After a replication attempt the route cannot be abandoned: the intent stays
  pending with an error ("preserve staging").
- An unreadable journal on resume is a transient error (retry later).

## Read-only analysis: `rpool reuse-scan`

```
rpool reuse-scan --workspace <dir> [--path <file>] [--file <local file>] [--journal] [--json]
```

Reads the workspace namespace without saving it, hashes the pending upload
images (or `--file`), and lists per file the parent and older versions with:
why a version cannot be used, how many groups/bytes it keeps, its cleanup
state (`--journal`: lists and reads the cleanup journal, nothing else), and
the base `plan` would pick now with the bytes left to upload. Nothing is
written locally or remotely. The drive may stay mounted; the scan sees the
last saved namespace state.

## Limits

- Equal size and identical layout only; insertions that shift data reuse
  nothing (same as the parent route).
- Only versions uploaded by this workspace; other PCs' versions and imported
  archives are never referenced (they may belong to a legacy GC).
- A long upload whose fence expires before replication errors and retries;
  the retry re-reads the journal and normally finishes at once (the changed
  groups are already uploaded).
- The safety argument assumes every deleter follows the drive cleanup
  protocol (mark, ≥ 1 day grace, re-check). Hand-edited `pools.json` with a
  zero grace or clocks more than 6 h apart break it.
