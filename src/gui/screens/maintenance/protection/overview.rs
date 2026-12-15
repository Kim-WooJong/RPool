//! The summary card: four verdict tiles and an ordered list of next steps,
//! built only from results that match the current inputs. Anything missing,
//! failed or about another pool is reported as such, never as healthy.

use super::assess::{self, Age, Class};
use super::report::{FilesData, Receipt, ReceiptList, ReceiptKind, TrendReport};
use super::request::CheckLevel;
use super::text;
use crate::gui::i18n::{tr, trf};
use crate::gui::widgets::{status_badge, StatusTone};
use eframe::egui;

/// A stored result as the summary may use it.
pub(super) enum Source<'a, T> {
    /// Never run in this session.
    Missing,
    /// Every run failed and nothing older exists.
    Failed,
    /// A result exists, but for other inputs.
    Different,
    Ready { data: &'a T, age: u64, refresh_failed: bool },
}

pub(super) struct Inputs<'a> {
    pub scan: Source<'a, FilesData>,
    pub deep: Source<'a, FilesData>,
    pub trend: Source<'a, TrendReport>,
    pub receipts: Source<'a, ReceiptList>,
    pub attempt: Source<'a, Option<Receipt>>,
    pub now: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    RunScan,
    RunScanSize,
    RunTrend,
    LoadReceipts,
    OpenIntegrity,
    ScrollSchedule,
}

pub(super) struct Tile {
    pub title: &'static str,
    pub tone: StatusTone,
    pub headline: String,
    pub detail: Vec<String>,
}

