# Move bundle lab (test-only)

`src/mount/move_bundle_lab.rs` and `src/mount/move_bundle_lab/` are a
**test-only** experiment, compiled only through `#[cfg(test)] mod
move_bundle_lab;` in `src/mount/mod.rs`. It asks one question:

> Can one same-pool directory move (files **and** empty folders) be applied
> on a receiving PC as a single durable transition, and can the sending PC
> tell, per named receiving PC, whether that PC durably shows it?

It changes **nothing** that ships: no event or folder-record format, no
metadata path, no publication, no pull, no reader default, no rollout flag.
It publishes nothing automatically, opens no network connection and uses no
credential. Deliveries and receipts are plain values that the tests hand over
explicitly.

## Parts

| Part | File | Role |
|---|---|---|
| Inventory | `inventory.rs` | Immutable, bounded, canonical JSON; id = BLAKE3 of its bytes. Binds the pool scope (`pool_sync::scope`), the sender device and worker, the sorted named receiver devices, `from`/`to`, the v4 `MoveTag.operation`, every file member (source, departure, arrival), every v1 folder record the move wrote (tombstones under the source, adds under the destination, an emptied source parent kept explicitly) and the exact dependency ids (sources, destination heads, non-member folder parents). Built only from two durable loads of the sender's own workspace around one move; refuses untagged (legacy v1) moves. |
| Receiver gate | `receiver.rs` | `receive(root, pool, inventory_id, objects)`. Stateless between calls: every call starts from the namespace on disk. |
| Receipt | `receipt.rs` | Per receiving device: inventory id, scope, sender, receiver device, reloaded generation, expectation digest, `file_bodies_verified: false`. Ids and digests only. |
| Sender ledger | `sender.rs` | Current operation, bounded history, accepted receipts per named receiver; durable local JSON. |
| Tests | `tests.rs` | Deterministic, non-live, temp workspaces only. |
| Harness | `harness.rs` | Ignored end-to-end run over the real `FsCore::explorer_move`. |

## Receiver gate

Order of checks; any refusal or hold changes nothing on disk:

1. Bounds before parsing (object count, per-object `RECORD_BYTES_MAX`, total
   64 MiB) → `Refused(Bounds)`.
2. Index by (kind, id); an id delivered with two different byte strings →
   `Refused(Corrupt)`. Identical repeats are harmless.
3. Inventory missing → `Held(Inventory)`. Non-canonical bytes, unknown fields
   or id mismatch → `Refused(Corrupt)`; structural violation (unsorted or
   repeated members, member outside the tree, bad dependency list) →
   `Refused(Tampered)`.
4. Binding: other pool scope, receiver not named, or the sender itself →
   `Refused(Foreign)`.
5. Every delivered event/folder object is parsed and identity-checked
   (`Event::validate`, `folders::parse`) → `Refused(Corrupt)` on failure. An
   unlisted event carrying this operation's tag → `Refused(Tampered)`.
6. Each complete file pair must carry exactly the inventory's `MoveTag`
   (operation, member count, source, from, to), version 4, the bound device
   and worker; folder records must match device, path and presence →
   otherwise `Refused(Tampered)`. Missing members → `Held(Members)`.
7. The listed dependencies must equal what the members actually need
   (`Tampered` otherwise); dependencies this PC lacks → `Held(Dependencies)`.
   Each arrival must carry its source revision's content.
8. All members already known: `AlreadyApplied` if this PC durably shows the
   outcome, else `Refused(Stale)` (superseded or locally changed since).
9. One private candidate receives the **whole** bundle (one `ingest`, all
   folder records), then must be complete by the ordinary v4 rule
   (`move_lineage::complete`) and must show exactly the expected outcome with
   no conflict, pending change, leftover source file/folder or extra
   destination entry → otherwise `Conflict` (no transition, no guess).
10. **One** `Namespace::save` (one journal record or checkpoint), then
    `Namespace::load_existing`, re-check, and only then a receipt
    (`Applied`). A failed save returns `Err`: the result is uncertain, nothing
    was acknowledged, and the next call re-evaluates from disk.

## Sender view

`Ledger::status` keeps three things apart:

* `Local::{NotInSenderState, Unpublished{..}, Published}`: the sender's own
  workspace and its own publisher's acknowledgements. Never receiver evidence.
* Per named receiver `Remote::NotSeen` or `Remote::Durable { generation }`.

`Ledger::accept` refuses: oversized (`Bounds`), non-canonical or malformed
(`Corrupt`), `file_bodies_verified: true` (`Overclaim`), another scope, sender
or an unnamed device (`Foreign`), an unknown operation or a mismatching
expectation (`Wrong`), an earlier operation or an older receipt of the same
receiver (`Stale`). A repeated identical receipt is `Unchanged`. An operation
that became history can never become current again.

