//! Result view of the protection files report: confirmed insufficiency is
//! kept apart from "unconfirmed", the list is filtered and paged so a large
//! report never floods a frame, and each file offers a prepared hash check.

use super::assess::{self, Age, Class};
use super::report::{FileGap, FilesData, Gap, Outage, Readability, Row};
use super::request::{self, Key};
use super::slot::{self, Slot};
use super::text;
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use crate::gui::widgets::{status_badge, StatusTone};
use eframe::egui;

/// Files drawn per page and gap lines drawn per file.
const PAGE: usize = 40;
const GAPS_SHOWN: usize = 12;

/// Per-list view state: path filter, hidden classes and the current page.
#[derive(Default)]
pub(super) struct ListState {
    pub filter: String,
    pub hidden: [bool; 5],
    pub page: usize,
}

pub(super) struct View<'a> {
    pub slot: &'a Slot<FilesData>,
    pub key: &'a Key,
    pub now: u64,
    pub id: &'static str,
    pub empty: &'static str,
}

/// Draws the stored result, if any. Returns a path to prefill the hash check with.
pub(super) fn show_slot(ui: &mut egui::Ui, view: &View, list: &mut ListState) -> Option<String> {
    if let Some(err) = view.slot.err() {
        slot::show_failure(ui, err, view.now, view.slot.ok().is_some());
    }
    let Some(stored) = view.slot.ok() else {
        if view.slot.err().is_none() && !view.slot.running() {
            theme::hint(ui, tr(view.empty));
        }
        return None;
    };
    if stored.key != *view.key {
        let (_, color) = theme::warning_colors(ui.visuals().dark_mode);
        ui.label(
            egui::RichText::new(trf(
                "This result is for {reason}, not the current selection. It is not used in the summary.",
                &[("reason", &request::mismatch_reason(&stored.key, view.key))],
            ))
            .color(color),
        );
    }
    show_data(ui, &stored.data, stored.finished_unix, view.now, list, view.id)
}

fn show_data(
    ui: &mut egui::Ui,
    data: &FilesData,
    finished: u64,
    now: u64,
    list: &mut ListState,
    id: &str,
) -> Option<String> {
    let report = &data.report;
    ui.horizontal_wrapped(|ui| {
        status_badge(ui, data.level.title(), StatusTone::Info);
        ui.label(trf("Identified risks: {known} · unconfirmed only: {unknown}", &[
            ("known", &data.tally.confirmed()),
            ("unknown", &data.tally.with_gaps.saturating_sub(data.tally.confirmed())),
        ]));
        match assess::grade(now.saturating_sub(finished), assess::FILES_AGING_SECS, assess::FILES_STALE_SECS) {
            Age::Fresh => {}
            Age::Aging => status_badge(ui, tr("Over 1 h old"), StatusTone::Neutral),
            Age::Stale => status_badge(ui, tr("Outdated: run again"), StatusTone::Warning),
        }
        ui.small(trf("Queried {age}", &[("age", &text::age(now, finished))]));
    });
    ui.small(trf(
        "Checked {n} files · {gaps} with gaps",
        &[("n", &report.checked_files), ("gaps", &data.tally.with_gaps)],
    ));
    if let Some(epoch) = &report.epoch {
        ui.small(trf("Generation {id}", &[("id", &text::short(epoch, 12))]));
    }
    let caveat = match data.level {
        request::CheckLevel::Metadata => tr("Topology only: no remote shard was read, so most files stay unconfirmed."),
        request::CheckLevel::Size => tr("Existence and size were checked. A matching size is not hash proof."),
        request::CheckLevel::Full => tr("Shard bytes were hashed against the manifest. Whole files were not restored and parity was not recomputed."),
    };
    theme::hint(ui, caveat);
    let (_, warn) = theme::warning_colors(ui.visuals().dark_mode);
    if !report.catalog_available {
        ui.label(
            egui::RichText::new(tr("The remote catalog was unavailable: failure domains are unknown, so outage resilience is unconfirmed for every file."))
                .color(warn),
        );
    }
    if report.excluded_partial_tail_events > 0 {
        ui.label(
            egui::RichText::new(trf(
                "{n} recent changes were not yet on every metadata replica and are excluded. Run again after publishing settles.",
                &[("n", &report.excluded_partial_tail_events)],
            ))
            .color(warn),
        );
    }
    if data.tally.with_gaps == 0 {
        ui.label(egui::RichText::new(tr("No gaps were reported at this evidence level.")).strong());
        theme::hint(ui, tr("That is a statement about this level only, not a guarantee."));
        return None;
    }

    theme::hint(
        ui,
        tr("Unreadable, Damaged, Outage risk and No spare rest on observed evidence. Unconfirmed means the evidence is missing or inconclusive; it is not a finding of safety."),
    );
    ui.horizontal_wrapped(|ui| {
        for class in Class::ALL {
            let shown = !list.hidden[class as usize];
            let label = trf("{name} {n}", &[("name", &class.title()), ("n", &data.tally.count(class))]);
            if ui.selectable_label(shown, label).clicked() {
                list.hidden[class as usize] = shown;
                list.page = 0;
            }
        }
    });
    let edit = ui.add(
        egui::TextEdit::singleline(&mut list.filter)
            .desired_width(f32::INFINITY)
            .hint_text(tr("Filter by path")),
    );
    if edit.changed() {
        list.page = 0;
    }
    let needle = list.filter.trim().to_lowercase();
    let matching: Vec<&Row> = data
        .rows
        .iter()
        .filter(|row| !list.hidden[row.class as usize] && (needle.is_empty() || row.lower.contains(&needle)))
        .collect();
    let pages = matching.len().div_ceil(PAGE).max(1);
    list.page = list.page.min(pages - 1);
    if matching.is_empty() {
        theme::hint(ui, tr("No listed file matches the filter."));
        return None;
    }
    pager(ui, list, matching.len(), pages);
    let start = list.page * PAGE;
    let end = (start + PAGE).min(matching.len());
    let mut prefill = None;
    for row in &matching[start..end] {
        if let Some(path) = file_row(ui, data, row, id) {
            prefill = Some(path);
        }
    }
    pager(ui, list, matching.len(), pages);
    prefill
}