pub(super) struct Todo {
    pub tone: StatusTone,
    pub text: String,
    pub action: Option<(&'static str, Action)>,
}

pub(super) struct Overview {
    pub tiles: Vec<Tile>,
    pub todos: Vec<Todo>,
}

fn tile(title: &'static str, tone: StatusTone, headline: impl Into<String>, detail: Vec<String>) -> Tile {
    Tile { title, tone, headline: headline.into(), detail }
}

fn todo(tone: StatusTone, text: impl Into<String>, action: Option<(&'static str, Action)>) -> Todo {
    Todo { tone, text: text.into(), action }
}

fn rank(tone: StatusTone) -> u8 {
    match tone {
        StatusTone::Error => 0,
        StatusTone::Warning => 1,
        StatusTone::Info => 2,
        StatusTone::Neutral => 3,
        StatusTone::Success => 4,
    }
}

pub(super) fn build(inp: &Inputs) -> Overview {
    let mut todos = Vec::new();
    let files = files_tile(inp, &mut todos);
    let capacity = capacity_tile(inp, &mut todos);
    let (verify, drill) = evidence_tiles(inp, &mut todos);
    todos.sort_by_key(|t| rank(t.tone));
    Overview { tiles: vec![files, capacity, verify, drill], todos }
}

/// Shared wording for the states in which no usable result exists.
fn unusable(
    source_state: &str,
    title: &'static str,
    todos: &mut Vec<Todo>,
    run: (&'static str, Action),
    what: &'static str,
) -> Tile {
    match source_state {
        "failed" => {
            todos.push(todo(StatusTone::Error, trf("{what}: the last attempt failed. See the card below.", &[("what", &what)]), Some(run)));
            tile(title, StatusTone::Error, tr("Query failed"), vec![tr("No earlier result exists.").to_string()])
        }
        "different" => {
            todos.push(todo(StatusTone::Warning, trf("{what}: the stored result is for other inputs. Run it again for the current selection.", &[("what", &what)]), Some(run)));
            tile(title, StatusTone::Warning, tr("Other inputs"), vec![tr("Not used in this summary.").to_string()])
        }
        _ => {
            todos.push(todo(StatusTone::Neutral, trf("{what}: not run yet in this session.", &[("what", &what)]), Some(run)));
            tile(title, StatusTone::Neutral, tr("Not checked"), vec![tr("Nothing is queried until you click.").to_string()])
        }
    }
}

fn state_name<T>(source: &Source<'_, T>) -> &'static str {
    match source {
        Source::Missing => "missing",
        Source::Failed => "failed",
        Source::Different => "different",
        Source::Ready { .. } => "ready",
    }
}

fn files_tile(inp: &Inputs, todos: &mut Vec<Todo>) -> Tile {
    let title = tr("File protection");
    let Source::Ready { data, age, refresh_failed } = &inp.scan else {
        return unusable(
            state_name(&inp.scan),
            title,
            todos,
            (tr("Check protection gaps"), Action::RunScan),
            tr("Protection gaps"),
        );
    };
    let t = &data.tally;
    let parts: Vec<String> = Class::ALL
        .iter()
        .filter(|c| t.count(**c) > 0)
        .map(|c| format!("{} {}", c.title(), t.count(*c)))
        .collect();
    let worst = Class::ALL.iter().copied().find(|c| t.count(*c) > 0);
    let (mut tone, headline) = match worst {
        Some(class) => (class.tone(), trf("{n} files need attention", &[("n", &t.with_gaps)])),
        None if data.level == CheckLevel::Metadata => {
            (StatusTone::Neutral, tr("Nothing was read, so nothing is confirmed").to_string())
        }
        None => (StatusTone::Success, trf("No gaps at the {level} level", &[("level", &data.level.title())])),
    };
    let grade = assess::grade(*age, assess::FILES_AGING_SECS, assess::FILES_STALE_SECS);
    let mut detail = vec![if parts.is_empty() {
        trf("Checked {n} files", &[("n", &t.checked)])
    } else {
        parts.join(" · ")
    }];
    detail.push(trf(
        "{level} · {age}",
        &[("level", &data.level.title()), ("age", &text::age(inp.now, inp.now.saturating_sub(*age)))],
    ));
    match grade {
        Age::Fresh => {}
        Age::Aging => detail.push(tr("Older than an hour; the published state may have changed.").to_string()),
        Age::Stale => {
            detail.push(tr("Older than a day: treat as outdated.").to_string());
            if tone == StatusTone::Success {
                tone = StatusTone::Neutral;
            }
            todos.push(todo(
                StatusTone::Warning,
                tr("The protection scan is over a day old and no longer shows the current state."),
                Some((tr("Check protection gaps"), Action::RunScan)),
            ));
        }
    }
    if *refresh_failed {
        detail.push(tr("The latest refresh failed; this is the previous result.").to_string());
    }
    if let Source::Ready { data: deep, age: deep_age, .. } = &inp.deep {
        let scope = if deep.report.checked_files == 1 { tr("one file") } else { tr("the whole pool") };
        let outcome = if deep.tally.with_gaps == 0 {
            tr("no gap found")
        } else {
            tr("gaps found")
        };
        detail.push(trf(
            "Hash check of {scope}: {outcome} ({age})",
            &[("scope", &scope), ("outcome", &outcome), ("age", &text::age(inp.now, inp.now.saturating_sub(*deep_age)))],
        ));
    }

    let report = &data.report;
    if t.count(Class::Unrecoverable) > 0 {
        todos.push(todo(
            StatusTone::Error,
            trf(
                "{n} files cannot be read with the current evidence. Compare with the restore evidence; repair cannot rebuild a group below its recovery threshold.",
                &[("n", &t.count(Class::Unrecoverable))],
            ),
            None,
        ));
    }
    if t.count(Class::Damaged) > 0 {
        todos.push(todo(
            StatusTone::Error,
            trf(
                "{n} files have missing, wrong-size or corrupt shards. Scrub and repair can rebuild recoverable groups.",
                &[("n", &t.count(Class::Damaged))],
            ),
            Some((tr("Open Integrity"), Action::OpenIntegrity)),
        ));
    }
    if t.count(Class::OutageRisk) > 0 {
        todos.push(todo(
            StatusTone::Warning,
            trf(
                "{n} files would become unreadable if one account or failure domain were lost.",
                &[("n", &t.count(Class::OutageRisk))],
            ),
            None,
        ));
    }
    if t.count(Class::Thin) > 0 {
        todos.push(todo(
            StatusTone::Warning,
            trf(
                "{n} files have no spare shard left, or two slots share one object address.",
                &[("n", &t.count(Class::Thin))],
            ),
            None,
        ));
    }
    if t.count(Class::Unconfirmed) > 0 {
        let action = (data.level == CheckLevel::Metadata)
            .then(|| (tr("Check existence and size"), Action::RunScanSize));
        todos.push(todo(
            StatusTone::Warning,
            trf(
                "{n} files are unconfirmed: the evidence was not collected or was inconclusive. That is not the same as safe.",
                &[("n", &t.count(Class::Unconfirmed))],
            ),
            action,
        ));
    }
    if t.with_gaps == 0 {
        if data.level == CheckLevel::Metadata {
            todos.push(todo(
                StatusTone::Neutral,
                tr("The topology-only scan reads no shard. Run an existence and size check for real evidence."),
                Some((tr("Check existence and size"), Action::RunScanSize)),
            ));
        } else if data.level == CheckLevel::Size {
            todos.push(todo(
                StatusTone::Neutral,
                tr("No gaps by existence and size. A size match is not hash proof; hash-check important files below."),
                None,
            ));
        }
    }
    if !report.catalog_available {
        todos.push(todo(
            StatusTone::Warning,
            tr("The remote catalog was unavailable, so outage resilience is unconfirmed for every file."),
            None,
        ));
    }
    if report.excluded_partial_tail_events > 0 {
        todos.push(todo(
            StatusTone::Neutral,
            trf(
                "{n} recent changes were not yet on every metadata replica and are not in this report. Run it again after publishing settles.",
                &[("n", &report.excluded_partial_tail_events)],
            ),
            None,
        ));
    }
    tile(title, tone, headline, detail)
}

fn capacity_tile(inp: &Inputs, todos: &mut Vec<Todo>) -> Tile {
    let title = tr("Capacity outlook");
    let Source::Ready { data, age, refresh_failed } = &inp.trend else {
        return unusable(
            state_name(&inp.trend),
            title,
            todos,
            (tr("Analyze history"), Action::RunTrend),
            tr("Capacity outlook"),
        );
    };
    let c = assess::capacity(data, inp.now);
    let mut detail = Vec::new();
    let headline = match c.soonest_days {
        Some(0) => tr("No free quota was observed").to_string(),
        Some(days) => trf("Free quota may run out in about {days}", &[("days", &text::days(days))]),
        None if data.latest_observation_unix.is_none() => tr("No observations recorded").to_string(),
        None => tr("No exhaustion forecast").to_string(),
    };
    if let (Some(free), Some(total)) = (data.latest_free_bytes, data.latest_total_bytes) {
        let percent = text::percent(free, total).unwrap_or(0.0);
        detail.push(trf(
            "Free {free} of {total} ({percent}%)",
            &[
                ("free", &crate::presentation::format_bytes(free)),
                ("total", &crate::presentation::format_bytes(total)),
                ("percent", &format!("{percent:.1}")),
            ],
        ));
    }
    if let Some(observed) = c.observed_age {
        detail.push(trf(
            "Last observation {age}",
            &[("age", &text::age(inp.now, inp.now.saturating_sub(observed)))],
        ));
    }
    detail.push(trf("Analyzed {age}", &[("age", &text::age(inp.now, inp.now.saturating_sub(*age)))]));
    if *refresh_failed {
        detail.push(tr("The latest refresh failed; this is the previous result.").to_string());
    }
    if data.latest_observation_unix.is_none() {
        todos.push(todo(
            StatusTone::Neutral,
            tr("The history file has no observation yet. Add one in the capacity card; it asks for your consent first."),
            None,
        ));
    } else if c.stale {
        todos.push(todo(
            StatusTone::Warning,
            trf(
                "The newest capacity observation is {age}. Add a fresh one to keep the outlook current.",
                &[("age", &text::age(inp.now, inp.now.saturating_sub(c.observed_age.unwrap_or(0))))],
            ),
            None,
        ));
    }
    if let Some(days) = c.soonest_days {
        let tone = if days <= assess::ETA_URGENT_DAYS { StatusTone::Error } else { StatusTone::Warning };
        if days <= assess::ETA_SOON_DAYS {
            todos.push(todo(
                tone,
                trf(
                    "Free quota may be used up in about {days} (a linear estimate, not a guarantee). Free space or add accounts before then.",
                    &[("days", &text::days(days))],
                ),
                None,
            ));
        }
    }
    if c.low_accounts > 0 {
        todos.push(todo(
            StatusTone::Warning,
            trf(
                "{n} accounts have under 10% free quota. Writes can be refused before the pool total reaches zero.",
                &[("n", &c.low_accounts)],
            ),
            None,
        ));
    }
    if c.tone == StatusTone::Neutral && data.latest_observation_unix.is_some() {
        todos.push(todo(
            StatusTone::Neutral,
            tr("There is not enough comparable history for a forecast yet. Keep adding observations on separate days."),
            None,
        ));
    }
    tile(title, c.tone, headline, detail)
}

fn grade_tone(age: Age) -> StatusTone {
    match age {
        Age::Fresh => StatusTone::Success,
        Age::Aging | Age::Stale => StatusTone::Warning,
    }
}

fn evidence_tiles(inp: &Inputs, todos: &mut Vec<Todo>) -> (Tile, Tile) {
    let verify_title = tr("Last read verification");
    let drill_title = tr("Last restore drill");
    let Source::Ready { data, refresh_failed, .. } = &inp.receipts else {
        let state = state_name(&inp.receipts);
        let make = |title: &'static str, todos: &mut Vec<Todo>, first: bool| {
            let t = unusable(state, title, todos, (tr("Load receipts"), Action::LoadReceipts), tr("Backup check receipts"));
            if !first {
                // One todo is enough for both tiles.
                todos.pop();
            }
            t
        };
        let a = make(verify_title, todos, true);
        let b = make(drill_title, todos, false);
        return (a, b);
    };
    let ev = assess::evidence(&data.receipts, inp.now);
    let schedule = Some((tr("Go to schedule"), Action::ScrollSchedule));

    let verify = match ev.verify {
        Some(proof) => {
            let grade = assess::grade(proof.age, assess::VERIFY_FRESH_SECS, assess::VERIFY_AGING_SECS);
            let mut detail = vec![tr("Payloads were read and hashed. Nothing was restored.").to_string()];
            detail.extend(proof_detail(proof.receipt));
            if grade != Age::Fresh {
                todos.push(todo(
                    StatusTone::Warning,
                    trf(
                        "The newest read verification is {age}. Run or schedule another.",
                        &[("age", &text::age(inp.now, proof.receipt.finished_unix))],
                    ),
                    schedule,
                ));
            }
            tile(verify_title, grade_tone(grade), text::age(inp.now, proof.receipt.finished_unix), detail)
        }
        None => {
            todos.push(todo(
                StatusTone::Warning,
                tr("No successful read verification is recorded for this backup name."),
                schedule,
            ));
            tile(
                verify_title,
                StatusTone::Warning,
                tr("None recorded"),
                vec![tr("No success receipt was found.").to_string()],
            )
        }
    };
    let drill = match ev.drill {
        Some(proof) => {
            let grade = assess::grade(proof.age, assess::DRILL_FRESH_SECS, assess::DRILL_AGING_SECS);
            let mut detail = vec![tr("Restored into a new folder and compared with the index.").to_string()];
            detail.extend(proof_detail(proof.receipt));
            if grade != Age::Fresh {
                todos.push(todo(
                    StatusTone::Warning,
                    trf(
                        "The newest restore drill is {age}. Repeat it to confirm restoring still works.",
                        &[("age", &text::age(inp.now, proof.receipt.finished_unix))],
                    ),
                    schedule,
                ));
            }
            tile(drill_title, grade_tone(grade), text::age(inp.now, proof.receipt.finished_unix), detail)
        }
        None => {
            todos.push(todo(
                StatusTone::Warning,
                tr("No restore drill is recorded. Only a drill proves that files can really be restored."),
                schedule,
            ));
            tile(
                drill_title,
                StatusTone::Warning,
                tr("None recorded"),
                vec![tr("No success receipt was found.").to_string()],
            )
        }
    };
    if ev.untrusted > 0 {
        todos.push(todo(
            StatusTone::Neutral,
            trf(
                "{n} receipts with impossible times were ignored. Check this PC's clock.",
                &[("n", &ev.untrusted)],
            ),
            None,
        ));
    }
    if *refresh_failed {
        todos.push(todo(
            StatusTone::Warning,
            tr("The latest receipt refresh failed; the receipts shown are from an earlier read."),
            Some((tr("Load receipts"), Action::LoadReceipts)),
        ));
    }
    if let Source::Ready { data: Some(attempt), .. } = &inp.attempt {
        if assess::attempt_blocks(attempt, &ev) {
            let kind = match attempt.kind {
                ReceiptKind::RestoreDrill => tr("restore drill"),
                _ => tr("verification"),
            };
            let stage = text::short(attempt.stage.as_deref().unwrap_or("?"), 24);
            todos.push(todo(
                StatusTone::Error,
                trf(
                    "The last {kind} attempt failed at stage {stage} and is newer than the proof shown.",
                    &[("kind", &kind), ("stage", &stage)],
                ),
                None,
            ));
        }
    }
    (verify, drill)
}

fn proof_detail(receipt: &Receipt) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(snapshot) = &receipt.snapshot {
        lines.push(trf("Snapshot {id}", &[("id", &text::short(snapshot, 28))]));
    }
    if let (Some(files), Some(bytes)) = (receipt.files, receipt.logical_bytes) {
        lines.push(trf(
            "{files} files · {size}",
            &[("files", &files), ("size", &crate::presentation::format_bytes(bytes))],
        ));
    }
    lines
}

fn tone_label(tone: StatusTone) -> &'static str {
    match tone {
        StatusTone::Success => tr("OK"),
        StatusTone::Warning => tr("Attention"),
        StatusTone::Error => tr("Problem"),
        StatusTone::Info => tr("Info"),
        StatusTone::Neutral => tr("No verdict"),
    }
}

/// Draws the tiles and the next steps; returns the clicked action, if any.
pub(super) fn show(ui: &mut egui::Ui, model: &Overview) -> Option<Action> {
    let mut chosen = None;
    let columns = ((ui.available_width() / 230.0).floor() as usize).clamp(1, model.tiles.len().max(1));
    let gap = 8.0;
    let width = ((ui.available_width() - gap * (columns as f32 - 1.0)) / columns as f32).max(150.0);
    egui::Grid::new("protection-overview-tiles")
        .spacing([gap, gap])
        .show(ui, |ui| {
            for (index, tile) in model.tiles.iter().enumerate() {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width((width - 16.0).max(120.0));
                    ui.small(egui::RichText::new(tile.title).weak());
                    status_badge(ui, tone_label(tile.tone), tile.tone);
                    ui.label(egui::RichText::new(&tile.headline).strong());
                    for line in &tile.detail {
                        ui.small(line);
                    }
                });
                if (index + 1) % columns == 0 {
                    ui.end_row();
                }
            }
        });
    ui.add_space(crate::gui::theme::SUBSECTION_GAP);
    ui.label(egui::RichText::new(tr("Next steps")).strong());
    if model.todos.is_empty() {
        crate::gui::theme::hint(ui, tr("Nothing needs attention in the results loaded so far."));
    }
    for item in &model.todos {
        ui.horizontal_wrapped(|ui| {
            status_badge(ui, tone_label(item.tone), item.tone);
            ui.label(&item.text);
            if let Some((label, action)) = &item.action {
                if ui.small_button(*label).clicked() {
                    chosen = Some(*action);
                }
            }
        });
    }
    chosen
}
