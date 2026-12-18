//! A short-lived, exclusive Explorer view. No rule storage, watcher or implicit plan.
mod job;
mod view;

use super::drive_state::{DriveForm, DriveLoad};
use crate::collections::organize::{By, Plan, Problem, Query, LAB};
use crate::drive_history::app_session;
use crate::gui::i18n::tr;
use crate::gui::screens::storage::mount::{MountForm, MountedSession};
use crate::pool::browse_local::MountedStamp;
use eframe::egui;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

#[derive(PartialEq, Eq)]
struct Scope {
    pool: String,
    folder: String,
    rclone: String,
    stamp: Option<MountedStamp>,
    explorer: Option<String>,
    native: Option<MountedSession>,
}

fn eligible(form: &DriveForm, pools: &[String]) -> bool {
    let folder = form.explorer.nav.current();
    !form.pool.is_empty()
        && pools.iter().filter(|p| **p == form.pool).count() == 1
        && !folder.trim_matches('/').is_empty()
        && form.query.is_empty()
        && !form.explorer.search_all
        && !form.explorer_delete_probe_pending()
        && matches!(form.current(), Some(DriveLoad::Ready(tree)) if tree.folder(folder).is_some())
}

impl Scope {
    fn capture(form: &DriveForm, mount: &MountForm, rclone: &str) -> Option<Self> {
        let pool = &form.pool;
        if mount.has_multiple_workspaces(pool) {
            return None;
        }
        let mut sessions = mount
            .mounted_sessions()
            .into_iter()
            .filter(|s| s.pool == *pool);
        let native = sessions.next();
        let explorer = app_session::session_id(pool);
        let stamp = form.mounted_stamp();
        if sessions.next().is_some()
            || native
                .as_ref()
                .is_some_and(|s| s.stopping || !s.mounted || explorer.is_some())
            || (form.workspace.owns(pool) && explorer.is_none())
            // Read-only sessions may review shared labels too. The worker
            // matches the stamp against the unique owner before either call.
            || ((native.is_some() || explorer.is_some()) && stamp.is_none())
        {
            return None;
        }
        Some(Self {
            pool: pool.clone(),
            folder: form.explorer.nav.current().into(),
            rclone: rclone.into(),
            stamp,
            explorer,
            native,
        })
    }

    fn writable(&self) -> bool {
        self.stamp.as_ref().is_some_and(|s| s.writable_native)
    }
}

#[derive(Default, PartialEq, Eq, Copy, Clone)]
enum Mode {
    #[default]
    Auto,
    Project,
    Year,
    Content,
    Custom,
    Move,
}

#[derive(Default)]
struct Rules {
    mode: Mode,
    recursive: bool,
    contains: String,
    extension: String,
    label: String,
    destination: String,
    content_consent: bool,
}

fn destination_input(input: &str) -> Option<&str> {
    let path = input.strip_suffix('/').unwrap_or(input);
    (!path.trim().is_empty() && !path.ends_with('/')).then_some(path)
}

impl Rules {
    fn reset_consent_on_edit(&mut self, changed: bool) {
        if changed {
            self.content_consent = false;
        }
    }

    fn query(&self, scope: &Scope) -> Option<Query> {
        let field = |s: &str| (!s.trim().is_empty()).then(|| s.to_owned());
        let mut q = Query {
            pool: scope.pool.clone(),
            folder: scope.folder.clone(),
            recursive: self.recursive,
            contains: field(&self.contains),
            extension: field(&self.extension),
            by: By::Type,
            ..Default::default()
        };
        match self.mode {
            Mode::Auto => (),
            Mode::Project => q.by = By::Project,
            Mode::Year => q.by = By::Year,
            Mode::Content if LAB && self.content_consent => q.by = By::Content,
            Mode::Content => return None,
            Mode::Custom => {
                if q.contains.is_none() && q.extension.is_none() {
                    return None;
                }
                q.label = Some(field(&self.label)?);
            }
            Mode::Move => {
                if !LAB || !scope.writable() {
                    return None;
                }
                q.move_to = Some(destination_input(&self.destination)?.to_owned());
            }
        }
        Some(q)
    }
}

struct Review {
    query: Query,
    plan: Plan,
    requested: Instant,
    selected: BTreeSet<usize>,
    armed: bool,
}

impl Review {
    fn valid(&self, query: Option<&Query>) -> bool {
        query == Some(&self.query) && self.requested.elapsed() < Duration::from_secs(600)
    }
}

#[derive(Default)]
pub(crate) struct Panel {
    scope: Option<Scope>,
    rules: Rules,
    review: Option<Review>,
    job: Option<job::Job>,
    problem: Option<Problem>,
    notice: Option<Problem>,
    receipts: std::collections::BTreeMap<String, job::Receipt>,
}

impl std::fmt::Debug for Panel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Organizer")
            .field("busy", &self.busy())
            .finish()
    }
}

