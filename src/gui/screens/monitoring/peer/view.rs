//! Drawing of the card's parts. Every text is wrapped for translation; no
//! entry, key, offer or receipt is ever written anywhere but to the screen,
//! and the underlying errors of an operation are never shown.
use super::inputs::{self, Inputs, Problem, Tool, MAX_TRANSFER};
use super::{editor_id, Note};
use crate::gui::i18n::{relative_age, tr, trf};
use crate::gui::theme;
use crate::peer::{Action, Request, ResultView};
use eframe::egui;
use std::time::Duration;

pub(super) fn warn(ui: &mut egui::Ui, text: &str) {
    let (_, color) = theme::warning_colors(ui.visuals().dark_mode);
    ui.label(egui::RichText::new(text).color(color));
}

/// The standing statements of the card.
pub(super) fn intro(ui: &mut egui::Ui) {
    warn(
        ui,
        tr("Everything here is manual and local. Offers and receipts are text you copy and carry to the other PC yourself. Nothing is sent over a network, and no device is trusted automatically."),
    );
    theme::hint(
        ui,
        tr("The private key file must NEVER be shared, copied to the other PC or pasted anywhere. Only public keys are exchanged, and the other PC's public key must reach you through a separate channel you trust."),
    );
    theme::hint(
        ui,
        tr("Only folder metadata is compared, not file contents, and nothing is switched over atomically. The workspace must be an existing physical workspace on this PC whose mount is stopped."),
    );
    theme::hint(
        ui,
        tr("Entries stay in memory for this session only and are never logged or saved. They are wiped when you close this card, leave this screen or when the running mounts change."),
    );
}

/// What the selected tab does, in one or two sentences.
pub(super) fn purpose(ui: &mut egui::Ui, tool: Tool) {
    let text = match tool {
        Tool::Key => tr("Shows the public key of this PC's key file, or creates a NEW key file. Create the key once on each PC, then exchange only the public keys."),
        Tool::Offer => tr("On the issuing PC: signs an offer that describes the metadata this PC currently sees for the folder. You then carry the offer to the other PC yourself."),
        Tool::Acknowledge => tr("On the receiving PC: signs a receipt for the pasted offer, based on the metadata this PC currently sees for the folder. You then carry the receipt back yourself."),
        Tool::Verify => tr("On the issuing PC: checks the pasted receipt against your own original offer and re-reads your folder view to confirm it is unchanged. Nothing is signed."),
    };
    ui.label(text);
}

fn field(ui: &mut egui::Ui, name: &'static str, label: &str, value: &mut String, hint: &str) {
    ui.label(label);
    ui.add(
        egui::TextEdit::singleline(value)
            .id(editor_id(name))
            .desired_width(f32::INFINITY)
            .char_limit(MAX_TRANSFER + 1)
            .hint_text(hint.to_owned()),
    );
}

fn transfer(ui: &mut egui::Ui, name: &'static str, label: &str, value: &mut String, hint: &str) {
    ui.label(label);
    ui.add(
        egui::TextEdit::multiline(value)
            .id(editor_id(name))
            .font(egui::TextStyle::Monospace)
            .desired_rows(3)
            .desired_width(f32::INFINITY)
            .char_limit(MAX_TRANSFER + 1)
            .hint_text(hint.to_owned()),
    );
    let count = value.chars().count();
    theme::hint(
        ui,
        &trf(
            "{n} of {max} characters",
            &[("n", &count), ("max", &MAX_TRANSFER)],
        ),
    );
}

/// The text boxes the selected tab needs.
pub(super) fn fields(ui: &mut egui::Ui, tool: Tool, inputs: &mut Inputs) {
    field(
        ui,
        "key_file",
        tr("Private key file"),
        &mut inputs.key_file,
        tr("Absolute path on this PC. A new key needs a file that does not exist yet. This file is never shared."),
    );
    if tool == Tool::Key {
        return;
    }
    field(
        ui,
        "workspace",
        tr("Stopped workspace folder"),
        &mut inputs.workspace,
        tr("Absolute path of the existing physical workspace on this PC"),
    );
    field(
        ui,
        "pool",
        tr("Pool name"),
        &mut inputs.pool,
        tr("Exact pool name"),
    );
    field(
        ui,
        "folder",
        tr("Folder in the pool"),
        &mut inputs.folder,
        tr("Logical folder path inside the pool, not the pool root"),
    );
    field(
        ui,
        "absent",
        tr("Former path (optional)"),
        &mut inputs.absent,
        tr("Logical path that must no longer exist; leave empty if there is none"),
    );
    field(
        ui,
        "peer_key",
        tr("Other PC's public key"),
        &mut inputs.peer_key,
        tr("64 lowercase hexadecimal characters, received through a separate trusted channel"),
    );
    match tool {
        Tool::Acknowledge => transfer(
            ui,
            "offer",
            tr("Offer received from the other PC"),
            &mut inputs.offer,
            tr("Paste the offer text exactly as received"),
        ),
        Tool::Verify => {
            transfer(
                ui,
                "offer",
                tr("Your original offer"),
                &mut inputs.offer,
                tr("Paste the offer you created, exactly as you created it"),
            );
            transfer(
                ui,
                "receipt",
                tr("Receipt received from the other PC"),
                &mut inputs.receipt,
                tr("Paste the receipt text exactly as received"),
            );
        }
        Tool::Key | Tool::Offer => {}
    }
}

