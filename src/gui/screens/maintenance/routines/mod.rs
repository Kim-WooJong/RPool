//! In-app scheduler. Nothing is armed by startup, a config import or a preview.
mod plan;
use crate::gui::i18n::{tr, trf};
use crate::gui::task::{JobStatus, TaskRunner};
use eframe::egui;
use plan::{Draft, Kind, Plan};

#[derive(Default)]
pub(crate) struct Panel {
    draft: Draft,
    reviewed: Option<(Draft, blake3::Hash)>,
    plans: Vec<Plan>,
    active: Option<usize>,
    notice: Option<&'static str>,
}

impl Panel {
    pub(crate) fn armed(&self) -> bool {
        self.plans.iter().any(|p| p.enabled)
    }
    pub(crate) fn poll(&mut self, task: &mut TaskRunner, rclone: &str, busy: bool) {
        if busy || task.is_running() || self.active.is_some() {
            return;
        }
        let now = crate::utils::now_unix();
        if let Some((i, p)) = self
            .plans
            .iter_mut()
            .enumerate()
            .filter(|(_, p)| p.enabled && p.next <= now)
            .min_by_key(|(_, p)| p.next)
        {
            if p.start(task, rclone, now) {
                self.active = Some(i);
            }
        }
    }
    pub(crate) fn complete(&mut self, task: &TaskRunner, status: JobStatus) {
        if let Some(i) = self.active.take() {
            self.plans[i].finish(task, status, crate::utils::now_unix());
        }
    }
    fn enable(&mut self, draft: Draft, binding: blake3::Hash, rclone: &str) {
        if draft.binding(rclone) != Some(binding) {
            self.notice = Some("Check the saved pool, paths and schedule inputs.");
            return;
        }
        if draft.kind != Kind::Scrub && self.plans.iter().enumerate().any(|(i,p)| {
            (p.enabled || self.active == Some(i)) && p.draft.kind != Kind::Scrub
                && p.draft.pool == draft.pool && p.draft.name == draft.name && p.draft.routes != draft.routes
        }) {
            self.notice = Some("Use the same routes file for all jobs on this backup set.");
            return;
        }
        let index = self.plans.iter().position(|p| draft.conflicts(&p.draft));
        if index.is_some_and(|i| self.plans[i].enabled || self.active == Some(i)) {
            self.notice = Some("This job is already running or scheduled.");
            return;
        }
        let plan = Plan::new(draft, binding);
        match index {
            Some(i) => self.plans[i] = plan,
            None => self.plans.push(plan),
        }
        self.notice = None;
    }
    pub(crate) fn show(&mut self, ui: &mut egui::Ui, rclone: &str) {
        egui::CollapsingHeader::new(tr("Scheduled maintenance")).id_salt("session-maintenance").show(ui, |ui| {
            ui.label(tr("Runs when idle, then at UTC period boundaries while this app is open. Closing the app disarms every schedule. No automatic repair or deletion."));
            let before = self.draft.clone();
            let draft = &mut self.draft;
            ui.horizontal_wrapped(|ui| {
                for kind in [Kind::Snapshot,Kind::Verify,Kind::Scrub,Kind::Drill] {
                    if kind == Kind::Snapshot && !crate::backup::STRICT_SCHEDULES { continue; }
                    ui.selectable_value(&mut draft.kind,kind,kind.title());
                }
            });
            if draft.kind != before.kind {
                draft.path.clear(); draft.snapshot.clear();
                if draft.kind == Kind::Scrub { draft.routes.clear(); }
                if draft.kind == Kind::Drill && draft.hours < 24 { draft.hours = 24; }
            }
            if draft.kind != Kind::Scrub {
                field(ui,tr("Saved pool name"),&mut draft.pool);
                field(ui,tr("Backup set name"),&mut draft.name);
                if crate::backup::STRICT_SCHEDULES {
                    field(ui,tr("Pinned SFTP routes file"),&mut draft.routes);
                    if draft.kind != Kind::Snapshot { ui.label(tr("Leave routes blank only for a non-strict backup.")); }
                }
            }
            match draft.kind {
                Kind::Snapshot => {
                    field(ui,tr("Backup source folder"),&mut draft.path);
                    ui.label(tr("Uploads to the selected pool. Use absolute paths and a dedicated set on macOS or Linux."));
                }
                Kind::Scrub => field(ui,tr("Local manifest file"),&mut draft.path),
                Kind::Drill => {
                    field(ui,tr("Exact backup snapshot ID"),&mut draft.snapshot);
                    field(ui,tr("Private local restore parent"),&mut draft.path);
                    ui.label(tr("Daily or weekly only. Each run restores plaintext into a new folder. Copies remain on disk."));
                }
                Kind::Verify => { ui.label(tr("Reads the newest visible backup. This can download the full data set.")); }
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(tr("Period in hours (UTC)"));
                for h in [1,6,12,24,168] {
                    if draft.kind != Kind::Drill || h >= 24 { ui.selectable_value(&mut draft.hours,h,h.to_string()); }
                }
            });
            if self.draft != before { self.reviewed = None; self.notice = None; }
            if ui.button(tr("Review schedule")).clicked() {
                self.reviewed = self.draft.binding(rclone).map(|binding| (self.draft.clone(),binding));
                self.notice = self.reviewed.is_none().then_some("Check the saved pool, paths and schedule inputs.");
            }
            if let Some((review, _)) = &self.reviewed {
                ui.label(review.label());
                if review.kind == Kind::Snapshot { ui.label(&review.path); }
                if !review.routes.is_empty() { ui.label(&review.routes); }
                if review.kind == Kind::Drill { ui.label(&review.snapshot); ui.label(&review.path); }
                if ui.button(tr("Enable for this session and run when idle")).clicked() {
                    if let Some((review,binding)) = self.reviewed.take() { self.enable(review,binding,rclone); }
                }
            }
            if let Some(text) = self.notice { ui.label(tr(text)); }
            let now = crate::utils::now_unix();
            for (index, plan) in self.plans.iter_mut().enumerate() {
                ui.separator();
                ui.label(plan.draft.label());
                if self.active == Some(index) { ui.label(tr("Scheduled task in progress")); }
                if let Some(t) = plan.last_success {
                    ui.label(trf("Last successful job: {age}", &[("age", &crate::gui::i18n::relative_age_at(now,t))]));
                }
                if plan.enabled {
                    if self.active != Some(index) {
                        ui.label(trf("Next eligibility in {minutes} min", &[("minutes",&plan.next.saturating_sub(now).div_ceil(60))]));
                    }
                    if ui.button(tr("Pause future runs")).clicked() { plan.enabled = false; }
                } else if self.active != Some(index) && ui.button(tr("Review this paused schedule")).clicked() {
                    self.draft = plan.draft.clone(); self.reviewed = None; self.notice = None;
                }
                if let Some(text) = plan.notice { ui.label(tr(text)); }
            }
        });
    }
}
fn field(ui: &mut egui::Ui, title: &str, value: &mut String) {
    ui.label(title);
    ui.add(egui::TextEdit::singleline(value).desired_width(f32::INFINITY));
}