impl Panel {
    pub(crate) fn busy(&self) -> bool {
        self.job.is_some()
    }
    pub(super) fn active(&self) -> bool {
        self.scope.is_some() || self.busy()
    }
    pub(crate) fn leave(&mut self) {
        if let Some(job) = &self.job {
            job.cancel();
        }
        self.scope = None;
        self.notice = None;
        self.rules = Rules::default();
        self.review = None;
        self.problem = None;
    }
}

pub(super) fn button(
    ui: &mut egui::Ui,
    form: &mut DriveForm,
    mount: &MountForm,
    rclone: &str,
    pools: &[String],
    blocked: bool,
) -> bool {
    form.organize
        .report(ui, &form.pool, form.explorer.nav.current());
    if let Some(e) = form.organize.notice {
        ui.horizontal_wrapped(|ui| {
            ui.label(view::message(e));
            if ui.button(tr("Dismiss")).clicked() {
                form.organize.notice = None;
            }
        });
    }
    if ui
        .add_enabled(
            !blocked
                && !form.organize.busy()
                && !form.organize.receipts.contains_key(&form.pool)
                && eligible(form, pools),
            egui::Button::new(tr("Organize this folder…")),
        )
        .on_disabled_hover_text(tr(
            "Open a folder below the root, clear search and finish other actions first.",
        ))
        .clicked()
    {
        form.organize.scope = Scope::capture(form, mount, rclone);
        form.organize.notice = form.organize.scope.is_none().then_some(Problem::Workspace);
        ui.ctx().request_repaint();
        return form.organize.active();
    }
    false
}

pub(super) fn show(
    ui: &mut egui::Ui,
    form: &mut DriveForm,
    mount: &MountForm,
    rclone: &str,
    pools: &[String],
    blocked: bool,
) {
    let current = (!blocked && eligible(form, pools))
        .then(|| Scope::capture(form, mount, rclone))
        .flatten();
    if current.is_none() || current != form.organize.scope {
        form.organize.leave();
        form.organize.notice = Some(Problem::Stale);
        ui.ctx().request_repaint();
    }
    if form.organize.busy() {
        ui.spinner();
        ui.label(tr("Processing the requested operation…"));
        return;
    }
    if form.organize.scope.is_none() {
        return;
    }
    let intent = form.organize.draw(ui);
    match intent {
        view::Intent::Close => form.organize.leave(),
        view::Intent::Plan | view::Intent::Apply => {
            // Re-read after the last widget. Never queue an approval behind another job.
            if !eligible(form, pools) || Scope::capture(form, mount, rclone) != form.organize.scope
            {
                form.organize.leave();
                form.organize.notice = Some(Problem::Stale);
                ui.ctx().request_repaint();
                return;
            }
            form.organize
                .submit(ui.ctx(), matches!(intent, view::Intent::Apply));
        }
        view::Intent::None => (),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> Scope {
        Scope {
            pool: "test-pool".into(),
            folder: "Inbox".into(),
            rclone: String::new(),
            stamp: None,
            explorer: None,
            native: None,
        }
    }

    #[test]
    fn classification_modes_are_bound_to_the_query() {
        let scope = scope();
        let mut rules = Rules::default();
        for (mode, by) in [
            (Mode::Auto, By::Type),
            (Mode::Project, By::Project),
            (Mode::Year, By::Year),
        ] {
            rules.mode = mode;
            assert!(rules.query(&scope).is_some_and(|q| q.by == by));
        }
        rules.mode = Mode::Custom;
        rules.label = "Shared".into();
        assert!(rules.query(&scope).is_none());
        rules.extension = "pdf".into();
        assert!(rules
            .query(&scope)
            .is_some_and(|q| q.by == By::Type && q.label.as_deref() == Some("Shared")));
        rules.mode = Mode::Move;
        rules.destination = "Done/".into();
        assert!(rules.query(&scope).is_none()); // No writable workspace, irrespective of LAB.
    }

    #[test]
    fn content_consent_does_not_survive_input_or_scope_changes() {
        let mut panel = Panel {
            scope: Some(scope()),
            rules: Rules {
                mode: Mode::Content,
                ..Default::default()
            },
            ..Default::default()
        };
        let scope = panel.scope.as_ref().unwrap();
        assert!(panel.rules.query(scope).is_none());
        panel.rules.content_consent = true;
        panel.rules.reset_consent_on_edit(false);
        assert_eq!(
            panel
                .rules
                .query(scope)
                .is_some_and(|q| q.by == By::Content),
            LAB
        );
        panel.rules.contains = "updated".into();
        panel.rules.reset_consent_on_edit(true);
        assert!(panel.rules.query(scope).is_none());
        panel.rules.content_consent = true;
        panel.leave();
        assert!(!panel.rules.content_consent && panel.scope.is_none());
    }

    #[test]
    fn destination_normalizes_one_trailing_slash_without_folding_case() {
        assert_eq!(destination_input("/Work/Done/"), Some("/Work/Done"));
        assert_eq!(destination_input("Work/Done"), Some("Work/Done"));
        for invalid in ["", "/", "//", "Work/Done//"] {
            assert_eq!(destination_input(invalid), None);
        }
    }
}
