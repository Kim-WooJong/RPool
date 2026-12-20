# Manual restic operations and mount-free repository replication

**Local operations are included on macOS and Linux. Remote replication is for development builds only.** The bridge uses an external, trusted **restic 0.20.0**, not a backend plugin, a bundled restic binary or an upgrade of a mounted mirror. Local restic handles chunking and encryption. RPool can separately protect an entire stable repository generation without a mount. No `restic init`, credential storage, installation, automatic delivery or retention changes. See [R5 dedicated local scheduler](RESTIC_SCHEDULE.md) and [R6 authenticated recovery](RESTIC_RECOVERY.md).

## Capabilities and trust boundaries

- Windows downloads and default Cargo builds: [local inspection](RESTIC.md). It does not accept new write actions even if a hidden command is typed manually.
- `restic-operations` on macOS or Linux: local capture and file restoration. Windows writes remain disabled: one-filesystem, graceful interruption and restored ACL behavior need separate qualification.
- Both `restic-operations` and `strict-sftp-candidate` on macOS or Linux: developer-only pool planning, sending, reconciling and recovery. This deliberately enables the existing strict experimental code paths. It is not the ordinary rclone writer. Every configured destination must have a protected fixed crypt-over-SFTP mapping; read the [strict route and placement requirements](PC_FOLDER_BACKUP.md#explicit-sftp-support-developer-builds-only). No implicit endpoint, fallback, reduced replication or NFS/WinFsp/macFUSE path. Both ends must already have appropriate pool, crypt and independently authenticated access. Qualify disposable paths separately before real use.
- Use a dedicated, frozen, physical local repository, not a network disk, a synchronized placeholder or a copy inside RPool state or a system temporary root. The executable, password file and route document must stay separate. Choose trusted, protected directories and private single-link credentials. Explicitly suspend concurrent activity, including maintenance and writes through other applications or devices. The advisory config-file lock is local to cooperating callers; it cannot freeze an external writer. No OS-wide point-in-time snapshot or hostile same-account process protection is promised.
- Regular files and real directories only. No links, devices, junctions, nested volumes, live application stores, path collisions or unsuitable names. Prepare sensitive application state with its own backup tooling first. Do not expect a running database to be captured atomically. Archive a consistent staged export, not the active application directory. Restore an application export with its corresponding tool in a separate environment before considering activation.

## Local space checks

These checks are for local storage, not remote quota estimates. They use the space available to the current user on an opened local directory. A measurement is **not a reservation**. If the measurement is invalid, arithmetic overflows or the operation does not fit, the writer does not assume success. No operation deletes files, prunes snapshots or changes transport to recover space.

- **Save:** start with the larger of the dry run's `data_added` and `data_added_packed`. These are different estimates of the same addition; don't add them together or use the entire source size. Even an unchanged source needs room for metadata. A manual confirmation runs a fresh dry run under the lock. A scheduled save uses its own fresh preview. Capacity is checked before the source rescan and again before dispatch. Allow enough time for revalidation within the original approval lifetime.
- **Frozen copy:** use the complete verified repository, including earlier snapshots, not just the last increment. See [copy admission and interruptions](RESTIC_HANDOFF.md#2-review-then-create-a-local-bundle).
- **Recover repository:** check the selected archive's authenticated inventory against the destination, allowing extra space for the largest blob in temporary staging. On macOS, protected staging and the destination must use the same volume. The inventory is obtained by remote reads before creating the recovery directory.
- **Restore files:** use the uncompressed sizes from the exact selected snapshot. An encrypted repository already on disk still consumes space. Having room for it does not imply that the files will fit.

For each payload, allow 5% headroom rounded up, with a minimum of 64 MiB and a maximum of 1 GiB. For full trees, allow an additional allocation unit (at least 4 KiB) for each file or directory. Recovery staging adds one unit and its own headroom for the largest file. Requirements are combined when the destination and staging share a device or may share a local filesystem pool; otherwise each is checked separately. These are admission thresholds, not upper bounds on actual usage or assurances of available inodes. Concurrent writers, pooled volumes, quotas, filesystem metadata, scratch data and delayed allocation can still cause a failure. Keep any incomplete stage and investigate; do not assume a failed confirmation meant no write. Existing file-count, output, approval-age and process-time limits still apply to large jobs.

## R2 — a local recovery point

In **Health → Protection center → Restic operations**, explicitly enable the session-only card. Select and verify the executable, enter an independently established SHA-256, and select the idle local repository and private password file. The password is a line on the child's stdin. The external command does not receive that file's path or password through argv or the environment. A CLI invocation can expose the paths you supply to RPool itself in a local process listing.

1. **Preview** one source folder. The writer-enabled build additionally hashes its supported tree before and after the simulation. The preview's approval binds the spelling of the source, input file identities, repository generation, binary digest and exact tree. Review the counts, then separately confirm **Create backup**. CLI approvals expire after 30 minutes; neither an ID from a dry run nor a local timestamp is a receipt.
2. The actual `backup --one-file-system` retains restic locking. A bounded output stream and a successful exit are required. RPool requires one fresh, full ID, checks the exact snapshot's metadata and listed path/type/size tree against the selected source, observes pre-existing repository objects and checks the source content inventory again. `Saved` is not a byte-verified restore and does not authorize a pool upload. A changed source, warnings, exit 3 or a lost result may leave a partial or complete snapshot. Stop, list and inspect before taking another action. Never automatically retry or unlock.
3. **Restore files** requires an exact full ID and a new destination. `ls` is checked first. Non-portable, special, ambiguous and symlink entries are refused. Restic restores into a fresh private `rpool-incomplete-*` sibling with `--verify --overwrite never`. The process must exit successfully after the summary, with no skipped/deleted files. The restored layout is compared with the expected one, then a non-replacing same-parent rename publishes the new directory. No fallback to overwrite. Preserve partial output on failure. This does not promise ACL, owner, timestamp, extended-attribute or application-consistency equivalence.

CLI syntax, not an instruction to operate on a live repository:

```text
rpool protection restic --executable BIN --sha256 HEX --password-file FILE --repo REPO --confirm-idle ACTION

preview --source SOURCE
backup --source SOURCE --confirm APPROVAL
restore --snapshot RESTIC_ID --to NEW_FOLDER --confirm-restore
```

## R3 — a reusable approval and reconciliation boundary

The generic `backup::transfer` facade takes a full ordinary-file inventory, a designated recovery binding and a strict `Endpoint`. The planner reads the previous catalog and revalidates eligible identical blobs. It uses a dedicated configuration-derived job namespace and a separate protected `transfer-runs-v1` journal. The ticket binds the local source and policy, exact RPool index ID, serialized index digest, inventory, pool and required restic ID. **Keep the ticket and chosen restic ID independently before sending.** Its checksum detects errors; it is not a signature. An attacker who can replace the trusted copy can defeat that assurance. No master secret is included.

- Plan may read remote data and persists a local plan; it is not publication. Replanning an unfinished run cannot replace it with a different source or generation. Discarding a GUI preview is not deletion of a protected journal.
- Initial send and explicit resume are different operations. Save the dispatch state before the first attempted mutation. Freeze each physical layout before uploading its shards. Reuse the same ID and verify existing receipts. Staged encrypted bytes are verified and installed only using the strict no-replace primitive. An ambiguous dispatch is reconciled by reading the same object; unresolved state stops without blindly sending it again. Resume is at verified object boundaries, not arbitrary byte offsets. Preserve the original generation, routes and journal on the original publisher PC.
- Publish the complete index last. Read the exact index and every unique payload through the restoration path before accepting delivery, including when revisiting a completed journal. This is not an atomic multi-provider transaction, proof that every parity copy is healthy, a service uptime guarantee or evidence of receipt on another PC. Never migrate these developer archives with older clients or minimal-transfer workflows.

## R4 — transfer and recover without mounting

Never send directly from an enrolled job. For a scheduled generation first [freeze a private copy](RESTIC_HANDOFF.md), then use its `rpool-frozen-repo-v1` subdirectory as the transfer source. The operator must approve the transfer separately. A damaged or missing proof, different snapshot or changed copy blocks the handoff.

**This transfers the entire encrypted repository**, including earlier snapshots, data packs, unreferenced objects in the standard layout, indexes and encrypted key records. The selected restic ID is a required point, not a filter or a statement that its source was complete. Only use a dedicated repository containing material authorized for this destination. Other root files, lock entries, arbitrary sidecars and misplaced packs block admission. The caller must preserve the exact local generation across plan, send and resume. New snapshots made in that same copy will invalidate the original plan.

Choose the saved pool, the protected routing file and the full restic ID. Approve the online plan. Retain the ticket separately, review the counts and approve send. To reconcile, supply the original ticket explicitly. For recovery on another clean profile, provide the original ticket, pool, trusted connection data, required ID, private password file and a *new* local repository path. Recovery does not require the original publisher journal. It checks the exact index and inventory before reconstructing a separate repository. It then checks the full restored repository, including restic's full pack read, and the requested ID before non-replacing installation. A separate R2 operation restores plaintext files. macOS pool recovery requires the same volume as the protected system temporary directory.

Use the same command prefix as in R2, replacing ACTION with one of the following. `--repo` is a new, unused local destination for `pool-recover` only:

```text
pool-plan    --pool POOL --sftp-routes ROUTES --snapshot RESTIC_ID
pool-send    --pool POOL --sftp-routes ROUTES --snapshot RESTIC_ID --ticket TICKET
pool-resume  --pool POOL --sftp-routes ROUTES --snapshot RESTIC_ID --ticket TICKET
pool-recover --pool POOL --sftp-routes ROUTES --snapshot RESTIC_ID --ticket TICKET --confirm-recover
```

This is an encrypted **RPool archive** representation, not a browseable `Backups/...` folder. It does not silently adopt old mirrored data. The first transfer can cost a whole repository. Full scans, previously retained object verification and post-transfer reads can be expensive. The native index limit is 16 MiB. Cancellation is cooperative between storage operations and cannot revoke a mutation already sent. A forced shutdown can leave locks, staging files and ambiguous dispatch records. Do not prune, delete, activate a scheduler or assume failed output means no data was stored.

## Resolving an unused plan

A local capture checks protected transfer journals in the same profile under the repository lock. A pending transfer blocks a new generation. If a plan was **never dispatched**, the original publisher can deliberately retire it using `rpool protection retire-plan --repo REPO --pool POOL --ticket TICKET --confirm-retire`. This records a separate marker, not a successful delivery. Existing objects, plan state and old generations are not removed. The old plan cannot be sent; a new plan needs independent approval. A dispatched, uncertain, completed, mismatched or corrupt plan is not eligible. Reconcile the original ticket instead. Do not point a different profile at the same manual repository: it cannot discover journals in other profiles. Enrolled scheduler parents are reserved against manual captures and transfer planning, including from other profiles.

## Qualification still required

Use only disposable test material. Verify two real restic generations and both restored trees; partial source, changed inputs, lock, timeout and collision refusals. Exercise loss before/after dispatch, delayed acknowledgement, in-progress and completed journal reconciliation, remote corruption, lost pointer and cross-host recovery with a protected ticket. Verify default-build refusal, Windows boundaries, real-host behavior and resource budgets before promotion. [Next platform work](PERSONAL_PLATFORM.md).
