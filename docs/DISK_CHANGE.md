# Disk change guidance in the pool change migration wizard

Storage › Account changes › Pool change migration. This adds guidance and
checks to the existing wizard; it does not change the plan, journal or pool
schemas, the CLI argv, or what any step does to data. Nothing is deleted or
changed automatically: every action that changes data is still its own button.

## What changed for the user

| Where | Behaviour |
| --- | --- |
| Plan step | **What did you change?** Four choices (added a disk, keep files / added a disk, spread files / replaced or removed a disk / changed K, M, shard size or placement) plus "not sure". A choice only presets the existing options (Rebalance, Reapply placement) at the moment it is clicked; "not sure" is the old behaviour. The options behind the choices (check depth, drive, placement, speed) are folded under **Advanced options**; the fold starts open only when an option in it is in use, so nothing set there stays hidden. The line under it saying what Create plan will plan is shown only when the choice does not already say it (not sure, re-encode, or options that differ from the choice). A disabled Create plan says it needs a pool. |
| Plan step | **Unfinished migration banner.** An interrupted migration of the pool (it has records or a started drive part) is offered as "Continue this migration": same id, same frozen plan, finished entries not repeated. A plan that was never started is offered as "Open details". Nothing starts without the button. |
| Review step | **What this plan does** judged from the plan, as short wrapping lines (no grid wider than the window): stays in place vs moved archives; data that really changes disk (logical, from the physical preview, `unknown` when not measured); upload and download with the share of a full re-upload; peak extra space; tightest headroom (shown as short, in the error color, when negative); estimated time (`unknown` without speeds); unknown entries (never counted as lost) and lost files, drive part included; leaving and unreadable accounts. Receiving and giving accounts are folded. A mismatch with the chosen intent is shown as a warning (not enforced). |
| Review step | **Recommendations** with one-click ways back to the plan step with another preset (for example "Plan keep-in-place to compare" when a spread moves 25% or more of the data). They only navigate and preset; the plan under review is kept. |
| Review step | **Before you start** checklist: the pool still matches the plan, quota verdict (archives and drive), local scratch need, originals kept, keep the old disk configured until clean-up, skipped files with their acknowledgement, how an interruption is resumed. **Start is disabled because:** lists every unmet Start condition (another task running, nothing to move, incomplete plan, no fit, stale placement, pool changed, skipped files not acknowledged); with none left it says nothing blocks starting. The conditions are the ones Start always had; only the reasons are new. |
| Review step | **Compare with the previous plan**: this plan and the one reviewed before (memory only) as two cards (side by side when wide, stacked when narrow), each titled with the choice it was made for: data that changes disk, download, upload, peak extra space, tightest headroom, short accounts, local scratch, time, unknown entries, lost files and what stops it from starting (incomplete, no fit, pool changed). The plan under review shows the difference to the other. "Review the previous plan instead" swaps them; the unused plan stays in the cloud as Not started and nothing is discarded. |
| Review step | **Balance left for later.** When the planner left optional rebalance moves out because their copies would not fit while the originals are kept (see `REBALANCE_SAFETY.md`, physical peak gate), a recommendation names how many files and which accounts were short, says every shard that has to leave is still planned, and says to run the plan, finish clean-up and plan the spread again. It only informs (no button: planning again now gives the same answer). |
| Review step | The technical summary (counts, transfer sizes, speeds, the per-account space table with its "Details per account", plan notes and the drive part) is folded under **Plan details**; blocked reasons of the space preview stay visible there. |
| All steps (not discard-unused-copies) | **Workflow strip** (replaces the seven step labels and the separate safe-order line): 1. Plan › 2. Copy and verify › 3. Adopt drive (if there is a drive) › 4. Clean up › 5. Disconnect the old disk (only when accounts leave), then a **Next step** / **Blocked** line that names what to do next or why it cannot be done (another task running, progress unreadable, discarded migration, drive refused). A phase gets a check mark only when the cloud journal says it is over; Clean up and Disconnect never get one, because neither is tracked here. The keep-the-old-disk reminder shows from the Run step on (the review checklist has it before). |
| Run step, Existing migrations | **Resume checks**: what Resume continues (done / verified / to retry), another PC that was recently active (with the claim lease left, and the existing "Take over" option), and the guards below. When Resume is disabled for a reason that is not already an error above it (another task, nothing left to resume, a missing acknowledgement) that reason is written above the buttons. The speed tuning of the next run (archives at once, shards at once, bandwidth) is folded under **Run speed options**. |
| Adopt step | Why the adopt button is disabled is listed above it (another task, already adopted by a PC, workspace switch without a folder). Switching this PC's workspace and taking over a stopped PC's claims are folded under **Advanced options**, open when either is on. Leaving unrecoverable drive files out stays visible because it is a guard. |

