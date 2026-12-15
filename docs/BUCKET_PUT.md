# CLI put: qualifying bucket paths without authorizing overwrite

**Read-only qualification and exact-content reuse, not new bucket uploads.**
Request this isolated mode with `rpool put SOURCE --remote ALIAS: --bucket-reuse-only` and the matching archive ID/layout. It does not enable ordinary bucket creation. Without the flag `put` keeps its original behavior.
No new dependencies, daemon protocol changes, or manifest fields.

## Why a local rule, not a stat change

`write_file` checks every ancestor's `immutable-object-fence-v1.json` before
staging. Normal optional metadata accepts only initial typed `NotFound`.
`operations/stat` with a relative key can instead return `item: null`; the
ordinary daemon then retries with that path as the filesystem root, matching
`lsjson --stat`. S3 can report that synthetic root as a directory. A global
conversion to `NotFound` could unlock delete, shared-record creation or repair.
It would also leave fresh sessions skipping destination checks, and resume
could still treat a hash conflict as repairable loss.

Only the explicit `--bucket-reuse-only` writer opts in. It rejects mixed
recognized S3 and ordinary destinations before workers start. For an all-S3
selection `write_file` is locked to a terminal read-only branch, even for a
fresh session, native crypt, parity or `write_bytes` manifest replication.
A changed route cannot switch this writer back to ordinary uploads. The
normal plan, local journal and local manifest lifecycle still applies; an
existing journal entry can still be validated by the original resume logic.
Mount, strict backup, migration, shared metadata, general reads and delete
keep their original semantics. This is not a global S3 write prohibition.

## Supported evidence

- Direct configured crypt over an AWS general-purpose S3 bucket, standard
  base32 file and directory names with data encryption, portable components,
  no custom endpoint, wrappers or filtering overrides. See `binding` for
  the precise option allowlist. Unsupported recognized S3 routes are refused;
  unresolved named bases, inline remotes and routing overrides may now also
  fail earlier on CLI put. Other resolved backend types use the old path.
- Use the original crypt write gate, and `cryptdecode --reverse` for the
  stored key. Query the raw bucket root with a **nonempty relative key** via
  `rclone rc --loopback operations/stat`; never stat a key as an fs root.
  Cross-check a complete nonrecursive raw parent `operations/list` and, for
  a candidate file or absence, the raw child prefix. Commands use the same
  context, permits, cancellation, metering and 8 MiB cap as admin capture.
- Only explicit null + no exact parent entry + successful empty child array
  produces local `Missing`. An exact file requires agreeing path, name,
  file type and ciphertext size and no children. A matching listed directory
  blocks; conflicting evidence, duplicates, truncation, unexpected envelopes,
  missing/invalid fields, denial, failed probes (even exit 3/4) or any other
  uncertainty stop the operation. No stderr text is used to grant permission.
- Check every ancestor fence separately. Any fence object or prefix blocks.
  For an existing destination require a valid ciphertext length, matching
  source-range BLAKE3 and a fresh full crypt read with size and BLAKE3
  verification. Failure never becomes a rewrite. Exact manifest reuse
  requires matching serialized bytes, including `created_unix`.

## Why creation remains blocked

The RC replies are observations, not an authenticated pagination transcript,
an atomic namespace snapshot, proof of write permission or a lock. Assume a
stable trusted rclone/config and complete strongly consistent list semantics;
a provider hiding entries or a backend silently returning a partial success
cannot be ruled out by rclone JSON. A missing destination therefore returns
`Unsupported`, **not** `StorageError::NotFound`. `RcloneBackend` advertises
`conditional_create: Unsupported`; `write::unconditional` rejects no-replace,
and checking then running `rcat` or `copyto --ignore-existing` is not atomic.
Do not turn this branch into a fallthrough. A future create path needs a
pinned provider binding, authoritative exact-key and prefix permission checks,
coordination with concurrent namespace fences, an enforced atomic create-only
request on the final object (including multipart completion), durable dispatch
tracking, no SDK/daemon/worker mutation replays, and full verified crypt
readback. An ambiguous completion must be reconciled, never blindly resent.

## Integration checks (not run here)

Run the Rust `storage::rclone::bucket::tests` after registration. With an
isolated Rust fixture verify actual loopback envelopes, absence vs real prefix
and zero-length marker, key plus prefix, a denied HEAD or list, malformed and
oversized replies, hidden or late pages, changed route, changed same-size body,
and exact reuse on both crypt modes. Assert zero mutation commands on every
bucket outcome, including fresh and resumed shards and manifests; ordinary
non-bucket CLI, mixed-destination refusal and unaffected guards need regression
coverage. A version that returns a null list or an error for a missing prefix
is intentionally unsupported until independently qualified.
