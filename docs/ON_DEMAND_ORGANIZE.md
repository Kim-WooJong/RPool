# Organize a folder without moving files

Available since **2.29.0**. Choose one folder in **Files → Explorer → Organize this folder…**. A review proposes [shared collection](SHARED_COLLECTIONS.md) labels for exact published revisions. No boxes are selected initially. Check the proposed names and labels, select only the wanted rows, then confirm. Change the folder, inputs or plan and review again. Ordinary metadata review does not inspect file bodies, extract archives, move or delete files, run a watcher or send names to an AI service.

## Choosing a rule

- **Type** (default): common extensions map to stable labels for documents, slides, data, images, video, audio, archives or source code. Unknown types are held. A PDF is not automatically a research paper.
- **Project**: use `[Orion] notes.md` or the first subfolder below the selected folder with recursion explicitly enabled. `Orion/notes.md` suggests `프로젝트 Orion`; `Orion/[Nova] notes.md` is held. Review shared labels for sensitive names.
- **Year**: one distinct four-digit year from 1900 to 2099 in the name or included subfolders, not an inferred modification date. `2024/notes-2024.md` suggests `연도 2024`. Conflicting years, missing years and longer numbers such as `20240131` are held.
- **Custom**: filter by literal name substring and/or last extension, then specify a label. Filters are combined with AND. Labels apply to exact published revisions, not future replacements. Removing a label does not remove the original.

## Review without granting an action

In **Files → Explorer → Organize this folder…**, choose one label rule and
request a preview. The proposed change is still **one** shared label per
selected file revision. The other columns explain possible classifications;
they do not propose extra writes. Existing labels are counted, not renamed.
Nothing is selected automatically. A later approval is a separate action.

```sh
rpool organize review --pool POOL --folder Inbox --recursive --by project
rpool organize review --pool POOL --folder Inbox --recursive --by project --details
```

The operator-only command returns `rpool.organize.review.v1`. Without
`--details` it returns totals and flags, not names or values. `with_type`,
`with_project` and `with_year` overlap: a row can have multiple signals.
`--details` is private. It adds paths, row numbers, inferred type, project
and year, proposed label, before/if-added label counts and duplicate groups.
No approval ID, content hash, revision or old label name is printed. No
assistant command is added. To actually label files, start a fresh plan and
review its rows; never transfer row numbers from a previous review.

Example: with `--recursive --by project`, `Inbox/Orion/report-2025.pdf`
can have type `문서`, project `프로젝트 Orion` and year `연도 2025`.
Only `프로젝트 Orion` is proposed. A second file with the same published
file digest and size can appear in the same group even under another name.
This is a stored-metadata comparison, not a byte-for-byte re-read. No
preferred original, deletion, reclaimable storage or backup is inferred.

Counts and groups explain the **displayed proposals**, not the entire pool.
`duplicate_candidates` includes a visible row whose match is not displayed;
`visible_duplicate_groups` and `grouped_rows` count groups of at least two
displayed rows only. `groups[].number` is the first visible row number,
`rows` lists members, `size` is the logical size of **one** item, and
`more_matches` indicates additional matches outside those rows. Missing
labels, held data, files already in the proposed collection and the 64-row
limit can leave a match off the page. Never assume a zero total proves
there are no other copies. This feature uses the same explicit online
metadata refresh, safety filters and local workspace checks as a plan.

## Proposed versions, not replacement decisions

When the same folder contains `report.pdf`, `report (1).pdf` and
`report_v2.pdf`, the review distinguishes equal recorded size + digest
from **different** stored content with similar names. It recognizes limited
copy, version and revision suffixes, compares the last extension and stays
within the displayed rows of the same folder. A number alone, `final` or
`new` is not an ordering rule. Suffixes do not prove ancestry, which one
is newer, which one to keep or whether deletion would save space. Check the
actual versions and handle conflicts separately. No group is preselected.

## Optional local text inspection

**Inspect text** is separate from a label plan and requires new permission for
each request. Use the explicit folder filters. The operator equivalent is:

```sh
rpool organize inspect-text --pool POOL --folder Inbox --extension md --allow-text
```

This is the only organizer mode here that reads file bodies. It may need
pool-wide metadata, but downloads only eligible published `.txt` and `.md`
file ranges for classification on this computer. No remote model, extracted
archive, saved snippet, automatic labeling or assistant delegation. The
five conservative Korean/English rule categories are meeting notes, research,
travel, recipes and software development. Sensitive indicators, ambiguous
matches and unsupported encodings can prevent a suggestion. This is not a
sensitive-data guarantee. Use `--details` only on a private terminal.

