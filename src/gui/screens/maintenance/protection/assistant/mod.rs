//! Read-only assistant. This worker does not reserve the app-wide TaskRunner;
//! never send writes or confirmation material through it.
mod reply;

use super::{field, request, running_status, theme, tr, warn_text, Env, Inputs, Job};
use crate::backup::STRICT_ROUTES;
use eframe::egui;
use reply::Report;
use std::{ffi::OsString, path::Path, time::Duration};

/// Closed list of non-mutating child commands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Query {
    /// Inventory and remote reuse estimate.
    Preview,
    /// Current local backup pointer.
    Journal,
    /// Local evidence for one CLI attempt.
    Receipt,
}

/// All form inputs, including the configuration identity at dispatch.
#[derive(Clone, PartialEq, Eq)]
struct Selection {
    /// Saved pool selected in Target.
    pool: String,
    /// Exact backup set name.
    name: String,
    /// Identity of pool, remote roots and rclone selector.
    fingerprint: String,
    /// Absolute folder selected by the user.
    source: String,
    /// Explicit strict route path; always empty in standard builds.
    routes: String,
    /// User-supplied local receipt identifier.
    id: String,
}

/// Reject roots and traversal without doing filesystem work on the UI thread.
fn scoped(value: &str) -> bool {
    let path = Path::new(value);
    value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
        && path.is_absolute()
        && path.file_name().is_some()
        && !path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
}

impl Selection {
    /// Build a bounded argument vector; neither local query inherits routes.
    fn spec(&self, query: Query) -> Option<request::Spec> {
        let mut args = vec![OsString::from("assistant")];
        if query == Query::Receipt {
            if !reply::hex(&self.id, 32) {
                return None;
            }
            args.extend(["status", &self.id].map(OsString::from));
        } else {
            if self.pool.trim().is_empty()
                || self.pool.chars().any(char::is_control)
                || !request::valid_job(&self.name)
            {
                return None;
            }
            args.extend([
                OsString::from("backup"),
                format!("--pool={}", self.pool).into(),
                format!("--name={}", self.name).into(),
            ]);
            if query == Query::Journal {
                args.push("status".into());
            } else {
                if !scoped(&self.source) {
                    return None;
                }
                if STRICT_ROUTES {
                    if !scoped(&self.routes) {
                        return None;
                    }
                    args.extend(["--sftp-routes", &self.routes].map(OsString::from));
                } else if !self.routes.is_empty() {
                    return None;
                }
                args.extend(["preview", &self.source].map(OsString::from));
            }
        }
        Some(request::Spec {
            args,
            timeout: Duration::from_secs(if query == Query::Preview { 600 } else { 30 }),
            stdout_cap: 32 * 1024,
        })
    }
}

/// Session-only form with at most one child, including during cancellation.
#[derive(Default)]
pub(super) struct Card {
    /// Explicit opt-in, initially off.
    enabled: bool,
    /// Absolute folder selected by the user.
    source: String,
    /// Explicit strict route path; always empty in standard builds.
    routes: String,
    /// User-supplied local receipt identifier.
    id: String,
    /// Binding for the pending or displayed response; cleared on invalidation.
    selection: Option<Selection>,
    /// Worker held until the child is reaped.
    job: Option<Job<Report>>,
    /// Only a validated report or a generic failure reaches the UI.
    result: Option<Result<Report, ()>>,
}

impl Card {
    /// Whether the application must keep collecting the child.
    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Invalidate late deliveries and stop an obsolete query.
    pub(super) fn leave(&mut self) {
        if self.selection.take().is_some() {
            if let Some(job) = &self.job {
                job.cancel();
            }
        }
        self.result = None;
    }

    /// Collect without blocking, even when the screen is hidden.
    pub(super) fn poll(&mut self) -> bool {
        if let Some(done) = self.job.as_ref().and_then(Job::poll) {
            self.job = None;
            if self.selection.is_some() {
                self.result = Some(done.result.map_err(|_| ()));
            }
        }
        self.busy()
    }

