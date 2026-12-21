//! Shared file links of the selected pool: named paths (logical link
//! folders such as `Research/Links/report.pdf`) that point at a file. A new
//! link follows its file by default: only moves verified by compatible
//! clients of the same generation and content-successor edits are followed,
//! never a delete and recreate, and nothing is guessed. A link may instead be
//! fixed to one exact published revision. The two modes are always shown
//! apart. A link is not a copy and adds no retention.
//!
//! The browser is exclusive while it is active. Service calls run on one
//! background thread at a time and only after an explicit click. Nothing is
//! retried or written implicitly: every change is reviewed first, bound to
//! the listing stamp, the source and the path, and one whose outcome is not
//! confirmed hides the listing until the user refreshes. Open and Reveal ask
//! the service for a fresh resolution and only hand an [`Intent`] to the
//! parent; this panel never opens a host application itself. Backend error
//! text is never shown.

use crate::collections::links::{execute, Command, Item, Reply, View};
use crate::gui::i18n::tr;
use eframe::egui;
use std::sync::mpsc::{channel, Receiver, TryRecvError};

mod draw;
mod listing;
mod path;

use listing::{Index, Page};
use path::{norm, Check};

/// What the explorer should do with one freshly resolved link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Intent {
    /// Exact current path of the source file.
    pub(crate) original: String,
    /// Exact published revision the link names.
    pub(crate) revision: String,
    /// `true` to open the file, `false` to reveal it.
    pub(crate) open: bool,
}

/// How a listed link names its source, as displayed when a review was made.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Basis {
    follow: bool,
    /// The shown path and revision are the currently resolved target.
    current: bool,
    file_id: Option<String>,
}

impl Basis {
    fn of(item: &Item) -> Self {
        Self {
            follow: item.follow,
            current: item.current,
            file_id: path::present_id(item.file_id.as_deref()),
        }
    }
}

/// What a listed link can truthfully say about its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Several paths compete for the link.
    Conflict,
    /// The shown path and revision are the verified current target.
    Current,
    /// Fixed link whose source no longer shows its revision.
    SourceChanged,
    /// Following link whose current target is not confirmed; the shown
    /// path and revision are only the last known anchor.
    Unverified,
}

fn state(item: &Item) -> State {
    if item.conflict {
        State::Conflict
    } else if item.current {
        State::Current
    } else if item.follow {
        State::Unverified
    } else {
        State::SourceChanged
    }
}

/// A worker failure. The backend's error text is dropped on purpose.
struct Failed;
type Outcome = Result<Reply, Failed>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Write {
    Create,
    Move,
    Unlink,
    Repair,
}

enum Kind {
    Load,
    /// The link's own source and revision, which the fresh result must match.
    Resolve {
        open: bool,
        original: String,
        revision: String,
    },
    Write(Write),
}

struct Job {
    kind: Kind,
    /// The UI session the call was started for.
    generation: u64,
    /// Pool the call was started for.
    pool: String,
    rx: Receiver<Outcome>,
}

struct Notice {
    text: String,
    warn: bool,
}

/// A loaded listing with its search index.
struct Loaded {
    view: View,
    index: Index,
    /// Cached `(folder, search term)` page.
    page: Option<(String, String, Page)>,
}

#[derive(Default)]
struct Nav {
    /// Open link folder, without outer slashes.
    cwd: String,
    search: String,
}

#[derive(Clone)]
struct MoveDraft {
    id: String,
    paths: Vec<String>,
    alias: String,
}

#[derive(Clone)]
enum Plan {
    Create {
        alias: String,
        original: String,
        revision: String,
        /// Follow the file (default) rather than fix this revision.
        follow: bool,
    },
    Move {
        id: String,
        from: Vec<String>,
        alias: String,
        original: String,
        revision: String,
        basis: Basis,
    },
    Unlink {
        id: String,
        paths: Vec<String>,
        original: String,
        revision: String,
        basis: Basis,
    },
    Repair {
        pending: usize,
    },
}

