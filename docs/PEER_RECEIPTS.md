# Signed receipt for one folder

Use **Monitoring → peer receipt** on two trusted computers, or the `peer` commands. This is a manual, local check, not a background listener or a new pool format. No RPool account service is involved. There is no automatic trust discovery. A mount's existing `peer_receipt: unknown` continues to mean that the live uploader did not see an acknowledgement.

## What it proves

One independently identified signing key attested to the same **stopped workspace metadata** for a specific folder in response to a fresh challenge. The check includes exact file revisions, their recorded sizes and digests, and subfolders including empty ones. Optionally require that an old location and its descendants are absent. The active pool name, expanded replica roots, epoch and exact logical spelling must agree. Independent workspaces have different device identities. Generations are local, not comparable counters between PCs.

This does not verify file bodies, current provider availability, absence of other offline edits, hardware identity, a simultaneous switch, or an atomic global move. A signature is only as reliable as the peer, the local workspace, the protection of its device key and the independent key comparison. The messages are signed, **not encrypted**; exchange them privately. A repeated verification of the same pair of messages is the same historical observation, not a new check.

## Operator sequence

1. Let uploads and publication finish, refresh the receiving PC and stop both relevant workspaces normally. Use two independently initialized workspaces, not a clone. Do not remove lock files, reset a journal or force-close a pending writer. When the workspaces are not clean or the metadata cannot be established, treat receipt as unknown.
2. On each PC create a different key at a **new** local path in an existing private directory. Do not put keys inside any pool, synced folder or exported profile. Keep the file private, use encrypted storage and exchange only the public key over an independent trusted channel. Do not trust a key supplied by a message, copied workspace or account label. A read-back error after creation can leave a file: check that exact path with `peer public` before deciding what to do.
3. On A select the other computer's public key, **A's own** private key file and stopped workspace, plus the exact logical folder. For a move, also select the old location to check for absence. Generate an offer and keep the original. Give the offer to B. It expires after one hour; both clocks must be accurate (up to two minutes of skew for the receiving observation).
4. On B enter A's independently checked public key, **B's own** key and stopped workspace, and the identical logical selection. Use the original offer to confirm the local observation. Return only the response message. Neither incoming token chooses a path or starts synchronization.
5. On A verify with A's original offer and B's response. A re-reads the same local workspace and generation. A mismatch, expired challenge, different key, changed evidence, same workspace identity or a failed read is not success. Do not replay a move to make the check pass. If needed, review sync and start a **new** exchange.

## CLI

Examples use placeholders, not real paths. Use a private terminal. `KEY` is a file path, not the private key contents. `OTHER` is the full 64-character lowercase hexadecimal public key of the opposite computer. Use `--absent OLD` on all three observation calls or omit it on all three. `OFFER_LINE` and `TWO_LINES` below are operator-prepared local inputs containing only the `message` value(s), no JSON quotes: offer first, then response. Read through standard input to avoid storing tokens in command history.

```text
rpool peer create --key-file KEY --confirm
rpool peer public --key-file KEY
rpool peer offer --key-file KEY --workspace WORKSPACE --pool POOL --folder NEW --absent OLD --peer-key OTHER --confirm
rpool peer acknowledge --key-file KEY --workspace WORKSPACE --pool POOL --folder NEW --absent OLD --peer-key OTHER --confirm < OFFER_LINE
rpool peer verify --key-file KEY --workspace WORKSPACE --pool POOL --folder NEW --absent OLD --peer-key OTHER < TWO_LINES
```

Only a successful final `verify` reports `signed_metadata_receipt_verified: true`. The observation time is from the responding computer, not a network timestamp. Verification never grants permission to delete a source, release a backup, provision a device, or run cleanup. No roster is inferred or shared: to retire a key stop accepting that pin, replace the device key under a new name and compare the replacement separately for future exchanges. Existing signatures and prior data cannot be revoked retroactively.

## Matched cloud folder: a separate read-only view

The receiving operator can compare a signed offer with a fresh metadata-only
read before a stopped local workspace is synchronized. Select the same pool
and exact logical folder in **Explorer**, specify the independently checked
sender key and local receiver key file, paste the offer and explicitly allow
metadata access for this request. The equivalent CLI reads a single offer
line from standard input:

```text
rpool peer view --pool POOL --folder NEW --absent OLD --key-file KEY --peer-key OTHER --allow-metadata < OFFER_LINE
```

`--details` adds private paths and logical sizes. Rows for directories have
no size. Only an exact match is eligible for display. The view is a single
observation from one generation; mixed, partial or ambiguous results must not
be treated as a completed move. A missing file, mismatched revision, missing
empty folder, still-visible old name or expired offer is not success. The
preview never imports events into a workspace, changes the normal Explorer
cache, authorizes file reads or writes, or creates a signed receiver receipt.

The older manual exchange uses **no** online metadata read; only this
separate, consent-gated view requests one. Keep pending work safe and use
normal sync to update an actual workspace. The stopped-workspace check is
still required for a paired receipt. Neither this view nor the receipt
makes ordinary mounts or mixed clients switch simultaneously.
