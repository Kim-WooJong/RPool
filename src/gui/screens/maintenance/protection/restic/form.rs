//! Native path pickers and in-memory request validation for the restic card.

use crate::gui::{i18n::tr, theme};
use crate::protection::restic::{Action, Request, Target, LOCAL_WRITES, POOL_WRITES};
use eframe::egui;
use std::path::PathBuf;

/// True only for full lowercase snapshot IDs, never prefixes or aliases.
pub(super) fn exact_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// One selectable operation; the preview source is separate form state.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Operation {
    /// Enumerate snapshots.
    #[default]
    Snapshots,
    /// Check repository structure.
    Check,
    /// Check repository structure and read all packs.
    FullCheck,
    /// Scan an optional local source, without creating a backup.
    Preview,
    /// Restore one immutable snapshot to a new child.
    Restore,
    /// Plan an online transfer of a sealed repository.
    Plan,
    /// Continue delivery with a saved ticket.
    Resume,
    /// Recover a complete repository to a fresh location.
    Recover,
}

impl Operation {
    /// Display name for the operation selector.
    fn label(self) -> &'static str {
        match self {
            Self::Snapshots => tr("List restic snapshots"),
            Self::Check => tr("Check restic repository"),
            Self::FullCheck => tr("Full restic check"),
            Self::Preview => tr("Preview restic backup"),
            Self::Restore => tr("Restore files by snapshot ID"),
            Self::Plan => tr("Plan RPool delivery online"),
            Self::Resume => tr("Resume RPool delivery"),
            Self::Recover => tr("Recover repository from RPool"),
        }
    }
}

/// Session-only form; native paths are never round-tripped through text.
#[derive(Default)]
pub(super) struct Form {
    /// Selected trusted executable.
    executable: Option<PathBuf>,
    /// Expected executable digest, supplied by the user, never computed here.
    sha256: String,
    /// Selected existing local repository folder.
    repository: Option<PathBuf>,
    /// Selected protected password file; the form never reads it.
    password_file: Option<PathBuf>,
    /// Local source for preview and confirmed backup.
    source: Option<PathBuf>,
    /// Action for the next request.
    operation: Operation,
    /// Exact ID for a restore or repository transfer.
    snapshot: String,
    /// Existing parent for a new child, never the destination itself.
    parent: Option<PathBuf>,
    /// Protected SFTP route file, never read by this form.
    routes: Option<PathBuf>,
    /// Manually supplied ticket; never populated from a report.
    ticket: String,
}

impl Form {
    /// Single source for both the displayed destination and submitted path.
    fn destination(&self) -> Option<PathBuf> {
        let parent = self.parent.as_ref()?;
        if !parent.is_absolute() || !exact_id(&self.snapshot) {
            return None;
        }
        let prefix = match self.operation {
            Operation::Recover => "repository",
            Operation::Restore => "restore",
            _ => return None,
        };
        Some(parent.join(format!("{prefix}-{}", self.snapshot)))
    }

    /// Constructs an explicit pool target using the Protection center selector.
    fn target(&self, pool: &str) -> Option<Target> {
        let routes = self.routes.as_ref()?;
        (POOL_WRITES && !pool.is_empty() && routes.is_absolute() && exact_id(&self.snapshot)).then(
            || Target {
                pool: pool.to_owned(),
                routes: routes.clone(),
                snapshot: self.snapshot.clone(),
            },
        )
    }

    /// Builds an exact request using only in-memory validation; all I/O and
    /// actual preflight checks belong to the backend.
    pub(super) fn request(&self, pool: &str) -> Option<Request> {
        let sha256 = self.sha256.trim();
        let executable = self.executable.as_ref()?;
        let repository = if self.operation == Operation::Recover {
            self.destination()?
        } else {
            self.repository.clone()?
        };
        let password_file = self.password_file.as_ref()?;
        if sha256.len() != 64
            || !sha256.bytes().all(|b| b.is_ascii_hexdigit())
            || !executable.is_absolute()
            || !repository.is_absolute()
            || !password_file.is_absolute()
        {
            return None;
        }
        let action = match self.operation {
            Operation::Snapshots => Action::Snapshots,
            Operation::Check => Action::Check { read_data: false },
            Operation::FullCheck => Action::Check { read_data: true },
            Operation::Restore if LOCAL_WRITES => Action::Restore {
                snapshot: self.snapshot.clone(),
                to: self.destination()?,
                confirm_restore: true,
            },
            Operation::Plan => Action::PoolPlan {
                target: self.target(pool)?,
            },
            Operation::Resume if !self.ticket.trim().is_empty() => Action::PoolResume {
                target: self.target(pool)?,
                ticket: self.ticket.clone(),
            },
            Operation::Recover if !self.ticket.trim().is_empty() => Action::PoolRecover {
                target: self.target(pool)?,
                ticket: self.ticket.clone(),
                confirm_recover: true,
            },
            Operation::Preview => {
                let source = self.source.as_ref()?;
                if !source.is_absolute() {
                    return None;
                }
                Action::Preview {
                    source: source.clone(),
                }
            }
            _ => return None,
        };
        Some(Request {
            executable: executable.clone(),
            sha256: sha256.to_ascii_lowercase(),
            repository,
            password_file: password_file.clone(),
            action,
        })
    }