## What a receipt does and does not mean

It means: that device's namespace, after one save and a reload, showed every
member of this inventory at its destination and no source entry, with no
conflict touching the move. It does **not** mean that any file body, shard,
archive or provider object was read or verified, that other PCs see the same,
or that the receipt is authentic: receipts and inventories are
integrity-bound by content hashes only, are not signed, and anyone able to
write pool metadata could forge one. No secret is used or embedded; receipts
contain no path or pool name. `AlreadyApplied` attests the durable state
only: in a mixed deployment an ordinary pull may already have delivered
every member piecemeal, so a receipt never proves that the switch itself was
atomic on that PC.

## Why default old or mixed readers cannot give atomic visibility

* Readers older than `MOVE_EVENT_VERSION` reject v4 events and stop syncing
  the pool, which is why v4 grouping is gated per pool by
  `RPOOL_MOVE_LINEAGE_POOL`. With the flag unset (the default), Explorer and
  rename moves write v1 pairs; each half becomes visible as soon as it is
  pulled, so a reader can see a split tree.
* Current v6 readers hold an incomplete v4 file group
  (`move_lineage::effective`), but folder records live in a separate
  `folders` tree, are pulled and applied independently
  (`next.folder_records.extend(incoming_folders)` in `pool_sync`), and are not
  bound to the file group. `namespace/directory_move/tests/partial_arrival.rs`
  already shows that a fully delivered file operation alone is not atomic with
  its folders. Pre-folder clients never see empty folders at all.
* Publication is per object and in waves, events and folder records
  separately. There is no instant at which the pool contains "the bundle" as
  one object; an inventory is just one more object.
* The lab gate is opt-in and only in tests. Atomic visibility would require
  every reader of the pool to use such a gate, i.e. a coordinated protocol and
  rollout change, which this lab deliberately does not make.
* Even with the gate, atomicity is per receiving PC (one local journal
  record), never global: PCs switch at different times, which is exactly why
  receipts are per PC.

## Limits

* Lab bounds: 8192 files and 8192 folder records per inventory (the shipped
  `MAX_MOVE_MEMBERS` is 50 000), 32 named receivers, 64 history entries.
  Larger moves are refused whole, never split.
* The default tests stage the v4 group through the same `Namespace`
  primitives as the grouped branch of `FsCore::explorer_move`
  (`stage_move_event`, `relocate_folders`, `preserve_parent_directories`),
  because the real writer reads a process-wide flag that tests must not set.
  The real writer is exercised by the ignored harness, and by the default
  `bundle_lab_real_explorer_move_is_bundled_only_as_a_v4_group`, which only
  reads the flag (without it, it proves legacy moves are refused).
* `receive` and the ledger own their directories exclusively; they do not take
  the drive's `StateLock` and must never run beside a mounted drive. A real
  integration would need the drive lock, a generation stamp and write fencing
  like `explorer_move`.
* Receiver-local concurrent changes under the source or destination yield
  `Conflict` and stay unresolved; there is no automatic resolution.
* Unlisted folder records in a delivery are ignored; unlisted events with this
  operation's tag are refused.
* Receiver identities are named out of band (no device registry).

## Invocation

The separate ignored `mount::move_bundle_lab::scale::large_tree_missing_empty_folder_and_independent_receipts` case uses the same process-local rollout flag as the harness below. It creates 5,184 synthetic file references, 2,404 child directories (601 empty), two receivers and a separate receipt ledger. It withholds a single empty-folder record even after all file pairs have arrived, then tests duplicate replay and reverse delivery. It measures no cloud throughput and verifies no file bodies.

Focused default tests (no network, no credentials, temp dirs only):

```sh
cargo test --locked --bin rpool mount::move_bundle_lab::
```

Real `FsCore::explorer_move` with v4 groups; the flag is set only for this one
`cargo test` process, never by the test:

```sh
RPOOL_MOVE_LINEAGE_POOL=test cargo test --locked --bin rpool \
  mount::move_bundle_lab::harness::explorer_move_v4_group_bundle_end_to_end \
  -- --ignored --exact --nocapture
```

Optionally, the same flag turns the default real-writer test into its v4
branch:

```sh
RPOOL_MOVE_LINEAGE_POOL=test cargo test --locked --bin rpool \
  mount::move_bundle_lab::tests::bundle_lab_real_explorer_move_is_bundled_only_as_a_v4_group \
  -- --exact
```

Do not combine the flag with `--include-ignored` across the whole suite:
other ignored tests change that variable themselves.
