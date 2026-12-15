//! Result view of the backup check receipts: what the recorded read
//! verifications and restore drills actually prove, and what they do not.

use super::assess::{self, Age, Proof};
use super::report::{Receipt, ReceiptKind, ReceiptList, ReceiptOutcome};
use super::request::{self, Key};
use super::slot::{self, Slot};
use super::text;
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use crate::gui::widgets::{status_badge, StatusTone};
use eframe::egui;

pub(super) fn show(
    ui: &mut egui::Ui,
    receipts: &Slot<ReceiptList>,
    attempt: &Slot<Option<Receipt>>,
    key: &Key,
    now: u64,
) {
    for err in [receipts.err(), attempt.err()].into_iter().flatten() {
        slot::show_failure(ui, err, now, receipts.ok().is_some());
    }
    let Some(stored) = receipts.ok() else {
        if receipts.err().is_none() && !receipts.running() {
            theme::hint(ui, tr("Receipts are read from local files only; no storage is contacted. Enter the backup name and load them."));
        }
        return;
    };
    if stored.key != *key {
        let (_, color) = theme::warning_colors(ui.visuals().dark_mode);
        ui.label(
            egui::RichText::new(trf(
                "This result is for {reason}, not the current selection. It is not used in the summary.",
                &[("reason", &request::mismatch_reason(&stored.key, key))],
            ))
            .color(color),
        );
    }
    ui.small(trf("Loaded {age}", &[("age", &text::age(now, stored.finished_unix))]));
    let list = &stored.data;
    let ev = assess::evidence(&list.receipts, now);
    proof_block(
        ui,
        tr("Read verification"),
        tr("Proves that every payload could be read back and matched its hash. It does not restore anything."),
        ev.verify,
        (assess::VERIFY_FRESH_SECS, assess::VERIFY_AGING_SECS),
        tr("No successful read verification is recorded."),
        now,
    );
    proof_block(
        ui,
        tr("Restore drill"),
        tr("Restored a snapshot into a new folder and compared every file with the index. This is the only check here that proves a real restore."),
        ev.drill,
        (assess::DRILL_FRESH_SECS, assess::DRILL_AGING_SECS),
        tr("No restore drill is recorded."),
        now,
    );
    ui.separator();
    ui.label(egui::RichText::new(tr("Last attempt")).strong());
    match attempt.ok() {
        Some(stored_attempt) => match &stored_attempt.data {
            Some(last) => attempt_line(ui, last, &ev, now),
            None => theme::hint(ui, tr("No attempt is recorded.")),
        },
        None => theme::hint(ui, tr("The last attempt was not loaded.")),
    }
    if ev.untrusted > 0 {
        ui.small(trf(
            "{n} receipts with impossible times were ignored. Check this PC's clock.",
            &[("n", &ev.untrusted)],
        ));
    }
    if list.skipped > 0 {
        ui.small(trf(
            "{n} receipt lines were unreadable or of an unknown kind and were skipped.",
            &[("n", &list.skipped)],
        ));
    }
    ui.collapsing(trf("Recent receipts ({n})", &[("n", &list.receipts.len())]), |ui| {
        for receipt in &list.receipts {
            ui.small(trf(
                "{kind} · {outcome} · {age} · {snapshot}",
                &[
                    ("kind", &kind_text(receipt.kind)),
                    ("outcome", &outcome_text(receipt.outcome)),
                    ("age", &text::age(now, receipt.finished_unix)),
                    ("snapshot", &text::short(receipt.snapshot.as_deref().unwrap_or("-"), 28)),
                ],
            ));
        }
    });
    theme::hint(
        ui,
        tr("Receipts are local, unsigned bookkeeping. They say nothing about parity shards, all index replicas or the original files, and deleting them only makes a check look missing."),
    );
}

fn kind_text(kind: ReceiptKind) -> &'static str {
    match kind {
        ReceiptKind::Verify => tr("Read verification"),
        ReceiptKind::RestoreDrill => tr("Restore drill"),
        ReceiptKind::Unknown => tr("Unknown check"),
    }
}

fn outcome_text(outcome: ReceiptOutcome) -> &'static str {
    match outcome {
        ReceiptOutcome::Ok => tr("passed"),
        ReceiptOutcome::Failed => tr("failed"),
        ReceiptOutcome::Unknown => tr("unknown"),
    }
}

fn proof_block(
    ui: &mut egui::Ui,
    heading: &str,
    meaning: &str,
    proof: Option<Proof<'_>>,
    (fresh, aging): (u64, u64),
    missing: &str,
    now: u64,
) {
    ui.separator();
    ui.label(egui::RichText::new(heading).strong());
    theme::hint(ui, meaning);
    let Some(proof) = proof else {
        ui.horizontal_wrapped(|ui| {
            status_badge(ui, tr("None recorded"), StatusTone::Warning);
            ui.label(missing);
        });
        return;
    };
    let receipt = proof.receipt;
    ui.horizontal_wrapped(|ui| {
        match assess::grade(proof.age, fresh, aging) {
            Age::Fresh => status_badge(ui, tr("Recent"), StatusTone::Success),
            Age::Aging => status_badge(ui, tr("Aging"), StatusTone::Warning),
            Age::Stale => status_badge(ui, tr("Old"), StatusTone::Warning),
        }
        ui.label(text::age(now, receipt.finished_unix));
    });
    if let Some(snapshot) = &receipt.snapshot {
        ui.small(trf("Snapshot {id}", &[("id", &text::clean(snapshot, 80))]));
    }
    let counts = [receipt.files, receipt.directories, receipt.unique_blobs];
    if counts.iter().all(Option::is_some) {
        ui.small(trf(
            "{files} files · {dirs} folders · {blobs} unique blobs",
            &[
                ("files", &receipt.files.unwrap_or(0)),
                ("dirs", &receipt.directories.unwrap_or(0)),
                ("blobs", &receipt.unique_blobs.unwrap_or(0)),
            ],
        ));
    }
    if let Some(bytes) = receipt.logical_bytes {
        ui.small(trf("Logical size {size}", &[("size", &crate::presentation::format_bytes(bytes))]));
    }
    if let Some(digest) = &receipt.inventory_digest {
        ui.small(trf("Inventory digest {id}", &[("id", &text::short(digest, 16))]));
    }
    if let Some(target) = &receipt.target_id {
        ui.small(trf("Restore target label {id}", &[("id", &text::short(target, 16))]));
    }
}

fn attempt_line(ui: &mut egui::Ui, last: &Receipt, ev: &assess::Evidence<'_>, now: u64) {
    let failed = last.outcome == ReceiptOutcome::Failed;
    ui.horizontal_wrapped(|ui| {
        status_badge(
            ui,
            outcome_text(last.outcome),
            if failed { StatusTone::Error } else { StatusTone::Success },
        );
        ui.label(trf(
            "{kind} · {age}",
            &[("kind", &kind_text(last.kind)), ("age", &text::age(now, last.finished_unix))],
        ));
    });
    if failed {
        let stage = text::short(last.stage.as_deref().unwrap_or("?"), 24);
        ui.small(trf("Stopped at stage {stage}", &[("stage", &stage)]));
        if assess::attempt_blocks(last, ev) {
            ui.small(tr("This attempt is newer than the proof above, which may no longer reflect reality."));
        }
    }
}