/// The first entry that cannot be used yet.
pub(super) fn problem(ui: &mut egui::Ui, problem: Problem) {
    warn(
        ui,
        match problem {
            Problem::KeyFile => tr("Enter the absolute path of the key file."),
            Problem::Workspace => tr("Enter the absolute path of the stopped workspace folder."),
            Problem::Pool => tr("Enter the exact pool name."),
            Problem::Folder => tr("Enter a logical folder inside the pool; the pool root is not allowed."),
            Problem::Absent => tr("The former path must be a logical path that differs from the folder and is not the pool root, or be left empty."),
            Problem::PeerKey => tr("The other PC's public key must be exactly 64 lowercase hexadecimal characters."),
            Problem::Offer => tr("Paste the offer text: one line, at most 4096 characters."),
            Problem::Receipt => tr("Paste the receipt text: one line, at most 4096 characters."),
        },
    );
}

/// Label and value of every entry the request carries. Pasted texts appear
/// only as length and fingerprint.
pub(super) fn operation_lines(request: &Request) -> Vec<(&'static str, String)> {
    let mut lines = vec![(tr("Key file"), request.key_file.display().to_string())];
    if matches!(request.action, Action::Create | Action::Public) {
        return lines;
    }
    lines.push((
        tr("Workspace folder"),
        request.workspace.display().to_string(),
    ));
    lines.push((tr("Pool"), request.pool.clone()));
    lines.push((tr("Folder in the pool"), request.folder.clone()));
    if let Some(absent) = &request.absent {
        lines.push((tr("Former path (must be absent)"), absent.clone()));
    }
    lines.push((tr("Other PC's public key"), request.peer_key.clone()));
    if !request.offer.is_empty() {
        let label = if request.action == Action::Acknowledge {
            tr("Offer received")
        } else {
            tr("Your original offer")
        };
        lines.push((label, pasted(&request.offer)));
    }
    if !request.receipt.is_empty() {
        lines.push((tr("Receipt received"), pasted(&request.receipt)));
    }
    lines
}

fn pasted(text: &str) -> String {
    trf(
        "{n} characters · fingerprint {fp}",
        &[
            ("n", &text.chars().count()),
            ("fp", &inputs::fingerprint(text)),
        ],
    )
}

/// The exact operation that the next click would start.
pub(super) fn operation(ui: &mut egui::Ui, request: &Request) {
    ui.label(egui::RichText::new(tr("This exact operation will be started")).strong());
    for (label, value) in operation_lines(request) {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(format!("{label}:")).strong());
            ui.label(value);
        });
    }
}

/// Text of the separate confirmation (Key, Create offer, Acknowledge).
pub(super) fn consent(tool: Tool) -> &'static str {
    match tool {
        Tool::Key => tr("I approve creating a NEW private key file at exactly the path shown above, and I will never share that file."),
        Tool::Offer => tr("I approve signing an offer with my key file for exactly the entries shown above."),
        Tool::Acknowledge => tr("I approve signing a receipt with my key file for exactly the entries and the pasted offer shown above."),
        Tool::Verify => "",
    }
}

/// Label of the tab's main button.
pub(super) fn button(tool: Tool) -> &'static str {
    match tool {
        Tool::Key => tr("Create key file"),
        Tool::Offer => tr("Create signed offer"),
        Tool::Acknowledge => tr("Sign receipt"),
        Tool::Verify => tr("Verify receipt"),
    }
}

pub(super) fn running(ui: &mut egui::Ui, elapsed: Duration, stale: bool) {
    ui.horizontal_wrapped(|ui| {
        ui.spinner();
        ui.label(trf("Working… {secs}s", &[("secs", &elapsed.as_secs())]));
    });
    theme::hint(
        ui,
        tr("Once started this cannot be cancelled. Keep the application open until it ends."),
    );
    if stale {
        warn(
            ui,
            tr("This operation was started for entries you changed or left. Its result will not be shown."),
        );
    }
}

