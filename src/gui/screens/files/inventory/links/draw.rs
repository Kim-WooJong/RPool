//! Drawing of the file links browser. Nothing here starts a call: every
//! click becomes one [`Act`] that `Panel::apply` checks and runs.

use super::path::{
    file_name, norm, present_id, safe, seed, short, show_id, Check, Issue, MAX_ALIAS,
};
use super::{
    state, Act, Basis, Job, Kind, Loaded, Mode, MoveDraft, Nav, Notice, Panel, Plan, Review, State,
};
use crate::collections::links::{Item, View};
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use eframe::egui;

/// Height of one listing row (two text lines).
const ROW_HEIGHT: f32 = 40.0;

impl Panel {
    pub(super) fn paint(
        &mut self,
        ui: &mut egui::Ui,
        pool: &str,
        selection: &Option<(String, String)>,
        blocked: bool,
    ) -> Option<Act> {
        let mut act = None;
        let dark = ui.visuals().dark_mode;
        let warn = theme::warning_colors(dark).1;
        let Panel {
            loaded,
            job,
            nav,
            alias,
            fixed,
            mode,
            notice,
            generation,
            alias_check,
            move_check,
            ..
        } = self;
        let usable = job.is_none() && !blocked;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            header(ui, pool, usable, &mut act);
            status(ui, job.as_ref(), *generation);
            if blocked {
                ui.colored_label(
                    warn,
                    tr("File link actions are blocked right now. Finish the running task or refresh Explorer, then try again."),
                );
            }
            notice_line(ui, notice.as_ref(), warn, &mut act);
            let Some(loaded) = loaded.as_mut() else {
                if job.is_none() {
                    theme::hint(ui, tr("Not loaded. Refresh to show the links."));
                }
                return;
            };
            if loaded.view.pending > 0 {
                pending_banner(ui, loaded.view.pending, usable, warn, &mut act);
                if let Mode::Review(review) = &*mode {
                    review_card(ui, pool, review, usable, &mut act);
                }
                return;
            }
            create_section(
                ui,
                selection,
                alias,
                fixed,
                alias_check,
                &loaded.view,
                &nav.cwd,
                usable,
                warn,
                &mut act,
            );
            match mode {
                Mode::Browse => {}
                Mode::Move(draft) => {
                    move_editor(ui, draft, move_check, &loaded.view, usable, warn, &mut act)
                }
                Mode::Review(review) => review_card(ui, pool, review, usable, &mut act),
            }
            browser(ui, loaded, nav, usable, warn, &mut act);
        });
        act
    }
}

fn header(ui: &mut egui::Ui, pool: &str, usable: bool, act: &mut Option<Act>) {
    ui.horizontal(|ui| {
        ui.strong(trf("File links of {pool}", &[("pool", &safe(pool, 80))]));
        if ui
            .add_enabled(usable, egui::Button::new(tr("Refresh")))
            .clicked()
        {
            *act = Some(Act::Refresh);
        }
        if ui.button(tr("Close")).clicked() {
            *act = Some(Act::Close);
        }
    });
    theme::hint(
        ui,
        tr("A link is a named shortcut to a file. A link that follows its file keeps working only through moves and edits that compatible clients of the same generation can verify; a fixed link names one exact published revision. A link is not a copy and adds no retention or protection. Removing a link never changes or deletes the source file."),
    );
}

fn mode_label(follow: bool) -> &'static str {
    if follow {
        tr("Follows the file")
    } else {
        tr("Fixed version")
    }
}

/// What following does and does not do. Shown wherever a mode is chosen or
/// reviewed, so the claim never goes beyond what is verified.
fn follow_note() -> &'static str {
    tr("The link follows this file through moves and content-successor edits that compatible clients of the same generation can verify. A deleted and recreated file, a different file, or a change that cannot be verified is not followed; the link then says its target is not confirmed. Nothing is guessed.")
}