    /// Render the form and dispatch only on explicit clicks.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, inputs: &Inputs, env: &Env, blocked: bool) {
        theme::card_section(
            ui,
            tr("Manual backup assistant"),
            None,
            |_| {},
            |ui| {
                ui.checkbox(&mut self.enabled, tr("Show read-only backup tools"));
                if !self.enabled {
                    self.leave();
                    return;
                }
                theme::hint(ui, tr("Preview reads the source folder and contacts the saved pool. Both status checks are local only."));
                if !inputs.pool.is_empty() && request::valid_job(&inputs.job) {
                    ui.label(format!(
                        "{}: {} · {}: {}",
                        tr("Saved pool"),
                        inputs.pool,
                        tr("Backup name"),
                        inputs.job
                    ));
                } else {
                    theme::hint(ui, tr("Choose a pool and enter the backup name in Target."));
                }
                field(
                    ui,
                    tr("Source folder"),
                    &mut self.source,
                    tr("Absolute path to a specific folder, not a drive root"),
                );
                if STRICT_ROUTES {
                    field(
                        ui,
                        tr("Strict SFTP routes file"),
                        &mut self.routes,
                        tr("Absolute file path required for preview"),
                    );
                } else {
                    theme::hint(ui, tr("This build uses standard routes. Strict SFTP and resume are unavailable."));
                }
                field(
                    ui,
                    tr("Assistant job ID"),
                    &mut self.id,
                    tr("32 lowercase hexadecimal characters"),
                );
                let key = Selection {
                    pool: inputs.pool.clone(),
                    name: inputs.job.clone(),
                    fingerprint: env.fingerprint.clone(),
                    source: self.source.clone(),
                    routes: self.routes.clone(),
                    id: self.id.clone(),
                };
                if self.selection.as_ref().is_some_and(|old| old != &key) {
                    self.leave();
                }
                ui.horizontal_wrapped(|ui| {
                    for (query, label) in [
                        (Query::Preview, tr("Preview backup")),
                        (Query::Journal, tr("Check local backup journal")),
                        (Query::Receipt, tr("Look up job receipt")),
                    ] {
                        let spec = key.spec(query);
                        if ui
                            .add_enabled(
                                !blocked && !self.busy() && spec.is_some(),
                                egui::Button::new(label),
                            )
                            .clicked()
                        {
                            let Some(spec) = spec else { continue };
                            let expected = key.clone();
                            self.selection = Some(key.clone());
                            self.result = None;
                            self.job =
                                Some(Job::spawn(env.rclone.to_owned(), spec, move |bytes| {
                                    reply::parse(bytes, query, &expected)
                                        .ok_or("Invalid assistant reply")
                                }));
                            ui.ctx().request_repaint();
                        }
                    }
                });
                if let Some(job) = &self.job {
                    let mut cancel = false;
                    ui.horizontal(|ui| running_status(ui, Some(job.elapsed()), &mut cancel));
                    if cancel {
                        self.leave();
                    }
                }
                match &self.result {
                    Some(Ok(report)) => report.show(ui),
                    Some(Err(())) => warn_text(
                        ui,
                        tr("No trustworthy result. Check the inputs and local records before taking action."),
                    ),
                    None => (),
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key() -> Selection {
        Selection {
            pool: "pool".into(),
            name: "docs".into(),
            fingerprint: "a".into(),
            source: String::new(),
            routes: "ignored".into(),
            id: "a".repeat(32),
        }
    }

    #[test]
    fn local_specs_never_forward_source_or_routes() {
        let mut key = key();
        assert_eq!(
            key.spec(Query::Journal).unwrap().args,
            [
                "assistant",
                "backup",
                "--pool=pool",
                "--name=docs",
                "status"
            ]
        );
        key.pool.clear();
        key.name.clear();
        assert_eq!(
            key.spec(Query::Receipt).unwrap().args,
            ["assistant", "status", key.id.as_str()]
        );
        key.id = "A".repeat(32);
        assert!(key.spec(Query::Receipt).is_none());
    }

    #[test]
    fn preview_never_falls_back_or_accepts_a_root() {
        let mut key = key();
        key.routes.clear();
        key.source = if cfg!(windows) { "C:\\" } else { "/" }.into();
        assert!(key.spec(Query::Preview).is_none());
        key.source.push_str("docs");
        assert_eq!(key.spec(Query::Preview).is_some(), !STRICT_ROUTES);
        key.routes = format!("{}.json", key.source);
        assert_eq!(key.spec(Query::Preview).is_some(), STRICT_ROUTES);
    }

    #[test]
    fn receipt_is_bound_to_exact_operation_id_and_outcome() {
        let key = key();
        let mut root = json!({"schema":"rpool.assistant.v1","operation":"status","job_id":null,
            "exit_code":0,"outcome":"ok","code":"ok","retry":"none",
            "data":{"state":"not_found","job_id":key.id,"remote_verified":false}});
        let accepts = |v: &serde_json::Value| {
            reply::parse(v.to_string().as_bytes(), Query::Receipt, &key).is_some()
        };
        assert!(accepts(&root));
        for (field, value) in [
            ("operation", json!("backup.status")),
            ("outcome", json!("unknown")),
            ("exit_code", json!(12)),
        ] {
            let mut bad = root.clone();
            bad[field] = value;
            assert!(!accepts(&bad));
        }
        root["data"]["job_id"] = json!("b".repeat(32));
        assert!(!accepts(&root));
    }
}
