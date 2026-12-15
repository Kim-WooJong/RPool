# Search Explorer and Uploaded archives

Open **Search tips** beside either search box. Type a phrase, filters, or both.
For example, `Summer trip ext:jpg min:1MiB from:2025-01-01` finds JPEGs of
at least 1 MiB saved on or after that UTC date. `Summer trip` is one
case-insensitive substring, not two independent keywords. Internal spaces
are significant. Leading and trailing whitespace is ignored.

| Condition | Meaning |
| --- | --- |
| `name:report` or `name:"Field notes"` | Substring of the file name only. Quote a phrase containing spaces. |
| `ext:pdf` or `ext:.PDF` | Exact last extension, ignoring case. `a.tar.gz` has extension `gz`; `.env` has none. |
| `min:1024 max:5MiB` | Inclusive logical file sizes. Use whole bytes or append `B`, `KiB`, `MiB`, `GiB` or `TiB` without a space. |
| `from:2024-02-29 to:2024-03-01` | Inclusive UTC calendar days (`YYYY-MM-DD`, 1970 onward) of **stored copy creation**, from the manifest. Not the source file's modification date, index time, or last move. Pack members share the pack creation date. |
| `dup:yes` | Explorer only. Show all members of duplicate groups within the other results. |

Conditions are combined with AND. Use each at most once. Either bound can be
omitted. Invalid recognized conditions, overflow and reversed ranges return
no rows and show a warning. Other prefixes such as `cloud:` remain plain text.

## Where the search looks

- **Explorer** searches the direct children of the open folder. **Search all
  folders** expands a nonempty query to the selected pool's entire listed
  drive, not just the current subtree. Clearing the search restores the folder
  view. Plain text matches file and folder names, not parent paths. Explicit
  filters return files only. Back/Forward preserves the query and scope.
- **Uploaded archives** searches the local inventory, within the selected
  pool and coding filters. Plain text also matches archive IDs, manifest
  locations, pool labels and remotes. Explicit conditions refer to the
  original file and its stored archive, not the local index entry's age.
- The trash has its own existing text search. Search does not fetch file
  contents, change the listing source, or make a cached listing current.

## Check duplicates and logical size

Click **Find duplicates** to add `dup:yes`. For copies across folders, check
**Search all folders**. A group needs at least two distinct listed paths
remaining **after** all other filters. Select a result and open **Paths with
the same content** to see its group. Remove `dup:yes` to keep the rest of
the search, or use **Clear**.

Grouping uses the complete per-file BLAKE3 `content.hash` and `content.size`,
never the pack's manifest root, archive ID, name or size alone. Explorer date
and duplicate filters exclude pending changes, conflicts and entries without
confirmed visible content matching the displayed size. Results reflect the
listed metadata; they are not a new verification of stored bytes.

The Explorer search footer sums matching file sizes **once per path**.
Matching folders contribute no recursive totals. Duplicate groups include
all copies, not just extra copies. The toolbar still describes the whole
drive. Archive totals count the visible original files. These are logical
sizes, **not reclaimable disk space**: shared storage, packs, parity and
version retention may change actual usage. Search never deletes files.