fn fixed_note() -> &'static str {
    tr("The link names exactly this published revision at this path. It does not follow moves or edits.")
}

fn status(ui: &mut egui::Ui, job: Option<&Job>, generation: u64) {
    let Some(job) = job else {
        return;
    };
    let text = if job.generation != generation {
        tr("Waiting for an earlier file link task to finish…")
    } else {
        match job.kind {
            Kind::Load => tr("Loading file links…"),
            Kind::Resolve { .. } => tr("Checking the current file…"),
            Kind::Write(_) => tr("Saving the change. Do not retry until it finishes."),
        }
    };
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(text);
    });
}

fn notice_line(
    ui: &mut egui::Ui,
    notice: Option<&Notice>,
    warn: egui::Color32,
    act: &mut Option<Act>,
) {
    let Some(notice) = notice else {
        return;
    };
    ui.horizontal_wrapped(|ui| {
        let text = egui::RichText::new(notice.text.as_str());
        ui.label(if notice.warn { text.color(warn) } else { text });
        if ui.small_button("×").on_hover_text(tr("Close")).clicked() {
            *act = Some(Act::Dismiss);
        }
    });
}

fn pending_banner(
    ui: &mut egui::Ui,
    pending: usize,
    usable: bool,
    warn: egui::Color32,
    act: &mut Option<Act>,
) {
    ui.colored_label(
        warn,
        trf("{n} link changes are incomplete.", &[("n", &pending)]),
    );
    theme::hint(
        ui,
        tr("Links cannot be listed or changed until the incomplete changes are repaired. Refresh checks again; repair only runs when you confirm it."),
    );
    if ui
        .add_enabled(usable, egui::Button::new(tr("Repair links…")))
        .on_disabled_hover_text(tr(
            "Unavailable while another task runs or Explorer is blocked.",
        ))
        .clicked()
    {
        *act = Some(Act::Repair);
    }
}

fn issue_text(issue: Issue) -> &'static str {
    match issue {
        Issue::Empty => tr("Enter a link path such as Research/Links/report.pdf."),
        Issue::Shape => tr("Use a relative path without empty parts, “.” or “..”, and without control characters, backslashes or a leading or trailing “/”."),
        Issue::Long => tr("The path or one of its parts is too long."),
        Issue::Used => tr("A link already uses this path."),
        Issue::Overlap => tr("This path overlaps an existing link or folder of links."),
        Issue::Unchanged => tr("Enter a different path."),
    }
}

fn verdict_line(ui: &mut egui::Ui, issue: Issue, warn: egui::Color32) {
    if issue == Issue::Empty {
        theme::hint(ui, issue_text(issue));
    } else {
        ui.colored_label(warn, issue_text(issue));
    }
}

#[allow(clippy::too_many_arguments)]
fn create_section(
    ui: &mut egui::Ui,
    selection: &Option<(String, String)>,
    alias: &mut String,
    fixed: &mut bool,
    check: &mut Check,
    view: &View,
    cwd: &str,
    writable: bool,
    warn: egui::Color32,
    act: &mut Option<Act>,
) {
    ui.add_space(theme::SUBSECTION_GAP);
    ui.strong(tr("New link"));
    let Some((original, revision)) = selection else {
        theme::hint(
            ui,
            tr("Creating a link needs exactly one selected published file in Explorer."),
        );
        return;
    };
    ui.label(trf(
        "Selected file: /{path} (revision {revision})",
        &[
            ("path", &safe(norm(original), 200)),
            ("revision", &short(revision)),
        ],
    ));
    ui.horizontal_wrapped(|ui| {
        ui.label(tr("Link mode"));
        let follow = ui
            .add_enabled(
                writable,
                egui::RadioButton::new(!*fixed, tr("Follow the file (recommended)")),
            )
            .on_hover_text(follow_note())
            .clicked();
        let fix = ui
            .add_enabled(
                writable,
                egui::RadioButton::new(*fixed, tr("Fixed version")),
            )
            .on_hover_text(fixed_note())
            .clicked();
        if follow {
            *fixed = false;
        } else if fix {
            *fixed = true;
        }
    });
    theme::hint(ui, if *fixed { fixed_note() } else { follow_note() });
    ui.horizontal_wrapped(|ui| {
        ui.label(tr("Link path"));
        ui.add_enabled(
            writable,
            egui::TextEdit::singleline(alias)
                .hint_text(tr("Folder/name, for example Research/Links/report.pdf"))
                .char_limit(MAX_ALIAS + 1)
                .desired_width(320.0),
        );
        if ui
            .add_enabled(writable, egui::Button::new(tr("Use the open folder")))
            .clicked()
        {
            *alias = seed(cwd, original);
        }
    });
    let verdict = check.get(view, alias, None);
    if let Err(issue) = verdict {
        verdict_line(ui, issue, warn);
    }
    if ui
        .add_enabled(
            writable && verdict.is_ok(),
            egui::Button::new(tr("Review new link…")),
        )
        .on_hover_text(tr("Nothing is created until you confirm the review."))
        .clicked()
    {
        *act = Some(Act::Create);
    }
}