/// A content-free message about an operation without a result; true when cleared.
pub(super) fn note(ui: &mut egui::Ui, note: Note) -> bool {
    let text = match note {
        Note::NotStarted => tr("The operation could not be started, so nothing was done."),
        Note::Failed(Action::Create) => tr("Creating the key file did not complete. The underlying message is not shown. Check the path, then use Show public key to see whether the key file exists."),
        Note::Failed(_) => tr("The operation was refused or failed. The underlying message is not shown. Check every entry, that the workspace mount is stopped and that the key file is yours, then try again."),
        Note::Lost(Action::Create) => tr("Creating the key file ended without a report, so the outcome is unconfirmed. Use Show public key to see whether the key file exists."),
        Note::Lost(_) => tr("The operation ended without a report, so its outcome is unconfirmed. Nothing is shown; run it again if needed."),
        Note::Detached(Action::Create) => tr("A key creation finished after you changed or left its entries. Its result is not shown. Use Show public key to see whether the key file exists."),
        Note::Detached(_) => tr("An earlier operation finished after you changed or left its entries. Its result was discarded and is not shown."),
    };
    ui.separator();
    warn(ui, text);
    ui.small_button(tr("Clear")).clicked()
}

fn readonly(ui: &mut egui::Ui, name: &'static str, text: &str, rows: usize) {
    let mut shown = text;
    ui.add(
        egui::TextEdit::multiline(&mut shown)
            .id(editor_id(name))
            .font(egui::TextStyle::Monospace)
            .desired_rows(rows)
            .desired_width(f32::INFINITY),
    );
}

/// The result of an operation, bound to the request it came from. Copying
/// happens only on a click. True when dismissed.
pub(super) fn result(ui: &mut egui::Ui, request: &Request, result: &ResultView) -> bool {
    let (title, key_label) = match request.action {
        Action::Create => (tr("Key file created"), tr("This PC's public key")),
        Action::Public => (tr("Public key of this key file"), tr("This PC's public key")),
        Action::Offer => (tr("Signed offer created"), tr("Public key in this result")),
        Action::Acknowledge => (tr("Signed receipt created"), tr("Public key in this result")),
        Action::Verify => (tr("Receipt verified"), tr("Public key in this result")),
    };
    ui.separator();
    ui.label(egui::RichText::new(title).strong());
    ui.label(key_label);
    readonly(ui, "result_key", &result.public_key, 1);
    if ui.small_button(tr("Copy public key")).clicked() {
        ui.ctx().copy_text(result.public_key.clone());
    }
    if let Some(message) = &result.message {
        let (label, copy) = match request.action {
            Action::Offer => (tr("Offer text"), Some(tr("Copy offer"))),
            Action::Acknowledge => (tr("Receipt text"), Some(tr("Copy receipt"))),
            _ => (tr("Result text"), None),
        };
        ui.label(label);
        readonly(ui, "result_text", message, 4);
        if let Some(copy) = copy {
            if ui.small_button(copy).clicked() {
                ui.ctx().copy_text(message.clone());
            }
        }
    }
    if let Some(files) = result.files {
        ui.label(trf("Files in the folder view: {n}", &[("n", &files)]));
    }
    if let Some(folders) = result.folders {
        ui.label(trf("Folders in the folder view: {n}", &[("n", &folders)]));
    }
    if let Some(observed) = result.observed_unix {
        ui.label(trf(
            "Observed: {age}",
            &[("age", &relative_age(observed))],
        ));
    }
    theme::hint(
        ui,
        match request.action {
            Action::Create => tr("Send only the public key to the other PC, through a channel you trust. The private key file stays on this PC and is never shared."),
            Action::Public => tr("Compare it with the key the other PC shows, using a channel other than this screen."),
            Action::Offer => tr("Carry this offer to the other PC yourself and keep a copy: you need the same offer to verify the receipt later. It is signed and public, not a password. Copying puts it on the system clipboard. It is discarded when you leave this screen."),
            Action::Acknowledge => tr("Carry this receipt back to the issuing PC yourself. It is signed and public, not a password, and it does not trust or change anything by itself. Copying puts it on the system clipboard."),
            Action::Verify => tr("The receipt matches your offer and your folder view was unchanged when re-checked. This does not trust the other PC automatically, copies no file content and switches nothing over."),
        },
    );
    ui.small_button(tr("Clear")).clicked()
}
