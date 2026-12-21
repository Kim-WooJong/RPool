//! Wording of the health card: fixed, content-free sentences for one verified
//! reading. No path, ID or command message is ever shown, and nothing says
//! "healthy": the text only states which recorded checks cover which snapshot.

use super::super::text;
use super::flow::{utc, Headline, Reading, Standing};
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

/// Only a latest record dated before the newest snapshot proves that no record
/// of its kind covers it. Otherwise an earlier record is simply not visible, so
/// the sentence must not say "never".
fn remote_sentence(standing: Standing) -> &'static str {
    match standing {
        Standing::Covers => tr("Remote verification covers the newest local snapshot."),
        Standing::Older => tr("The latest remote verification was recorded before the newest local snapshot existed, so it cannot cover it. These records do not show the newest snapshot as verified remotely."),
        Standing::Other => tr("The latest remote verification is not recorded as covering the newest local snapshot: it may be for another snapshot, or the newest one cannot be told apart. Earlier records are not listed here, so these records do not show the newest snapshot as verified remotely."),
        Standing::NoRecord => tr("No remote verification is recorded in this evidence folder, so this status cannot show that the remote copy was verified."),
    }
}

fn drill_sentence(standing: Standing) -> &'static str {
    match standing {
        Standing::Covers => tr("The restore drill covers the newest local snapshot."),
        Standing::Older => tr("The latest restore drill was recorded before the newest local snapshot existed, so it cannot cover it. These records do not show the newest snapshot as rehearsed."),
        Standing::Other => tr("The latest restore drill is not recorded as covering the newest local snapshot: it may be for another snapshot, or the newest one cannot be told apart. Earlier drills are not listed here, so these records do not show the newest snapshot as rehearsed."),
        Standing::NoRecord => tr("No restore drill is recorded in this evidence folder, so this status cannot show that any restore was rehearsed."),
    }
}

/// The one concrete action that closes a restore-drill gap. This card never
/// starts it: it names the operator command and then asks for a new query.
fn drill_step(standing: Standing) -> Option<&'static str> {
    match standing {
        Standing::Covers => None,
        Standing::Older => Some(tr("No restore drill in these records covers the newest snapshot. Do not rerun it blindly: first compare the exact snapshot ID, evidence folder and key with the original output. If that is unclear, do not retry. This card starts nothing.")),
        Standing::Other => Some(tr("The latest restore drill may be for another snapshot. First compare the exact snapshot IDs, evidence folder and key with the original output; two snapshots can share the newest time, so times alone do not settle it. If unclear, do not retry. This card starts nothing.")),
        Standing::NoRecord => Some(tr("No restore drill is recorded here. If you think one was done, first compare the evidence folder and key with the original output. If unclear, do not retry. This card starts nothing.")),
    }
}

/// The same for a remote-verification gap. Remote verification is a separate
/// check of the remote copy and exists only in developer builds.
fn remote_step(standing: Standing) -> Option<&'static str> {
    match standing {
        Standing::Covers => None,
        Standing::Older => Some(tr("No remote verification in these records covers the newest snapshot. First compare the exact snapshot ID, evidence folder and key with the original output; if unclear, do not retry. The remote check is not available in downloads and is separately gated.")),
        Standing::Other => Some(tr("The latest remote verification may be for another snapshot. First compare the exact snapshot IDs, evidence folder and key with the original output; two snapshots can share the newest time, so times alone do not settle it. If unclear, do not retry. The remote check is not available in downloads and is separately gated.")),
        Standing::NoRecord => Some(tr("No remote verification is recorded here. If you think one was done, first compare the evidence folder and key with the original output. If unclear, do not retry. The remote check is not available in downloads and is separately gated.")),
    }
}

fn step(ui: &mut egui::Ui, text: &str) {
    ui.label(trf("Next step: {step}", &[("step", &text)]));
}

/// What to do next, by headline. A reading that is too old only says to query
/// again (see the headline), so it adds nothing here.
fn next_steps(ui: &mut egui::Ui, reading: &Reading, headline: Headline) {
    match headline {
        Headline::Stale => {}
        Headline::NoSnapshot => step(
            ui,
            tr("Check that the local repository folder is the one you back up to, then query again. Nothing can be verified or rehearsed without a snapshot."),
        ),
        Headline::Covered => step(
            ui,
            tr("After the next backup, query again to see whether these records still cover the newest snapshot. These records are history."),
        ),
        Headline::Gap => {
            // The local restore drill needs no remote, so it comes first.
            if let Some(text) = drill_step(reading.drill_standing()) {
                step(ui, text);
            }
            if let Some(text) = remote_step(reading.remote_standing()) {
                step(ui, text);
            }
            theme::hint(
                ui,
                tr("These are two separate checks. A restore drill uses the local repository and says nothing about the remote copy. A remote verification does not restore plaintext files. Neither replaces the other."),
            );
        }
    }
}

/// Shown under a time that comes from the latest record of its kind.
fn latest_hint(ui: &mut egui::Ui) {
    theme::hint(
        ui,
        tr("This is when the latest record was made, not the time of the snapshot it covers. Only the latest record is shown, so earlier ones are not visible here."),
    );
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
    if reading.remote_verified.is_some() {
        latest_hint(ui);
    }
    if claims {
        let standing = reading.remote_standing();
        if standing == Standing::Covers {
            ui.label(remote_sentence(standing));
        } else {
            warn(ui, remote_sentence(standing));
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
    if reading.rehearsed.is_some() {
        latest_hint(ui);
    }
    if claims {
        let standing = reading.drill_standing();
        if standing == Standing::Covers {
            ui.label(drill_sentence(standing));
        } else {
            warn(ui, drill_sentence(standing));
        }
    }

    ui.separator();
    if headline != Headline::Stale {
        next_steps(ui, reading, headline);
        ui.separator();
    }
    theme::hint(
        ui,
        tr("This result is for this session only. Querying again replaces it. Nothing is saved, logged or sent."),
    );
}
