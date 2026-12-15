# Explorer: prepare a verified offline version

Select one file or folder. The card separates the visible publication state from the status of a private offline pin. A cached listing, ambiguous active workspaces, pending edits, a conflicting revision or an unresolved generation cannot establish a pin. If the pool is still mounted, finish synchronization, unmount normally and refresh the published list first.

1. Choose **Keep offline…**. Select the stopped workspace and an existing private store, or choose the parent for a new `RPool-Offline` directory. Avoid shared or synchronized folders.
2. **Check local availability** runs a local status query. The panel compares the pool and roots fingerprint, generation, every event ID, size and explicit folder head with the selected subtree, including filtered items. One mismatched member invalidates the selection. The review expires after five minutes.
3. Review the missing bytes and extra space. Explicitly accept storage of plaintext names and bytes. If remote data is needed, allow that download separately. Estimated network payload is not a traffic cap. Approval is one-shot; a new selection needs a new review.
4. Verify the completed store. To display its names and contents, confirm separately and open **Browse read-only**. Close the standalone viewer before editing connection settings. The window supports text and hex; it is not an editable OS volume.

Leaving the page invalidates unconsumed permission. Already started operations may finish. The same workspace is locked and the version rechecked by the offline command. A failed check does not authorize retrying an uncertain write. Keep the previous store. If the cloud listing is no longer available or you need a previous stored ID, see [offline list and browse](OFFLINE.md).

The GUI uses the in-memory `pool::browse::browse_observed` callback. The `scope` value in `offline status` is a digest of the pool, epoch and expanded root set, not a pathname. It does not certify current cloud health. No cloud or namespace format changes are required.