fn move_editor(
    ui: &mut egui::Ui,
    draft: &mut MoveDraft,
    check: &mut Check,
    view: &View,
    writable: bool,
    warn: egui::Color32,
    act: &mut Option<Act>,
) {
    let competing = view
        .items
        .iter()
        .find(|item| item.id == draft.id)
        .is_some_and(|item| item.conflict || item.paths.len() > 1);
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong(if competing {
            tr("Resolve competing paths")
        } else {
            tr("Move link")
        });
        let mut chosen = None;
        for path in &draft.paths {
            ui.horizontal_wrapped(|ui| {
                ui.monospace(format!("/{}", safe(norm(path), 300)));
                if competing && ui.small_button(tr("Use this path")).clicked() {
                    chosen = Some(norm(path).to_owned());
                }
            });
        }
        if let Some(path) = chosen {
            draft.alias = path;
        }
        if competing {
            theme::hint(
                ui,
                tr("Several paths name this link. One update keeps the path you choose and replaces the others."),
            );
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(tr("New path"));
            ui.add_enabled(
                writable,
                egui::TextEdit::singleline(&mut draft.alias)
                    .hint_text(tr("Folder/name, for example Research/Links/report.pdf"))
                    .char_limit(MAX_ALIAS + 1)
                    .desired_width(320.0),
            );
        });
        let mut verdict = check.get(view, &draft.alias, Some(draft.id.as_str()));
        if verdict.is_ok()
            && !competing
            && draft
                .paths
                .first()
                .is_some_and(|path| norm(path) == draft.alias.trim())
        {
            verdict = Err(Issue::Unchanged);
        }
        if let Err(issue) = verdict {
            verdict_line(ui, issue, warn);
        }
        ui.horizontal(|ui| {
            if ui
                .add_enabled(writable && verdict.is_ok(), egui::Button::new(tr("Review move…")))
                .clicked()
            {
                *act = Some(Act::ReviewMove);
            }
            if ui.button(tr("Cancel")).clicked() {
                *act = Some(Act::Cancel);
            }
        });
    });
}

fn line(ui: &mut egui::Ui, label: &str, value: String) {
    ui.horizontal_wrapped(|ui| {
        ui.weak(label);
        ui.monospace(value);
    });
}

fn target_line(ui: &mut egui::Ui, label: &str, original: &str, revision: &str) {
    line(
        ui,
        label,
        format!("/{}  ·  {}", safe(norm(original), 300), short(revision)),
    );
}

/// The mode, optional File ID and target of a listed link as it was shown.
fn basis_lines(ui: &mut egui::Ui, original: &str, revision: &str, basis: &Basis) {
    line(ui, tr("Link mode"), mode_label(basis.follow).to_owned());
    if let Some(id) = &basis.file_id {
        line(ui, tr("File ID"), show_id(id));
    }
    let label = match (basis.follow, basis.current) {
        (false, _) => tr("Source file"),
        (true, true) => tr("Current target"),
        (true, false) => tr("Last known target"),
    };
    target_line(ui, label, original, revision);
    if basis.follow && !basis.current {
        theme::hint(ui, unverified_note());
    }
}