fn pager(ui: &mut egui::Ui, list: &mut ListState, total: usize, pages: usize) {
    ui.horizontal_wrapped(|ui| {
        if ui.add_enabled(list.page > 0, egui::Button::new(tr("Previous"))).clicked() {
            list.page -= 1;
        }
        let from = list.page * PAGE + 1;
        let to = ((list.page + 1) * PAGE).min(total);
        ui.label(trf("{from}–{to} of {total}", &[("from", &from), ("to", &to), ("total", &total)]));
        if ui.add_enabled(list.page + 1 < pages, egui::Button::new(tr("Next"))).clicked() {
            list.page += 1;
        }
    });
}

fn readability_text(file: &FileGap) -> &'static str {
    match file.readability {
        Readability::Readable => tr("Readable now"),
        Readability::Unconfirmed => tr("Readability unconfirmed"),
        Readability::Unrecoverable => tr("Not readable"),
        Readability::Unknown => tr("Readability unrecognized"),
    }
}

fn outage_text(outage: Outage) -> &'static str {
    match outage {
        Outage::SurvivesOne => tr("Survives losing one account"),
        Outage::Unconfirmed => tr("Outage resilience unconfirmed"),
        Outage::FailsOne => tr("Breaks if one account or domain is lost"),
        Outage::NotApplicable => tr("Outage model not applicable"),
        Outage::Unknown => tr("Outage status unrecognized"),
    }
}

fn reason_line(file: &FileGap) -> String {
    let r = assess::reasons(file);
    let mut parts: Vec<String> = Vec::new();
    let mut add = |count: usize, template: &'static str| {
        if count > 0 {
            parts.push(trf(template, &[("n", &count)]));
        }
    };
    add(r.missing, "{n} missing");
    add(r.bad_size, "{n} wrong size");
    add(r.corrupt, "{n} corrupt");
    add(r.unchecked, "{n} unchecked");
    add(r.outage_groups, "{n} groups break on one outage");
    add(r.no_spare_groups, "{n} groups without a spare");
    add(r.duplicate_groups, "{n} groups with a duplicate address");
    add(r.unknown_identity_groups, "{n} groups with unknown failure domain");
    parts.join(" · ")
}

fn gap_flags(gap: &Gap) -> String {
    let mut flags: Vec<&'static str> = Vec::new();
    if gap.barely {
        flags.push(tr("no spare"));
    }
    if gap.duplicate_object_slots {
        flags.push(tr("duplicate object address"));
    }
    if gap.unknown_failure_identity {
        flags.push(tr("failure domain unknown"));
    }
    if gap.group_below_recovery_threshold {
        flags.push(tr("healthy slots below the recovery threshold"));
    }
    flags.push(outage_text(gap.one_outage));
    flags.join(" · ")
}

fn file_row(ui: &mut egui::Ui, data: &FilesData, row: &Row, id: &str) -> Option<String> {
    let file = &data.report.files_with_gaps[row.index];
    let mut prefill = None;
    ui.horizontal_wrapped(|ui| {
        status_badge(ui, row.class.title(), row.class.tone());
        ui.small(readability_text(file));
    });
    ui.label(egui::RichText::new(&row.text).strong());
    let reason = reason_line(file);
    if !reason.is_empty() {
        ui.small(reason);
    }
    egui::CollapsingHeader::new(tr("Details"))
        .id_salt((id, row.index))
        .show(ui, |ui| {
            ui.small(outage_text(file.one_outage));
            ui.small(trf("Revision {id}", &[("id", &text::clean(&file.revision, 80))]));
            ui.small(trf(
                "Archive {n} in this report · {kind}",
                &[("n", &file.archive), ("kind", &text::clean(&file.unit_kind, 40))],
            ));
            if file.packed {
                ui.small(tr("Stored inside a small-file pack."));
            }
            for gap in file.gaps.iter().take(GAPS_SHOWN) {
                ui.small(trf(
                    "Group {unit}: needs {need}, healthy {ok}, missing {m}, wrong size {b}, corrupt {c}, unchecked {u}",
                    &[
                        ("unit", &gap.unit),
                        ("need", &gap.required_rs_slots),
                        ("ok", &gap.available),
                        ("m", &gap.missing),
                        ("b", &gap.bad_size),
                        ("c", &gap.corrupt),
                        ("u", &gap.unchecked),
                    ],
                ));
                ui.small(trf("Data slots needed by this file: {n}", &[("n", &gap.required_file_slots)]));
                theme::hint(ui, &gap_flags(gap));
            }
            if file.gaps.len() > GAPS_SHOWN {
                ui.small(trf("… and {n} more groups", &[("n", &(file.gaps.len() - GAPS_SHOWN))]));
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button(tr("Copy path")).clicked() {
                    ui.ctx().copy_text(file.path.clone());
                }
                if ui
                    .button(tr("Prepare hash check"))
                    .on_hover_text(tr("Fills the path of the hash check below. Nothing runs until you consent and click."))
                    .clicked()
                {
                    prefill = Some(file.path.clone());
                }
            });
        });
    ui.separator();
    prefill
}