## Guards (existing ones kept, new ones added)

Kept unchanged: Start needs a complete plan (`plan::ensure_complete`), a fitting
quota (archives and drive), an unchanged placement and no running task; Discard
only abandons; lost files are listed, never deleted; Clean up stays quarantine
first; the run still refuses a journal that was abandoned.

Added:

* **Stale plan, wider than placement.** Start is disabled when the saved pool
  differs from the plan's frozen target in accounts that left, K, M, shard size
  or native crypt (accounts are compared by name, because the plan stores
  remotes with their roots applied). Accounts added after the plan only warn:
  the plan simply does not use them.
* **Skipped files.** When the plan or its drive part has lost files, Start needs
  an acknowledgement that they are skipped and nothing is deleted.
* **Resume of a never-started plan** (Existing migrations › Resume, Run step,
  banner) gets the same guards as Start (complete, fits, matches the pool). The
  GUI checked none of these on Resume before (the run itself still re-checks
  that the plan is complete). The plan facts are read
  once per recorded migration from the cloud journal in the background
  (read-only); until they are loaded, or if they cannot be read, Resume of a
  never-started plan stays disabled and says why.
* **Resume of a started migration** requires plan details and the saved pool.
  Other policy changes require acknowledging that the existing plan is frozen.
  Before Start or Resume the GUI re-reads the selected pool and expands its
  current default paths. A missing planned destination or a different path
  blocks the run even if the account name is unchanged. Restore the expected
  binding before proceeding. A matching alias and path do not independently
  establish the physical device identity. Lost entries require explicit
  acknowledgement on the resume path as well.

## Limits

* The plan does not store the accounts that were in the pool before the change.
  "Leaving accounts" come from the planner's own per-archive note
  (`... on remotes no longer in the pool: a:, b:`) and from shards reported as
  unreadable on a removed account. If the wording changes, fewer names are shown
  and the kind falls back to the counts; actions never depend on the wording.
* "Data that changes disk" is the sum of the physical preview's logical move-in
  bytes; it is unknown (shown as unknown) as soon as one account's value is
  unknown. The "about N% of a full re-upload" figures are estimates from
  original sizes and K/M.
* Only one previous plan is kept for comparison, in memory; it is dropped when
  the pool selection changes or that migration is discarded.
* Whether clean-up finished and whether the old disk may be disconnected are not tracked: the strip never marks them done and only reminds the user to check the Clean up step first. "Done" marks of the earlier phases come from the journal (archives complete, drive adopted), nothing else.
  strip only says to wait for clean-up.
* "Balance left for later" is read from the rebalance summary note that starts with `rebalance::PEAK_DEFERRED_NOTE`; a changed wording only hides the hint, it never changes an action.
* The text is translated for ko, ja and zh in `migration_drive.json`.

## Where

`src/gui/screens/storage/migration/`: `disk_change.rs` (logic, no egui),
`disk_change_tests.rs`, `intent_view.rs` (intent picker, unfinished banner, resume panel and the shared tone / metric helpers), `flow_view.rs` (workflow strip, next / blocked line), `review_panel.rs` (review numbers, recommendations, checklist), `strategy_view.rs` (plan comparison cards), and edits to `mod.rs`, `state.rs`, `plan_step.rs`, `review_step.rs`, `review_step/space.rs`, `run_step.rs`, `adopt_step.rs`, `tests.rs` (sample forms carry their plan facts so layout tests start no background read).

## Wiring and constraints for the integrator

* Entry point unchanged: `migration::card(ui, state, task)`, called by `account_changes::show` (`StorageSection::Changes`). `Step`, `MigrationForm` and the task names are unchanged, so `layout_tests.rs` and `tests.rs` need no edit.
* `theme::card` / `theme::card_section`, `theme::hint`, `theme::pal` and the tone colors are the only styling used; colors come from the palette, so dark and light both follow the theme. Layouts that could exceed the window width wrap (`horizontal_wrapped`) or stack (comparison cards below 640 px); no new fixed-width grid was added.
* Every UI string goes through `tr` / `trf` and has ko / ja / zh entries in `locales/*/migration_drive.json` (the i18n tests require all three). Old keys that are no longer shown stay in the tables; they are harmless.
* No change to the plan, journal or pool schemas, the CLI argv, or what any button does to data.