    /// Draws the inputs and reports any edit, including edits which normalize
    /// to the same request (for example, changing the digest's letter case).
    pub(super) fn show(&mut self, ui: &mut egui::Ui, pool: &str) -> bool {
        let previous = self.operation;
        ui.horizontal_wrapped(|ui| {
            ui.label(tr("Restic action"));
            egui::ComboBox::from_id_salt("restic-action")
                .selected_text(self.operation.label())
                .show_ui(ui, |ui| {
                    for operation in [
                        Operation::Snapshots,
                        Operation::Check,
                        Operation::FullCheck,
                        #[cfg(not(windows))]
                        Operation::Preview,
                        Operation::Restore,
                        Operation::Plan,
                        Operation::Resume,
                        Operation::Recover,
                    ] {
                        if match operation {
                            Operation::Restore => !LOCAL_WRITES,
                            Operation::Plan | Operation::Resume | Operation::Recover => {
                                !POOL_WRITES
                            }
                            _ => false,
                        } {
                            continue;
                        }
                        ui.selectable_value(&mut self.operation, operation, operation.label());
                    }
                });
        });
        let mut changed = previous != self.operation;
        if changed {
            self.ticket.clear();
            self.parent = None;
        }
        changed |= pick_path(
            ui,
            tr("Trusted restic 0.20.0 executable"),
            &mut self.executable,
            false,
        );
        ui.horizontal_wrapped(|ui| {
            ui.label(tr("Executable SHA-256"));
            changed |= ui.text_edit_singleline(&mut self.sha256).changed();
        });
        theme::hint(ui, tr("Enter the 64 hexadecimal digits for this executable from an independent trusted source. Do not trust a digest computed from the file you just selected."));
        if self.operation != Operation::Recover {
            changed |= pick_path(
                ui,
                tr("Existing local restic repository"),
                &mut self.repository,
                true,
            );
        }
        changed |= pick_path(
            ui,
            tr("Protected password file"),
            &mut self.password_file,
            false,
        );
        if self.operation == Operation::Preview {
            if LOCAL_WRITES {
                theme::hint(ui, tr("Run a preview first. Creating a backup requires separate approval afterwards."));
            }
            changed |= pick_path(
                ui,
                tr("Local preview source folder"),
                &mut self.source,
                true,
            );
        }
        if matches!(
            self.operation,
            Operation::Restore | Operation::Plan | Operation::Resume | Operation::Recover
        ) {
            ui.label(tr("Full restic snapshot ID (64 lowercase hex digits)"));
            changed |= ui.text_edit_singleline(&mut self.snapshot).changed();
        }
        if matches!(
            self.operation,
            Operation::Plan | Operation::Resume | Operation::Recover
        ) {
            ui.horizontal_wrapped(|ui| {
                ui.label(tr("Saved pool"));
                ui.strong(if pool.is_empty() {
                    tr("Select pool")
                } else {
                    pool
                });
            });
            theme::hint(ui, tr("Choose the saved pool in Target. Strict SFTP transfer does not require a mount."));
            changed |= pick_path(
                ui,
                tr("Protected SFTP route file (absolute path)"),
                &mut self.routes,
                false,
            );
            if self.operation != Operation::Recover {
                super::super::warn_text(ui, tr("Use a dedicated sealed repository. Delivery includes the entire repository, all snapshots and encrypted keys, not just this ID."));
            }
            if self.operation != Operation::Plan {
                ui.label(tr("Paste your independently saved ticket"));
                changed |= ui.text_edit_singleline(&mut self.ticket).changed();
            }
        }
        if matches!(self.operation, Operation::Restore | Operation::Recover) {
            if self.operation == Operation::Recover {
                theme::hint(ui, tr("Recovery creates a separate local restic repository. Restore files from it by exact snapshot ID afterwards."));
            }
            changed |= pick_path(
                ui,
                tr("Existing protected parent folder"),
                &mut self.parent,
                true,
            );
            ui.label(tr("New destination (must not exist; no overwrite)"));
            if let Some(path) = self.destination() {
                ui.add(
                    egui::Label::new(path.display().to_string())
                        .wrap()
                        .selectable(true),
                );
            }
        }
        changed
    }
}