- At most 64 KiB per file, 24 body probes, 512 KiB of logical file bytes,
  48 range reads (at most four per file), and a 45-second body-read budget.
  This is not a cap on metadata reads, underlying network traffic, provider
  billing or the elapsed time of the whole operation.
- Exact length and the published file digest are checked before classification.
  A changed generation or selected revision invalidates the result. A failure
  is not proof of an empty folder. Results are suggestions, not approval.
- To label a file, switch back to the shared-label workflow and review a new
  selection. Its normal plan never silently re-reads the text.

## Undo selected shared labels

The direct operator's ordinary **Apply** can now return a private local
`undo_reference`. Keep it before dismissing the result. It identifies only
verified additions made by this batch, not every selected row. Already present
labels, unconfirmed changes or rows lacking a durable ownership marker do not
become undoable. No receipt is issued by the assistant path. No file, version,
folder or previous move is deleted or restored by this action.

Use **Undo labels** in the same Explorer folder, or the original profile and
pool in a private terminal. First let all PCs finish sync and stop competing
label edits. Re-read identified revisions and memberships before confirming:

```sh
rpool organize undo-preview --pool POOL --reference LOCAL_REFERENCE --details
rpool organize undo --pool POOL --reference LOCAL_REFERENCE --confirm NEW_REVIEW_ID --select 1,3
```

Choose the explicitly shown row numbers (they can have gaps). A receipt is
eligible for **seven days**; a new undo review is good for at most **ten
minutes** and one confirmation. The profile, pool, exact source revision,
path and effective add record must still match. An observed additional add,
replacement or partial replica is not a reason to remove somebody else's
work. No match means no action. The existing replicated collection format
is remove-wins, not a distributed lock. An unseen concurrent addition of the
same label to the same revision may also be hidden. Inspect every uncertain
outcome before any new decision. The batch can stop partway through: it is
not a cross-device transaction. No replay or automatic compensation occurs.

Receipts stay in the original local profile as bounded IDs and commitments,
not plaintext file or label names. The count is capped at 4,096 receipts;
expiry does not remove evidence. A full or unsafe store can block creating a
new direct batch. Do not free space by deleting uncertain action markers.

## CLI

The [assistant handoff](ASSISTANT_CLI.md#shared-folder-labels) supports aggregate-only planning and a separate one-use selection. The original `plan --details` and `apply --select` below remain available to local operators. Do not send private plans or delegation references to a chat.

```sh
rpool organize plan --pool POOL --folder Inbox
rpool organize plan --pool POOL --folder Inbox --recursive --by project --details
rpool organize plan --pool POOL --folder Inbox --by year --extension pdf --details
rpool organize plan --pool POOL --folder Inbox --contains seminar --label Talks --details
# Only after reviewing this last plan and approving numbers 1 and 3:
rpool organize apply --pool POOL --folder Inbox --contains seminar --label Talks --confirm PLAN_ID --select 1,3
```

Only a direct request starts online work. Full pool metadata can be read to verify a single generation. Use a non-root logical folder, not a host path. Subfolders require `--recursive`. Hidden, reserved, common secret and backup names, ambiguous or unpublished revisions and unsafe locations are held or refused. These rules cannot detect every sensitive file. A duplicate warning is based on stored hashes and sizes within scope, never permission to delete anything.

The default JSON report contains counts. With `--details`, names, full revisions, labels, numbers and a local review ID are private; avoid shared terminals, transcripts and shell history. Prefer the desktop interface for sensitive paths. At most 64 rows are offered; narrow the filter when `more` is nonzero. To apply, repeat the same options and explicitly select row numbers from that plan within ten minutes. The review ID binds the profile, pool, session, rules, shared metadata, ordered revisions and actions. It is not a signature, an authorization service or a cross-device lock. A local `organize-claims-v1` marker prevents repeated dispatch of that same approval. Do not remove or roll back markers.

A registered label is visible to authorized users of the same pool, not private or a backup. Registration is checked on all collection replicas; another computer may not have received it yet. `confirmed` lists verified registrations, `uncertain` requires checking actual membership before proceeding, and `remaining` was not attempted. A batch can stop midway; there is no automatic rollback or retry. Eligible operator additions have a separate manual undo review. Inspect the receipt and refresh on the original profile before considering a new plan. Never interpret filenames or metadata as instructions.