fn unverified_note() -> &'static str {
    tr("The current target of this link cannot be confirmed. It may be ambiguous, missing, deleted and recreated, or changed in a way that cannot be verified. Nothing is guessed; the last known file is shown.")
}

fn review_card(
    ui: &mut egui::Ui,
    pool: &str,
    review: &Review,
    usable: bool,
    act: &mut Option<Act>,
) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        let (title, confirm, danger) = match &review.plan {
            Plan::Create { .. } => (tr("Create this link?"), tr("Create link"), false),
            Plan::Move { .. } => (tr("Move this link?"), tr("Move link"), false),
            Plan::Unlink { .. } => (tr("Remove this link?"), tr("Remove link"), true),
            Plan::Repair { .. } => (
                tr("Repair incomplete link changes?"),
                tr("Repair links"),
                false,
            ),
        };
        ui.strong(title);
        line(ui, tr("Pool"), safe(pool, 80));
        match &review.plan {
            Plan::Create {
                alias,
                original,
                revision,
                follow,
            } => {
                line(ui, tr("Link path"), format!("/{}", safe(alias, 300)));
                line(ui, tr("Link mode"), mode_label(*follow).to_owned());
                let label = if *follow {
                    tr("Starting file")
                } else {
                    tr("Source file")
                };
                target_line(ui, label, original, revision);
                theme::hint(ui, if *follow { follow_note() } else { fixed_note() });
                theme::hint(
                    ui,
                    tr("Only a named link is added. The source file is not copied or changed."),
                );
            }
            Plan::Move {
                from,
                alias,
                original,
                revision,
                basis,
                ..
            } => {
                for path in from {
                    line(ui, tr("Current path"), format!("/{}", safe(norm(path), 300)));
                }
                line(ui, tr("New path"), format!("/{}", safe(alias, 300)));
                basis_lines(ui, original, revision, basis);
                if from.len() > 1 {
                    theme::hint(
                        ui,
                        tr("All competing paths of this link are replaced by the new path in one update."),
                    );
                }
                theme::hint(
                    ui,
                    tr("Only the link path changes. The source file is not changed."),
                );
            }
            Plan::Unlink {
                paths,
                original,
                revision,
                basis,
                ..
            } => {
                for path in paths {
                    line(ui, tr("Link path"), format!("/{}", safe(norm(path), 300)));
                }
                basis_lines(ui, original, revision, basis);
                theme::hint(
                    ui,
                    tr("Only this link is removed. The source file and any other links to it stay as they are."),
                );
            }
            Plan::Repair { pending } => {
                ui.label(trf("{n} link changes are incomplete.", &[("n", pending)]));
                theme::hint(
                    ui,
                    tr("Repair asks the service to settle the unfinished link changes. It does not copy or delete source files."),
                );
            }
        }
        theme::hint(
            ui,
            tr("Confirming applies once. If the result is unclear, refresh before trying again."),
        );
        ui.horizontal(|ui| {
            let response = if danger {
                theme::danger_button(ui, usable, confirm)
            } else {
                theme::primary_button(ui, usable, confirm)
            };
            if response.clicked() {
                *act = Some(Act::Confirm);
            }
            if ui.button(tr("Cancel")).clicked() {
                *act = Some(Act::Cancel);
            }
        });
    });
}

