# Send a scheduled backup from a frozen copy

**Local frozen copies are available in macOS and Linux downloads. Remote transfer and recovery require developer builds.** A scheduled save is local. RPool does not send an active scheduled repository, automatically start another job, or silently fall back to a different transport. This workflow copies an **entire encrypted restic repository**, including previous snapshots, unreferenced packs and encrypted key records. The selected snapshot is a required recovery point, not a filter. Review the whole repository's scope and allow room for another full copy. Use a dedicated, independently recoverable test repository until the route and recovery environment have been qualified.

## Before you start

- `restic-scheduled` includes the [local executor](RESTIC_SCHEDULE.md) and [readers](RESTIC_READINESS.md). Remote planning and transfer additionally require `strict-sftp-candidate`. None is a default feature. The assistant can read schedule status and alerts; it cannot issue a freeze approval, start a save, send a repository or use a recovery key.
- Use the enrolled profile, exact local repository spelling, original source and pinned tools. Finish any active capture and stop foreground `watch` **only when idle**. It keeps the schedule owner lock. Do not force another process out of its lock. Use one writer. Do not change the enrollment, repository, tool or password file while copying.
- Choose a **new**, unused bundle name below a trusted, private local directory. Keep it separate from the live repository's parent tree, original source, RPool configuration, any job journal and any other bundle. No links or mounted, synchronized or shared directories. On macOS, staging must be on the same volume as the protected temporary directory.

## 1. Select a completed save

Check the local schedule and independently list the saved snapshots with the existing trusted local restic inspection command. Use the last reconciled `journal.last_saved_slot` (Unix seconds) and the exact full snapshot ID captured from that save. Do not infer it from an arbitrary `latest` entry. The source must be ready, the expected slot must also be the last attempt, and the original clock, boot and policy bindings must still hold.

```text
rpool protection schedule --repo LIVE status
rpool protection restic --repo LIVE --executable BIN --sha256 HEX --password-file FILE --confirm-idle snapshots
```

A successful new save leaves a create-only, local per-slot commitment before the ready checkpoint. It binds the scheduled slot, snapshot, repository generation and owner without saving the clear snapshot ID in the journal. The old checkpoint format remains readable. A slot without evidence is not exportable: wait for a new authorized save, do not invent a witness or edit the journal. A missed or failed slot is never converted into a successful save.

## 2. Review, then create a local bundle

In the Protection center, use the frozen-copy card, or issue these two separate operator requests. Each command below is a template; never paste approval values, paths or IDs into chats or support logs. Local process lists and shell history can expose arguments.

```text
rpool protection schedule --repo LIVE freeze-preview --expect-slot SLOT --snapshot ID --to NEW
rpool protection schedule --repo LIVE freeze --expect-slot SLOT --snapshot ID --to NEW --confirm APPROVAL
```

Preview verifies the encrypted inventory and reads all packs. It reports counts and a short-lived approval, not a remote receipt. Confirm the same input, destination, complete repository and snapshot within 15 minutes. A local claim consumes the approval before staging. A fresh generation or another destination needs a new review. The installation refuses replacement. If the reply is missing or creation is interrupted, preserve both the requested destination and any `rpool-incomplete-*` directory and inspect before taking further action.

Preview and confirmation each check [local capacity](RESTIC_OPERATIONS.md#local-space-checks) before issuing or consuming approval. The protected temporary volume requirement on macOS is checked before staging. Availability changes are not part of the approval or marker. While copying, RPool rechecks the remaining payload and entry allowance at least every 64 MiB or 256 entries, including within a single large file, preserving the original headroom. If this check fails after the claim, the approval is already consumed. Preserve any incomplete folder; never merge or resume it. A new copy requires a fresh preview and an unused destination.

The resulting bundle contains `NEW/rpool-frozen-repo-v1` and its private sibling `NEW/frozen.json`. Files are copied without sharing live file identities. Treat the result as immutable. RPool checks the sealed content and location; this is not hardware write protection or protection from a hostile same-account process. Do not edit, move, rename, re-enroll, remove the marker or mix other files into the bundle.

## 3. Authorize transfer separately

Use **only** `NEW/rpool-frozen-repo-v1` as the `--repo` for the [existing fixed transfer workflow](RESTIC_OPERATIONS.md). Select the same full snapshot ID for `pool-plan`, inspect its scope, retain the independent ticket and explicitly approve `pool-send`. Use the exact same selection and `pool-resume` for reconciliation after an interrupted dispatch. Never restart a send because its result is unknown. Do not include the local marker or the live job journal in the transfer.

The sender needs the original profile and protected schedule journal. The repository itself may already contain a later successful save: the frozen selection is still checked against its own per-slot evidence and full inventory. The owner lock is held while transferring or rechecking; a competing scheduler must not run. Do not run a second owner or a parallel writer to work around this. A send interrupted after commitment must be reconciled by readback, not by repeating the final write.

## 4. Rehearse recovery

Keep the confirmed archive and ticket, independently selected restic snapshot, and [recovery record and key](RESTIC_RECOVERY.md) separately. Provision the destination's own pool access, pinned routes, tool and repository credential. Authenticate the selection, recover the encrypted repository to a new path, check its contents and only then confirm restoration of the exact snapshot into a different new folder. Compare bytes and the full tree to an independent reference. Neither the freeze reply nor an authenticated record proves a successful restore.
