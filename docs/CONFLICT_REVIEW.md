# Reviewing offline edits after reconnecting

A drive listing is what this PC has observed. An offline PC, an editor with unsaved bytes, or a failed metadata read can hide newer work. Reconnect each PC and allow ordinary sync to finish. Do not clear the workspace, spool or cache to make a conflict disappear.

## Keep the edits without choosing a winner

1. **Drive → Pool sync** shows the last snapshot, even while a mount runs. Check the pool, common original, peer paths and full revision IDs. A worker name or a file size is not an identity. A deletion is a revision, not a zero-byte file.
2. In **Explorer → Versions**, open the original or a conflict copy. Review the concurrent changes. **Save all … edit copies locally…** exports the listed live edits by exact revision ID to a folder you choose. Use a private local folder outside the drive: these are readable file copies. The common original is not included. Save an additional historical version separately if needed.
3. Check **File-by-file results**. Each download is verified independently. Existing names are not overwritten; skipped, cancelled, unavailable and failed copies are **not** confirmed backups. The selection does not follow later changes to a path. The exporter cannot include unuploaded bytes; keep the originating workspace until publication is confirmed.
4. Stop here to leave the conflict open. Copying does not queue a resolution or change the drive, even if every copy succeeds. For edit versus delete, keep the edit copies and review the deletion separately with the other editor. No tombstone is exported, executed or turned into a file. Missing or ambiguous originals, structural collisions and move conflicts are not eligible for a canonical choice.

## Choose a canonical version only after review

For an eligible conflict, close affected files and wait for all edits to be acknowledged on the metadata replicas. Use **Use selected version as canonical…** on a writable native mount. Check the exact IDs, workers, sizes and aliases; save any copies you need separately. The same preview and apply operations are available from the existing command:

```sh
rpool drive resolve --pool <pool> "docs/report.txt" --take <full-edit-id>
rpool drive resolve --pool <pool> "docs/report.txt" --take <full-edit-id> --confirm <preview-token>
```

Preview uses the observed namespace, checks generation and retention records remotely and does not pull or publish. A known failed, partial or in-progress metadata observation is not an approval. Wait for normal sync and review again. An older client’s token, a remount, a changed choice, new file or folder records (including unrelated ones), or changed conflict evidence invalidate approval. A failed, interrupted or partial pull changes the mount's review epoch even if a later pull succeeds within the same second. An ordinary successful refresh with unchanged evidence does not by itself expire the review. Do not retry a stale confirmation automatically.

Apply performs the two strict peer reads and verifies **all** reviewed edit payloads, including unselected copies, before saving. This may download multiple archives. If any check fails, the mount does not choose another revision. An uncertain save or a missing reply requires checking the current state before retrying.

The new local revision has every reviewed head as a parent. The conflict aliases leave the visible listing. Version history is **not** a permanent backup: unselected data can become eligible for cleanup immediately. A local receipt with `publication_pending: true` is not a publication receipt or proof another PC has received the change. A late edit or another PC's simultaneous decision can create another conflict. Review the new set rather than reusing the old approval.