impl Plan {
    fn write(&self) -> Write {
        match self {
            Plan::Create { .. } => Write::Create,
            Plan::Move { .. } => Write::Move,
            Plan::Unlink { .. } => Write::Unlink,
            Plan::Repair { .. } => Write::Repair,
        }
    }

    fn command(&self, stamp: &str) -> Command {
        let stamp = stamp.to_owned();
        match self {
            Plan::Create {
                alias,
                original,
                revision,
                follow,
            } => Command::Create {
                stamp,
                alias: alias.clone(),
                original: original.clone(),
                revision: revision.clone(),
                follow: *follow,
            },
            Plan::Move { id, alias, .. } => Command::Move {
                stamp,
                id: id.clone(),
                alias: alias.clone(),
            },
            Plan::Unlink { id, .. } => Command::Unlink {
                stamp,
                id: id.clone(),
            },
            Plan::Repair { .. } => Command::Repair { stamp },
        }
    }
}

/// A change waiting for the user's confirmation, bound to one listing stamp.
#[derive(Clone)]
struct Review {
    stamp: String,
    plan: Plan,
}

#[derive(Default)]
enum Mode {
    #[default]
    Browse,
    Move(MoveDraft),
    Review(Review),
}

/// One user request per frame, applied after drawing.
enum Act {
    Close,
    Refresh,
    Dismiss,
    Cancel,
    Create,
    EditMove(usize),
    ReviewMove,
    Unlink(usize),
    Repair,
    Confirm,
    Resolve { item: usize, open: bool },
}

#[derive(Default)]
pub(crate) struct Panel {
    /// The browser is shown (and replaces the file table).
    active: bool,
    /// Pool and rclone the UI is bound to.
    bound: Option<(String, String)>,
    ctx: Option<egui::Context>,
    /// Bumped on every open and leave; results of older sessions are not shown.
    generation: u64,
    loaded: Option<Loaded>,
    /// The single service call. It survives `leave` until it ends.
    job: Option<Job>,
    /// Load as soon as an earlier call ends.
    wants_load: bool,
    nav: Nav,
    /// Typed link path for a new link.
    alias: String,
    /// The new link is fixed to the selected revision. Off (follow the
    /// file) is the default and returns whenever the selection changes.
    fixed: bool,
    /// Selection the typed path was last seeded from.
    seeded: Option<(String, String)>,
    alias_check: Check,
    move_check: Check,
    mode: Mode,
    /// A fresh resolution waiting to be handed to the parent.
    ready: Option<Intent>,
    notice: Option<Notice>,
    /// Pool and outcome of a call that finished after its screen was left.
    late: Option<(String, Notice)>,
}

impl std::fmt::Debug for Panel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Panel")
            .field("active", &self.active)
            .field("loaded", &self.loaded.is_some())
            .field("busy", &self.job.is_some())
            .finish_non_exhaustive()
    }
}

/// A link whose source can be opened or revealed: it names the current
/// revision, has no competing paths and exactly one path.
fn openable(item: &Item) -> bool {
    item.current && !item.conflict && item.paths.len() == 1
}

fn clean_text(text: &str, limit: usize) -> String {
    path::safe(text, limit)
}

impl Panel {
    /// Shows the browser for `pool` and loads its links.
    pub(crate) fn open(&mut self, ctx: &egui::Context, pool: &str, rclone: &str) {
        if pool.is_empty() || rclone.is_empty() {
            return;
        }
        self.reset();
        self.generation = self.generation.wrapping_add(1);
        self.active = true;
        self.bound = Some((pool.to_owned(), rclone.to_owned()));
        self.ctx = Some(ctx.clone());
        self.wants_load = true;
        self.start_load();
    }

    pub(crate) fn active(&self) -> bool {
        self.active
    }

