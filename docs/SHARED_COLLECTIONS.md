# Shared collections and favorites

Need independent names and folder paths for the same original? Use [File links](FILE_LINKS.md). The two overlays are separate; no label is converted to a link automatically.

Open Files → Explorer, select a single published file, and open **Shared collections…**. Add a label as a tag, or choose **Favorite this revision** to use the cross-language `★` label. Multiple labels reference the same source without copying it. Filter the panel by label or path, or show only favorites. Use Refresh on another PC configured for the same pool, generation, crypt roots and access. This is an application view; no virtual link is added to Finder or Explorer.

A registration points to an exact published revision. Replacing a file, recreating it with the same bytes or migrating layouts does not retarget an old registration. A missing target is unresolved. Register the new revision explicitly. Removing a label does not remove the original or shorten or extend its retention. A favorite is neither a local cache pin nor a backup.

Entries are append-only encrypted records in a separate `collections-v1` namespace. A write does not count until all configured roots verify it. On a partial result, reload first; repair is explicit and only replicates identical verified records. Use the correct pool if the generation or layout changes. No automatic migration or garbage collection is performed here. When multiple local workspaces make the target ambiguous, the panel is suspended; existing writes are not silently retried. Preview can reconstruct an archive in protected temporary storage, unlike search, which uses listing metadata only.

See [Library search](LIBRARY_SEARCH.md) for filename, extension, stored-copy dates, duplicates and logical sizes.