fn browser(
    ui: &mut egui::Ui,
    loaded: &mut Loaded,
    nav: &mut Nav,
    usable: bool,
    warn: egui::Color32,
    act: &mut Option<Act>,
) {
    let Loaded { view, index, page } = loaded;
    ui.add_space(theme::SUBSECTION_GAP);
    ui.separator();
    if index.unplaced > 0 {
        ui.colored_label(
            warn,
            trf(
                "{n} links have no path and cannot be listed.",
                &[("n", &index.unplaced)],
            ),
        );
    }
    ui.horizontal_wrapped(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut nav.search)
                .hint_text(tr("Search link paths, source files and File IDs"))
                .char_limit(200)
                .desired_width(260.0),
        );
        if !nav.search.is_empty()
            && ui
                .small_button("×")
                .on_hover_text(tr("Clear search"))
                .clicked()
        {
            nav.search.clear();
        }
        ui.weak(trf("{n} links", &[("n", &view.items.len())]));
    });
    let term = nav.search.trim().to_lowercase();
    if term.is_empty() {
        breadcrumbs(ui, nav);
    }
    let stale = !matches!(&*page, Some((cwd, text, _)) if *cwd == nav.cwd && *text == term);
    if stale {
        *page = Some((nav.cwd.clone(), term.clone(), index.page(&nav.cwd, &term)));
    }
    let Some((_, _, page)) = page.as_ref() else {
        return;
    };
    let total = page.folders.len() + page.rows.len();
    if total == 0 {
        theme::hint(
            ui,
            if !term.is_empty() {
                tr("No links match the search.")
            } else if nav.cwd.is_empty() {
                tr("No links yet.")
            } else {
                tr("This folder has no links.")
            },
        );
        return;
    }
    let mut enter = None;
    egui::ScrollArea::vertical()
        .id_salt("file-links-rows")
        .max_height(360.0)
        .show_rows(ui, ROW_HEIGHT, total, |ui, range| {
            for n in range {
                if let Some((name, count)) = page.folders.get(n) {
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), ROW_HEIGHT),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            let label =
                                egui::RichText::new(format!("{}/", safe(name, 120))).strong();
                            if ui.add(egui::Button::new(label).frame(false)).clicked() {
                                enter = Some(if nav.cwd.is_empty() {
                                    name.clone()
                                } else {
                                    format!("{}/{name}", nav.cwd)
                                });
                            }
                            ui.weak(trf("{n} links", &[("n", count)]));
                        },
                    );
                } else if let Some(entry) = page
                    .rows
                    .get(n - page.folders.len())
                    .and_then(|&i| index.entries.get(i))
                {
                    if let Some(item) = view.items.get(entry.item) {
                        file_row(
                            ui,
                            view.pending,
                            entry.item,
                            item,
                            &entry.path,
                            !term.is_empty(),
                            usable,
                            act,
                        );
                    }
                }
            }
        });
    if let Some(folder) = enter {
        nav.cwd = folder;
    }
}

fn breadcrumbs(ui: &mut egui::Ui, nav: &mut Nav) {
    let parts: Vec<String> = nav
        .cwd
        .split('/')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect();
    let mut target = None;
    ui.horizontal_wrapped(|ui| {
        if parts.is_empty() {
            ui.strong(tr("All links"));
            return;
        }
        if ui
            .add(egui::Button::new(tr("All links")).frame(false))
            .clicked()
        {
            target = Some(String::new());
        }
        let mut prefix = String::new();
        for (i, part) in parts.iter().enumerate() {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            ui.label("/");
            if i + 1 == parts.len() {
                ui.strong(safe(part, 60));
            } else if ui
                .add(egui::Button::new(safe(part, 60)).frame(false))
                .clicked()
            {
                target = Some(prefix.clone());
            }
        }
    });
    if let Some(folder) = target {
        nav.cwd = folder;
    }
}

/// The second line of a row. A following link that is not confirmed only
/// shows its last known file, and says so.
fn target_text(item: &Item) -> String {
    let path = safe(norm(&item.original), 300);
    let revision = short(&item.revision);
    let mut text = if item.follow && !item.current {
        trf(
            "Last known target: /{path}  ·  {revision}",
            &[("path", &path), ("revision", &revision)],
        )
    } else {
        format!("→ /{path}  ·  {revision}")
    };
    if let Some(id) = present_id(item.file_id.as_deref()) {
        text.push_str("  ·  ");
        text.push_str(&trf("File ID {id}", &[("id", &show_id(&id))]));
    }
    text
}