    /// A service call is outstanding, also one that outlived the screen.
    pub(crate) fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Leaves the browser: review, listing, search and results are dropped.
    /// An outstanding call keeps being polled until it ends; it is not
    /// retried and its result is not shown.
    pub(crate) fn leave(&mut self) {
        self.reset();
        self.active = false;
        self.bound = None;
        self.generation = self.generation.wrapping_add(1);
        self.alias.clear();
    }

    fn reset(&mut self) {
        self.loaded = None;
        self.nav = Nav::default();
        self.seeded = None;
        self.fixed = false;
        self.alias_check = Check::default();
        self.move_check = Check::default();
        self.mode = Mode::Browse;
        self.ready = None;
        self.notice = None;
        self.wants_load = false;
    }

    /// Collects a finished call. Call on every GUI tick.
    pub(crate) fn poll(&mut self) {
        if let Some(job) = &self.job {
            let outcome = match job.rx.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(outcome) => outcome,
                Err(TryRecvError::Disconnected) => Err(Failed),
            };
            if let Some(job) = self.job.take() {
                self.finish(job, outcome);
            }
        }
        if self.job.is_none() && self.wants_load && self.active {
            self.start_load();
        }
    }

    /// A message from the parent (for example a refused open or reveal).
    pub(crate) fn report(&mut self, message: &str) {
        let notice = Notice {
            text: clean_text(message, 300),
            warn: true,
        };
        if self.active {
            self.notice = Some(notice);
        }
    }

    /// Draws the browser. `selection` is the explorer's single selected file
    /// as exact original path and revision, used only to create a link.
    /// `blocked` disables every action. The returned intent is for the
    /// parent to carry out; the browser stays open.
    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        pool: &str,
        rclone: &str,
        selection: Option<(String, String)>,
        blocked: bool,
    ) -> Option<Intent> {
        if !self.active {
            return None;
        }
        let same = self
            .bound
            .as_ref()
            .is_some_and(|(bound_pool, bound_rclone)| bound_pool == pool && bound_rclone == rclone);
        if !same {
            self.leave();
            return None;
        }
        self.poll();
        if let Some((late_pool, late)) = self.late.take() {
            if late_pool == pool {
                self.notice = Some(late);
            }
        }
        if blocked {
            if self.ready.take().is_some() {
                self.warn(tr(
                    "File link actions are blocked right now. Nothing was opened.",
                ));
            }
            if matches!(self.mode, Mode::Review(_)) {
                self.mode = Mode::Browse;
            }
        }
        if self.seeded != selection {
            self.alias = selection
                .as_ref()
                .map(|(original, _)| path::seed(&self.nav.cwd, original))
                .unwrap_or_default();
            self.seeded = selection.clone();
            // A fixed choice never carries over to another file.
            self.fixed = false;
        }
        if let Mode::Review(review) = &self.mode {
            if !self.review_valid(review, &selection) {
                self.mode = Mode::Browse;
                self.warn(tr(
                    "The review no longer matches the current links. Nothing was changed.",
                ));
            }
        }
        let act = self.paint(ui, pool, &selection, blocked);
        if let Some(act) = act {
            self.apply(act, &selection, blocked);
        }
        if blocked {
            None
        } else {
            self.ready.take()
        }
    }

    fn warn(&mut self, text: &'static str) {
        self.notice = Some(Notice {
            text: text.to_owned(),
            warn: true,
        });
    }

    fn set_view(&mut self, view: View) {
        let index = Index::new(&view);
        self.loaded = Some(Loaded {
            view,
            index,
            page: None,
        });
        self.move_check = Check::default();
        self.alias_check = Check::default();
    }

    fn start_load(&mut self) {
        if !self.active {
            return;
        }
        // Old links are never shown while they are being read again.
        self.loaded = None;
        self.mode = Mode::Browse;
        self.ready = None;
        if self.job.is_some() {
            self.wants_load = true;
            return;
        }
        self.wants_load = false;
        self.launch(Kind::Load, Command::Load);
    }

    fn launch(&mut self, kind: Kind, command: Command) {
        if self.job.is_some() {
            return;
        }
        let (Some(ctx), Some((pool, rclone))) = (self.ctx.clone(), self.bound.clone()) else {
            return;
        };
        let bound_pool = pool.clone();
        let (tx, rx) = channel::<Outcome>();
        let spawned = std::thread::Builder::new()
            .name("rpool-file-links".into())
            .spawn(move || {
                // The error text is dropped here and never reaches the UI.
                let outcome = execute(&rclone, &pool, command).map_err(|_| Failed);
                let _ = tx.send(outcome);
                ctx.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.job = Some(Job {
                    kind,
                    generation: self.generation,
                    pool: bound_pool,
                    rx,
                });
            }
            // Nothing started, so nothing is uncertain.
            Err(_) => self.warn(tr(
                "Could not start the file link task. Nothing was changed.",
            )),
        }
    }

    fn finish(&mut self, job: Job, outcome: Outcome) {
        let live = self.active && job.generation == self.generation;
        let Job { kind, pool, .. } = job;
        match kind {
            Kind::Load => {
                if !live {
                    return;
                }
                match outcome {
                    Ok(Reply::View(view)) => self.set_view(view),
                    _ => {
                        self.loaded = None;
                        self.warn(tr(
                            "Could not load file links. Refresh to try again; nothing is retried automatically.",
                        ));
                    }
                }
            }
            Kind::Resolve {
                open,
                original,
                revision,
            } => {
                if !live {
                    return;
                }
                match outcome {
                    Ok(Reply::Resolved {
                        original: found,
                        revision: found_revision,
                    }) if !norm(&found).is_empty()
                        && norm(&found) == norm(&original)
                        && found_revision == revision =>
                    {
                        self.ready = Some(Intent {
                            original: found,
                            revision: found_revision,
                            open,
                        });
                    }
                    Ok(Reply::Resolved { .. }) => {
                        self.loaded = None;
                        self.mode = Mode::Browse;
                        self.warn(tr(
                            "The link target changed. Refresh before opening or revealing it.",
                        ));
                    }
                    _ => self.warn(tr(
                        "Could not confirm the current file for this link. Nothing was opened.",
                    )),
                }
            }
            Kind::Write(write) => match outcome {
                Ok(Reply::View(view)) => {
                    let incomplete = view.pending > 0;
                    let text = match (write, incomplete) {
                        (Write::Repair, true) => {
                            tr("Repair ran, but some link changes are still incomplete.")
                        }
                        (_, true) => {
                            tr("The change was saved, but some link changes are still incomplete.")
                        }
                        (Write::Create, false) => {
                            tr("Link created. The source file was not changed.")
                        }
                        (Write::Move, false) => tr("Link moved. The source file was not changed."),
                        (Write::Unlink, false) => {
                            tr("Link removed. The source file was not changed.")
                        }
                        (Write::Repair, false) => tr("Link changes repaired."),
                    };
                    let notice = Notice {
                        text: text.to_owned(),
                        warn: incomplete,
                    };
                    if live {
                        self.mode = Mode::Browse;
                        if write == Write::Create {
                            self.seeded = None;
                        }
                        self.set_view(view);
                        self.notice = Some(notice);
                    } else {
                        self.late = Some((pool, notice));
                    }
                }
                _ => {
                    let notice = Notice {
                        text: tr(
                            "The change was not confirmed. Refresh to see the current links before trying again. Nothing is retried automatically.",
                        )
                        .to_owned(),
                        warn: true,
                    };
                    if live {
                        self.loaded = None;
                        self.mode = Mode::Browse;
                        self.notice = Some(notice);
                    } else {
                        self.late = Some((pool, notice));
                    }
                }
            },
        }
    }

    /// Whether `review` still describes the loaded listing and the explorer's
    /// selection exactly.
    fn review_valid(&self, review: &Review, selection: &Option<(String, String)>) -> bool {
        let Some(loaded) = &self.loaded else {
            return false;
        };
        let view = &loaded.view;
        if view.stamp != review.stamp {
            return false;
        }
        let find = |id: &str| view.items.iter().find(|item| item.id == id);
        match &review.plan {
            Plan::Create {
                original,
                revision,
                follow,
                ..
            } => {
                view.pending == 0
                    // The reviewed mode is the one currently chosen.
                    && *follow == !self.fixed
                    && selection
                        .as_ref()
                        .is_some_and(|(path, rev)| path == original && rev == revision)
            }
            Plan::Move {
                id,
                from,
                original,
                revision,
                basis,
                ..
            } => {
                view.pending == 0
                    && find(id).is_some_and(|item| {
                        &item.paths == from
                            && &item.original == original
                            && &item.revision == revision
                            && Basis::of(item) == *basis
                    })
            }
            Plan::Unlink {
                id,
                paths,
                original,
                revision,
                basis,
            } => {
                view.pending == 0
                    && find(id).is_some_and(|item| {
                        &item.paths == paths
                            && &item.original == original
                            && &item.revision == revision
                            && Basis::of(item) == *basis
                    })
            }
            Plan::Repair { pending } => view.pending > 0 && view.pending == *pending,
        }
    }

    fn apply(&mut self, act: Act, selection: &Option<(String, String)>, blocked: bool) {
        let usable = self.active && self.job.is_none() && !blocked;
        let pending = self.loaded.as_ref().map(|loaded| loaded.view.pending);
        let writable = usable && pending == Some(0);
        match act {
            Act::Close => self.leave(),
            Act::Dismiss => self.notice = None,
            Act::Cancel => self.mode = Mode::Browse,
            Act::Refresh if usable => {
                self.notice = None;
                self.start_load();
            }
            Act::Create if writable => self.review_create(selection),
            Act::EditMove(index) if writable => self.edit_move(index),
            Act::ReviewMove if writable => self.review_move(),
            Act::Unlink(index) if writable => self.review_unlink(index),
            Act::Repair if usable && pending.is_some_and(|pending| pending > 0) => {
                if let Some(loaded) = &self.loaded {
                    self.mode = Mode::Review(Review {
                        stamp: loaded.view.stamp.clone(),
                        plan: Plan::Repair {
                            pending: loaded.view.pending,
                        },
                    });
                }
            }
            Act::Confirm if usable => self.confirm(selection),
            Act::Resolve { item, open } if writable => self.resolve(item, open),
            // A stale request (a call started meanwhile) is ignored, never queued.
            _ => {}
        }
    }

    fn review_create(&mut self, selection: &Option<(String, String)>) {
        let (Some(loaded), Some((original, revision))) = (&self.loaded, selection) else {
            return;
        };
        let Ok(alias) = self.alias_check.get(&loaded.view, &self.alias, None) else {
            return;
        };
        self.mode = Mode::Review(Review {
            stamp: loaded.view.stamp.clone(),
            plan: Plan::Create {
                alias,
                original: original.clone(),
                revision: revision.clone(),
                follow: !self.fixed,
            },
        });
    }

    fn edit_move(&mut self, index: usize) {
        let Some(item) = self
            .loaded
            .as_ref()
            .and_then(|loaded| loaded.view.items.get(index))
        else {
            return;
        };
        let draft = MoveDraft {
            id: item.id.clone(),
            paths: item.paths.clone(),
            alias: item
                .paths
                .first()
                .map(|path| norm(path).to_owned())
                .unwrap_or_default(),
        };
        self.move_check = Check::default();
        self.mode = Mode::Move(draft);
    }

    fn review_move(&mut self) {
        let Mode::Move(draft) = &self.mode else {
            return;
        };
        let draft = draft.clone();
        let Some(loaded) = &self.loaded else {
            return;
        };
        let Some(item) = loaded.view.items.iter().find(|item| item.id == draft.id) else {
            self.mode = Mode::Browse;
            self.warn(tr(
                "The review no longer matches the current links. Nothing was changed.",
            ));
            return;
        };
        if item.paths != draft.paths {
            self.mode = Mode::Browse;
            self.warn(tr(
                "The review no longer matches the current links. Nothing was changed.",
            ));
            return;
        }
        let Ok(alias) = self
            .move_check
            .get(&loaded.view, &draft.alias, Some(draft.id.as_str()))
        else {
            return;
        };
        let single = !item.conflict && item.paths.len() == 1;
        if single && item.paths.first().is_some_and(|path| norm(path) == alias) {
            return;
        }
        self.mode = Mode::Review(Review {
            stamp: loaded.view.stamp.clone(),
            plan: Plan::Move {
                id: item.id.clone(),
                from: item.paths.clone(),
                alias,
                original: item.original.clone(),
                revision: item.revision.clone(),
                basis: Basis::of(item),
            },
        });
    }

    fn review_unlink(&mut self, index: usize) {
        let Some(loaded) = &self.loaded else {
            return;
        };
        let Some(item) = loaded.view.items.get(index) else {
            return;
        };
        self.mode = Mode::Review(Review {
            stamp: loaded.view.stamp.clone(),
            plan: Plan::Unlink {
                id: item.id.clone(),
                paths: item.paths.clone(),
                original: item.original.clone(),
                revision: item.revision.clone(),
                basis: Basis::of(item),
            },
        });
    }

    /// Starts the reviewed change. The review is consumed: approval is used once.
    fn confirm(&mut self, selection: &Option<(String, String)>) {
        let Mode::Review(review) = &self.mode else {
            return;
        };
        let review = review.clone();
        self.mode = Mode::Browse;
        if !self.review_valid(&review, selection) {
            self.warn(tr(
                "The review no longer matches the current links. Nothing was changed.",
            ));
            return;
        }
        self.notice = None;
        self.launch(
            Kind::Write(review.plan.write()),
            review.plan.command(&review.stamp),
        );
    }

    fn resolve(&mut self, index: usize, open: bool) {
        let Some(loaded) = &self.loaded else {
            return;
        };
        let Some(item) = loaded.view.items.get(index).filter(|item| openable(item)) else {
            return;
        };
        let kind = Kind::Resolve {
            open,
            original: item.original.clone(),
            revision: item.revision.clone(),
        };
        let command = Command::Resolve {
            stamp: loaded.view.stamp.clone(),
            id: item.id.clone(),
        };
        self.notice = None;
        self.launch(kind, command);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, path: &str) -> Item {
        Item {
            id: id.into(),
            paths: vec![path.into()],
            original: "Docs/a.txt".into(),
            revision: "r1".into(),
            current: true,
            conflict: false,
            follow: false,
            file_id: None,
        }
    }

    fn view(pending: usize) -> View {
        View {
            stamp: "s1".into(),
            items: vec![item("1", "Links/a.txt")],
            pending,
        }
    }

    fn panel(kind: Kind) -> (Panel, std::sync::mpsc::Sender<Outcome>) {
        let (tx, rx) = channel();
        let panel = Panel {
            active: true,
            bound: Some(("pool".into(), "rclone".into())),
            generation: 1,
            job: Some(Job {
                kind,
                generation: 1,
                pool: "pool".into(),
                rx,
            }),
            ..Default::default()
        };
        (panel, tx)
    }

    #[test]
    fn leaving_keeps_the_call_and_drops_its_result() {
        let (mut panel, tx) = panel(Kind::Load);
        panel.leave();
        assert!(panel.busy() && !panel.active());
        tx.send(Ok(Reply::View(view(0)))).unwrap();
        panel.poll();
        assert!(!panel.busy() && panel.loaded.is_none() && panel.notice.is_none());
    }

    #[test]
    fn an_unconfirmed_change_hides_the_listing_and_is_not_retried() {
        let (mut panel, tx) = panel(Kind::Write(Write::Unlink));
        panel.set_view(view(0));
        tx.send(Err(Failed)).unwrap();
        panel.poll();
        assert!(panel.loaded.is_none() && !panel.busy() && !panel.wants_load);
        assert!(panel.notice.as_ref().is_some_and(|notice| notice.warn));
    }

    #[test]
    fn a_change_finished_after_leaving_is_reported_on_return() {
        let (mut panel, tx) = panel(Kind::Write(Write::Create));
        panel.leave();
        tx.send(Ok(Reply::View(view(0)))).unwrap();
        panel.poll();
        assert!(panel.late.is_some() && panel.loaded.is_none());
    }

    #[test]
    fn a_lost_worker_counts_as_a_failure() {
        let (mut panel, tx) = panel(Kind::Load);
        drop(tx);
        panel.poll();
        assert!(!panel.busy() && panel.loaded.is_none() && panel.notice.is_some());
    }

    #[test]
    fn a_resolution_must_match_the_link_it_was_asked_for() {
        let kind = || Kind::Resolve {
            open: true,
            original: "Docs/a.txt".into(),
            revision: "r1".into(),
        };
        let (mut panel, tx) = panel(kind());
        tx.send(Ok(Reply::Resolved {
            original: "Docs/a.txt".into(),
            revision: "r1".into(),
        }))
        .unwrap();
        panel.poll();
        assert_eq!(
            panel.ready,
            Some(Intent {
                original: "Docs/a.txt".into(),
                revision: "r1".into(),
                open: true
            })
        );
        let (mut panel, tx) = panel_with(kind());
        tx.send(Ok(Reply::Resolved {
            original: "Docs/a.txt".into(),
            revision: "r2".into(),
        }))
        .unwrap();
        panel.poll();
        assert!(panel.ready.is_none() && panel.loaded.is_none());
    }

    fn panel_with(kind: Kind) -> (Panel, std::sync::mpsc::Sender<Outcome>) {
        let (mut panel, tx) = panel(kind);
        panel.set_view(view(0));
        (panel, tx)
    }

    #[test]
    fn a_review_is_bound_to_stamp_source_and_pending_state() {
        let (mut panel, _tx) = panel_with(Kind::Load);
        let selection = Some(("Docs/a.txt".to_owned(), "r1".to_owned()));
        let review = Review {
            stamp: "s1".into(),
            plan: Plan::Create {
                alias: "Links/b.txt".into(),
                original: "Docs/a.txt".into(),
                revision: "r1".into(),
                follow: true,
            },
        };
        assert!(panel.review_valid(&review, &selection));
        assert!(!panel.review_valid(&review, &Some(("Docs/a.txt".into(), "r2".into()))));
        assert!(!panel.review_valid(&review, &None));
        let moved = Review {
            stamp: "s0".into(),
            ..review.clone()
        };
        assert!(!panel.review_valid(&moved, &selection));
        panel.set_view(view(2));
        assert!(!panel.review_valid(&review, &selection));
        let repair = Review {
            stamp: "s1".into(),
            plan: Plan::Repair { pending: 2 },
        };
        assert!(panel.review_valid(&repair, &selection));
    }

    fn create_review(follow: bool) -> Review {
        Review {
            stamp: "s1".into(),
            plan: Plan::Create {
                alias: "Links/b.txt".into(),
                original: "Docs/a.txt".into(),
                revision: "r1".into(),
                follow,
            },
        }
    }

    #[test]
    fn a_new_link_follows_by_default_and_the_review_is_bound_to_the_mode() {
        let (mut panel, _tx) = panel_with(Kind::Load);
        let selection = Some(("Docs/a.txt".to_owned(), "r1".to_owned()));
        assert!(!panel.fixed);
        assert!(panel.review_valid(&create_review(true), &selection));
        assert!(!panel.review_valid(&create_review(false), &selection));
        // Switching to a fixed version invalidates a review of the other mode.
        panel.fixed = true;
        assert!(!panel.review_valid(&create_review(true), &selection));
        assert!(panel.review_valid(&create_review(false), &selection));
        // The command carries exactly the reviewed mode.
        for follow in [true, false] {
            let Command::Create { follow: sent, .. } = create_review(follow).plan.command("s1")
            else {
                panic!("not a create command");
            };
            assert_eq!(sent, follow);
        }
    }

    #[test]
    fn reviewing_a_new_link_takes_the_chosen_mode_and_a_new_selection_resets_it() {
        let (mut panel, _tx) = panel_with(Kind::Load);
        let selection = Some(("Docs/a.txt".to_owned(), "r1".to_owned()));
        panel.alias = "Links/b.txt".into();
        panel.review_create(&selection);
        assert!(matches!(
            &panel.mode,
            Mode::Review(Review { plan: Plan::Create { follow: true, .. }, .. })
        ));
        panel.fixed = true;
        panel.review_create(&selection);
        assert!(matches!(
            &panel.mode,
            Mode::Review(Review { plan: Plan::Create { follow: false, .. }, .. })
        ));
        panel.reset();
        assert!(!panel.fixed);
    }

    #[test]
    fn move_and_unlink_reviews_are_bound_to_the_displayed_mode_and_target() {
        let (mut panel, _tx) = panel_with(Kind::Load);
        let selection = None;
        let mut shown = panel.loaded.as_ref().unwrap().view.items[0].clone();
        let basis = Basis::of(&shown);
        let unlink = |basis: Basis| Review {
            stamp: "s1".into(),
            plan: Plan::Unlink {
                id: "1".into(),
                paths: vec!["Links/a.txt".into()],
                original: "Docs/a.txt".into(),
                revision: "r1".into(),
                basis,
            },
        };
        assert!(panel.review_valid(&unlink(basis.clone()), &selection));
        // The same link reloaded as following, with a File ID or an
        // unconfirmed target, no longer matches what was reviewed.
        let changes: [fn(&mut Item); 3] = [
            |item| item.follow = true,
            |item| item.file_id = Some("abcd1234".into()),
            |item| item.current = false,
        ];
        for change in changes {
            let mut changed = shown.clone();
            change(&mut changed);
            panel.set_view(View {
                stamp: "s1".into(),
                items: vec![changed],
                pending: 0,
            });
            assert!(!panel.review_valid(&unlink(basis.clone()), &selection));
        }
        // A review made for a following link does not fit the fixed listing.
        panel.set_view(view(0));
        shown.follow = true;
        assert!(!panel.review_valid(&unlink(Basis::of(&shown)), &selection));
    }

    #[test]
    fn a_blank_file_id_is_no_file_id() {
        let mut value = item("1", "a");
        value.file_id = Some("  ".into());
        assert_eq!(Basis::of(&value).file_id, None);
        value.file_id = Some("ab12cd34".into());
        assert_eq!(Basis::of(&value).file_id.as_deref(), Some("ab12cd34"));
    }

    #[test]
    fn the_two_modes_never_share_a_state_and_unavailable_is_not_guessed() {
        let mut fixed = item("1", "a");
        assert_eq!(state(&fixed), State::Current);
        fixed.current = false;
        assert_eq!(state(&fixed), State::SourceChanged);
        let mut follow = item("2", "b");
        follow.follow = true;
        assert_eq!(state(&follow), State::Current);
        follow.current = false;
        assert_eq!(state(&follow), State::Unverified);
        assert!(!openable(&follow));
        follow.current = true;
        follow.conflict = true;
        assert_eq!(state(&follow), State::Conflict);
        assert!(!openable(&follow));
    }

    #[test]
    fn only_current_unambiguous_links_open() {
        let mut value = item("1", "a");
        assert!(openable(&value));
        value.conflict = true;
        assert!(!openable(&value));
        value.conflict = false;
        value.current = false;
        assert!(!openable(&value));
        value.current = true;
        value.paths.push("b".into());
        assert!(!openable(&value));
    }

    #[test]
    fn debug_output_is_sanitized() {
        let mut panel = Panel::default();
        panel.bound = Some(("secret-pool".into(), "/private/rclone".into()));
        let text = format!("{panel:?}");
        assert!(!text.contains("secret") && !text.contains("private"));
    }
}
