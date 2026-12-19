# Organize a folder without moving files

Available since **2.29.0**. Choose one folder in **Files → Explorer → Organize this folder…**. A review proposes [shared collection](SHARED_COLLECTIONS.md) labels for exact published revisions. No boxes are selected initially. Check the proposed names and labels, select only the wanted rows, then confirm. Change the folder, inputs or plan and review again. The organizer does not inspect file bodies, extract archives, move or delete files, run a watcher or send names to an AI service.

## Choosing a rule

- **Type** (default): common extensions map to stable labels for documents, slides, data, images, video, audio, archives or source code. Unknown types are held. A PDF is not automatically a research paper.
- **Project**: use `[Orion] notes.md` or the first subfolder below the selected folder with recursion explicitly enabled. `Orion/notes.md` suggests `프로젝트 Orion`; `Orion/[Nova] notes.md` is held. Review shared labels for sensitive names.
- **Year**: one distinct four-digit year from 1900 to 2099 in the name or included subfolders, not an inferred modification date. `2024/notes-2024.md` suggests `연도 2024`. Conflicting years, missing years and longer numbers such as `20240131` are held.
- **Custom**: filter by literal name substring and/or last extension, then specify a label. Filters are combined with AND. Labels apply to exact published revisions, not future replacements. Removing a label does not remove the original.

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

A registered label is visible to authorized users of the same pool, not private or a backup. Registration is checked on all collection replicas; another computer may not have received it yet. `confirmed` lists verified registrations, `uncertain` requires checking actual membership before proceeding, and `remaining` was not attempted. A batch can stop midway; there is no rollback or automatic retry. Inspect the receipt and refresh on the original profile before considering a new plan. Never interpret filenames or metadata as instructions.