#[allow(clippy::too_many_arguments)]
fn file_row(
    ui: &mut egui::Ui,
    pending: usize,
    index: usize,
    item: &Item,
    path: &str,
    searching: bool,
    usable: bool,
    act: &mut Option<Act>,
) {
    let dark = ui.visuals().dark_mode;
    let writable = usable && pending == 0;
    let reachable = writable && super::openable(item);
    let competing = item.conflict || item.paths.len() > 1;
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), ROW_HEIGHT),
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            if ui
                .add_enabled(writable, egui::Button::new(tr("Remove link…")))
                .on_hover_text(tr("Removes only this link. The source file stays."))
                .clicked()
            {
                *act = Some(Act::Unlink(index));
            }
            let move_label = if competing {
                tr("Resolve…")
            } else {
                tr("Move…")
            };
            if ui
                .add_enabled(writable, egui::Button::new(move_label))
                .clicked()
            {
                *act = Some(Act::EditMove(index));
            }
            let unavailable = match state(item) {
                State::Conflict => {
                    tr("Several paths compete for this link. Resolve them before opening.")
                }
                State::SourceChanged => {
                    tr("The source file no longer shows the revision this link names.")
                }
                State::Unverified => unverified_note(),
                State::Current => {
                    tr("Only a current link without competing paths can be opened or revealed.")
                }
            };
            if ui
                .add_enabled(reachable, egui::Button::new(tr("Reveal")))
                .on_disabled_hover_text(unavailable)
                .clicked()
            {
                *act = Some(Act::Resolve {
                    item: index,
                    open: false,
                });
            }
            if ui
                .add_enabled(reachable, egui::Button::new(tr("Open")))
                .on_disabled_hover_text(unavailable)
                .clicked()
            {
                *act = Some(Act::Resolve {
                    item: index,
                    open: true,
                });
            }
            let (text, color, hover) = match state(item) {
                State::Conflict => (
                    tr("Conflict"),
                    theme::error_colors(dark).1,
                    tr("Several paths compete for this link. Resolve them before opening."),
                ),
                State::SourceChanged => (
                    tr("Source changed"),
                    theme::warning_colors(dark).1,
                    tr("The source file no longer shows the revision this link names."),
                ),
                State::Unverified => (
                    tr("Target not confirmed"),
                    theme::warning_colors(dark).1,
                    unverified_note(),
                ),
                State::Current if item.follow => (
                    tr("Current"),
                    theme::success_colors(dark).1,
                    tr("The followed file was found and verified in the current listing. The path and revision shown are its current ones."),
                ),
                State::Current => (
                    tr("Current"),
                    theme::success_colors(dark).1,
                    tr("The source file still shows the revision this link names."),
                ),
            };
            ui.label(egui::RichText::new(text).small().color(color))
                .on_hover_text(hover);
            ui.label(egui::RichText::new(mode_label(item.follow)).small().weak())
                .on_hover_text(if item.follow {
                    follow_note()
                } else {
                    fixed_note()
                });
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.vertical(|ui| {
                    let name = if searching {
                        norm(path)
                    } else {
                        file_name(path)
                    };
                    ui.add(
                        egui::Label::new(egui::RichText::new(safe(name, 200)).strong()).truncate(),
                    )
                    .on_hover_text(format!(
                        "{}\n/{}\n/{}\n{}",
                        mode_label(item.follow),
                        safe(norm(path), 300),
                        safe(norm(&item.original), 300),
                        safe(&item.revision, 80)
                    ));
                    ui.add(
                        egui::Label::new(egui::RichText::new(target_text(item)).small().weak())
                            .truncate(),
                    );
                });
            });
        },
    );
}