/// Opens a native picker only on request. Display formatting never replaces
/// the original OS path returned by the picker.
pub(super) fn pick_path(
    ui: &mut egui::Ui,
    label: &str,
    path: &mut Option<PathBuf>,
    folder: bool,
) -> bool {
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.label(label);
        if ui.button(tr("Browse…")).clicked() {
            let dialog = rfd::FileDialog::new();
            let picked = if folder {
                dialog.pick_folder()
            } else {
                dialog.pick_file()
            };
            if let Some(picked) = picked {
                changed = path.as_ref() != Some(&picked);
                *path = Some(picked);
            }
        }
        if path.is_some() && ui.small_button(tr("Clear")).clicked() {
            *path = None;
            changed = true;
        }
        if let Some(path) = path.as_ref() {
            ui.small(path.display().to_string());
        }
    });
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn abs(name: &str) -> PathBuf {
        std::env::temp_dir().join("rpool-form-test").join(name)
    }

    fn snap() -> String {
        "a".repeat(64)
    }

    fn form(operation: Operation) -> Form {
        Form {
            executable: Some(abs("restic")),
            sha256: "AB".repeat(32),
            repository: Some(abs("repo")),
            password_file: Some(abs("pw")),
            source: Some(abs("source")),
            operation,
            snapshot: snap(),
            parent: Some(abs("parent")),
            routes: Some(abs("routes")),
            ticket: "ticket".into(),
        }
    }

    #[test]
    fn snapshot_ids_must_be_full_lowercase_hex() {
        assert!(exact_id(&snap()));
        assert!(!exact_id(&"A".repeat(64)));
        assert!(!exact_id(&"a".repeat(63)));
        assert!(!exact_id(&format!("{}g", "a".repeat(63))));
        assert!(!exact_id("latest"));
    }

    #[test]
    fn inspections_need_no_write_gate_and_normalize_the_digest() {
        for (operation, action) in [
            (Operation::Snapshots, Action::Snapshots),
            (Operation::Check, Action::Check { read_data: false }),
            (Operation::FullCheck, Action::Check { read_data: true }),
        ] {
            let request = form(operation).request("").unwrap();
            assert_eq!(request.sha256, "ab".repeat(32));
            assert_eq!(request.repository, abs("repo"));
            assert!(request.action == action);
        }
    }

    #[test]
    fn relative_or_malformed_inputs_build_nothing() {
        let mut f = form(Operation::Snapshots);
        f.executable = Some(PathBuf::from("restic"));
        assert!(f.request("").is_none());
        let mut f = form(Operation::Snapshots);
        f.sha256 = "ab".repeat(31);
        assert!(f.request("").is_none());
        let mut f = form(Operation::Snapshots);
        f.password_file = None;
        assert!(f.request("").is_none());
        let mut f = form(Operation::Preview);
        f.source = Some(PathBuf::from("relative"));
        assert!(f.request("").is_none());
    }

    #[test]
    fn writing_requests_exist_only_when_the_build_allows_them() {
        assert_eq!(form(Operation::Restore).request("").is_some(), LOCAL_WRITES);
        for operation in [Operation::Plan, Operation::Resume, Operation::Recover] {
            assert_eq!(form(operation).request("vault").is_some(), POOL_WRITES);
            // No saved pool selected: a pool request is never built.
            assert!(form(operation).request("").is_none());
        }
    }

    #[test]
    fn recovery_and_resume_need_an_independently_pasted_ticket() {
        for operation in [Operation::Resume, Operation::Recover] {
            let mut f = form(operation);
            f.ticket = "  ".into();
            assert!(f.request("vault").is_none());
        }
    }

    #[test]
    fn destinations_use_the_exact_snapshot_id_and_the_submitted_path() {
        let mut f = form(Operation::Restore);
        assert_eq!(
            f.destination(),
            Some(abs("parent").join(format!("restore-{}", snap())))
        );
        f.operation = Operation::Recover;
        let expected = abs("parent").join(format!("repository-{}", snap()));
        assert_eq!(f.destination(), Some(expected.clone()));
        if POOL_WRITES {
            assert_eq!(f.request("vault").unwrap().repository, expected);
        }
        f.operation = Operation::Snapshots;
        assert!(f.destination().is_none());
        for bad in ["A".repeat(64), "abc".to_owned()] {
            let mut f = form(Operation::Restore);
            f.snapshot = bad;
            assert!(f.destination().is_none());
            assert!(f.request("vault").is_none());
        }
    }
}
