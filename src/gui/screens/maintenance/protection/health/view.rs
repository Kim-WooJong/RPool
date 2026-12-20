//! Wording of the health card: fixed, content-free sentences for one verified
//! reading. No path, ID or command message is ever shown, and nothing says
//! "healthy": the text only states which recorded checks cover which snapshot.

use super::super::text;
use super::flow::{utc, Coverage, Headline, Reading};
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use crate::gui::widgets::{status_badge, StatusTone};
use eframe::egui;

/// Badge text and tone for the headline. Covered is informational, never green.
pub(super) fn headline_label(headline: Headline) -> (&'static str, StatusTone) {
    match headline {
        Headline::Stale => (tr("Reading too old"), StatusTone::Warning),
        Headline::NoSnapshot => (tr("No local snapshot"), StatusTone::Warning),
        Headline::Covered => (tr("Newest snapshot covered"), StatusTone::Info),
        Headline::Gap => (tr("Gap for the newest snapshot"), StatusTone::Warning),
    }
}

/// The sentence under the headline.
pub(super) fn headline_note(headline: Headline) -> &'static str {
    match headline {
        Headline::Stale => tr("This reading is too old to rely on. Query again. Until then the state is unknown."),
        Headline::NoSnapshot => tr("No snapshot was found in the local inventory. Nothing was verified or rehearsed for a newest snapshot."),
        Headline::Covered => tr("Both records cover the newest local snapshot. They are history, not a guarantee that recovery works today."),
        Headline::Gap => tr("At least one record does not cover the newest local snapshot. Treat that point in time as unverified."),
    }
}

/// "2026-01-01 00:00:00 UTC (3h ago)".
fn when(now: u64, at: u64) -> String {
    let time = utc(at).unwrap_or_else(|| trf("Unix time {seconds}", &[("seconds", &at)]));
    trf(
        "{time} ({age})",
        &[("time", &time), ("age", &text::age(now, at))],
    )
}

fn warn(ui: &mut egui::Ui, message: &str) {
    let (_, color) = theme::warning_colors(ui.visuals().dark_mode);
    ui.label(egui::RichText::new(message).color(color));
}

fn remote_sentence(coverage: Coverage) -> &'static str {
    match coverage {
        Coverage::Covers => tr("Remote verification covers the newest local snapshot."),
        Coverage::Behind => tr("Remote verification does not cover the newest local snapshot, so the newest snapshot is not verified remotely."),
        Coverage::NoRecord => tr("No remote verification is recorded, so the remote copy is unverified."),
    }
}

fn drill_sentence(coverage: Coverage) -> &'static str {
    match coverage {
        Coverage::Covers => tr("The restore drill covers the newest local snapshot."),
        Coverage::Behind => tr("The restore drill does not cover the newest local snapshot, so the newest snapshot has not been rehearsed."),
        Coverage::NoRecord => tr("No restore drill is recorded, so no restore has been rehearsed."),
    }
}

/// The three points in time and what each one does and does not show.
pub(super) fn show_reading(ui: &mut egui::Ui, reading: &Reading, now: u64) {
    let headline = reading.headline(now);
    let (label, tone) = headline_label(headline);
    status_badge(ui, label, tone);
    ui.label(headline_note(headline));
    ui.separator();
    // A reading that is too old, or has no snapshot, makes no coverage claim.
    let claims = matches!(headline, Headline::Covered | Headline::Gap);

    ui.label(trf(
        "Status read: {when}",
        &[("when", &when(now, reading.checked_at))],
    ));
    theme::hint(
        ui,
        tr("When this query read the records. It is not the time of any backup."),
    );
    ui.label(trf(
        "Snapshots in the local inventory: {n}",
        &[("n", &reading.snapshots)],
    ));

    ui.add_space(theme::SUBSECTION_GAP);
    match reading.newest_local {
        Some(at) => ui.label(trf(
            "Newest local snapshot: {when}",
            &[("when", &when(now, at))],
        )),
        None => ui.label(tr("Newest local snapshot: none found")),
    };
    theme::hint(
        ui,
        tr("This is the time recorded in the local snapshot inventory. It is not when a backup finished and does not show that the snapshot can be restored."),
    );

    ui.add_space(theme::SUBSECTION_GAP);
    match reading.remote_verified {
        Some(at) => ui.label(trf(
            "Last remote verification: {when}",
            &[("when", &when(now, at))],
        )),
        None => ui.label(tr("Last remote verification: none recorded")),
    };
    theme::hint(
        ui,
        tr("A recovery check of the remote copy, made at that time. It is history: it does not show the remote copy is intact now."),
    );
    if claims {
        let coverage = reading.remote();
        if coverage == Coverage::Covers {
            ui.label(remote_sentence(coverage));
        } else {
            warn(ui, remote_sentence(coverage));
        }
    }

    ui.add_space(theme::SUBSECTION_GAP);
    match reading.rehearsed {
        Some(at) => ui.label(trf(
            "Last restore drill: {when}",
            &[("when", &when(now, at))],
        )),
        None => ui.label(tr("Last restore drill: none recorded")),
    };
    theme::hint(
        ui,
        tr("A real restore of plaintext files, made at that time. It does not guarantee that a future restore will work."),
    );
    if claims {
        let coverage = reading.drill();
        if coverage == Coverage::Covers {
            ui.label(drill_sentence(coverage));
        } else {
            warn(ui, drill_sentence(coverage));
        }
    }

    ui.separator();
    theme::hint(
        ui,
        tr("This result is for this session only. Querying again replaces it. Nothing is saved, logged or sent."),
    );
}
