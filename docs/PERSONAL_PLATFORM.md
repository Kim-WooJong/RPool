# A personal data platform: what is still missing

Development plan, not a release declaration. Baseline: [v2.28.0](https://github.com/Kim-WooJong/RPool/releases/tag/v2.28.0). The goal is one encrypted, recoverable namespace across accounts, NAS and disks, without a required central server. A usable system must answer four questions: **where is my latest file, who has received it, what loss can I survive, and can I actually restore it?**

## What to build on

- [Drive and Explorer](MOUNT.md): mounted and application-only access, a local spool, versions, trash, selected conflict resolution and peer metadata. Local acceptance, remote publication and another device's receipt are separate events. The macFUSE restriction is not a ban on macOS access: explicitly selected NFS and the unmounted app workspace are distinct paths.
- [Backup](PC_FOLDER_BACKUP.md), [audit](BACKUP_AUDIT.md) and [drill](RECOVERY_DRILL.md): file-level incremental snapshots, exact-ID restore, verification and retention preview already exist. The strict SFTP writer, its journal and [scheduled writes](BACKUP_CYCLE.md) are not enabled in this release. [Session maintenance](SESSION_MAINTENANCE.md) is not a persistent backup service.
- [Portable credentials](CRYPT_SECRET_PORTABILITY.md), [failure scenarios](FAILURE_SCENARIOS.md), [protection](PROTECTION.md) and [disk changes](DISK_CHANGE.md) are foundations for recovery. Checksums, parity and a capacity forecast do not replace an independent backup.
- [Offline copies](OFFLINE.md) are plaintext. [Shared collections](SHARED_COLLECTIONS.md) refer to published revisions; they do not extend the lifetime of file contents. Neither is a retention policy.

## Priorities and evidence for completion

### P0 — trust and recovery, before unattended writes

1. **A safe publication primitive reusable by backups and imports.** Keep local capture, target publication and independent read-back as separate receipts. Bind the source generation, destination identity, exact object ID and expected hash before dispatch. Only complete, verified bytes may reach a previously unused final name. A timeout is unknown, never permission to retry a write. Require conditional create/no-replace from the actual backend or a separately designed, compatible immutable-generation protocol. Neither a prior existence check, ordinary rename nor an empty queue supplies this guarantee. A route that cannot satisfy it stays unsupported; do not omit a provider. **Gate:** interrupt before, during and after a write, lose the acknowledgement, race two publishers, reconnect and repeat. No partial final objects, changed sentinels, duplicate accepted snapshots or retransmission of verified objects. Compare restored contents on a fresh client. Test a real approved disposable path per supported destination class before promotion.

2. **Recovery readiness and a clean-device wizard.** Extend export/import and drills, rather than building a separate vault. Track non-secret evidence for the last verified recovery kit, independent key custody and actual last restore. The kit alone does not supply provider access, device secrets or a restic password. Never send these to an analytics service or keep the only copy in the protected pool. **Gate:** on a clean profile with no old cache, recover a named revision and a dated backup using separately held recovery material. Repeat with a destination offline within the declared loss budget, then beyond the budget. Missing keys or insufficient redundancy must be reported, not hidden by cached bytes. Verify hashes, tree inventory and required application-level consistency.

3. **Per-device receipt and reconciliation.** Add identifiers for a paired device, pool generation, exact observed revision and the last successful reconciliation. Distinguish metadata receipt from content verification; stale or offline is unknown. Consent and device retirement need explicit scope, without a central identity service. **Gate:** two physical clients, offline edits, reconnect, concurrent same-name writes, delete vs edit and restore. Show both revisions until resolution; recovery copies and receiver evidence must survive a restart. No client can report another as current merely because its upload queue is empty.

### P1 — daily operations, after the relevant P0 gates

4. **Durable jobs with operating-system scheduling and failure alerts.** Opt-in only, disarmed on import or identity change. Choose one schedule owner. Use an execution lease, stable period ID, missed-window policy and disk/network budgets; reconcile unknown results before any retry. Keep native and restic jobs and receipts distinct. **Gate:** after sleep, network outage, reboot, duplicate triggers and a closed GUI, each period ends with at most one accepted generation or an explicit unresolved/failed state. Show the last independent verification and notify on missed protection, not just nonzero exits.

5. **Version protection, capacity and accidental-deletion containment.** Extend anomaly detection to sudden mass rewrites, rapid deletions and unexpected account loss. Pause propagation/cleanup for review, support a read-only timeline, and distinguish client-side guards from true provider-enforced immutability. Do not equate retention preview with reclaimable bytes. Restic and RPool have different reference graphs; no blanket mirror deletion or cross-engine prune. **Gate:** simulate a mass rewrite and a concurrent offline client. Demonstrate an independently recoverable earlier version, interruption-safe cleanup and zero loss of still-referenced contents. Any destructive operation requires a separate, explicit approval.

6. **Encrypted local availability and useful conflict resolution.** Add an opt-in encrypted offline cache with lock/expiry semantics and a clear distinction between pinned versions, temporary plaintext exports and active working copies. Provide side-by-side conflict comparison, save-both and recovery of old revisions without a destructive merge. **Gate:** disconnect, restart, lock, unlock and verify the pinned digest; reconnect with competing edits without silently choosing a winner. Report what plaintext remains and what cannot be securely erased.

### P2 — reach and organization, after recovery is reliable

7. **Cross-source discovery and migration.** Build on search, labels and the disk-change wizard: provenance, original location, verified duplicates, capacity, transfer estimates and reversible migration plans. A classification is not ownership or a second copy. **Gate:** moving one source or removing a label does not delete its originals; a rebuilt index recovers the same results from authoritative metadata.

8. **Additional devices and limited sharing.** Start with a paired read-only mobile client or offline export, not a public HTTP endpoint. Define an explicit threat model, device removal, limited capabilities, expiration, and the fact that downloaded plaintext cannot be revoked. **Gate:** a second device can verify an allowed object but cannot enumerate others; lost-device access can be stopped for future objects without disabling the owner's recovery path.

## External references and what they do not guarantee

- [Syncthing per-device completion](https://docs.syncthing.net/rest/db-completion-get.html) distinguishes device/folder and unknown remote state. A percentage is not a cryptographic receipt. Its [versioning model](https://docs.syncthing.net/users/versioning.html) also shows why identifying *which side* changed a file matters.
- [Amazon S3 Object Lock](https://docs.aws.amazon.com/AmazonS3/latest/userguide/object-lock.html) is a provider-side WORM feature for object versions. A client-side policy cannot promise equivalent protection on arbitrary NAS or SFTP accounts.
- [Restic repository format](https://restic.readthedocs.io/en/v0.20.0/100_references.html) and [restore](https://restic.readthedocs.io/en/v0.20.0/050_restore.html): multiple snapshots can share packs. A valid index and a successful restore are different evidence.

The [local restic integration](RESTIC.md) is the first inspection step, not an automatic writer. Next: validate a disposable two-generation restore, then add explicit local capture with an authenticated receipt and build the safe publication path before enabling unattended pool delivery.
