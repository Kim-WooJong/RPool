//! Headless egui tests of the Explorer "open file" review.
//!
//! Real egui input events (pointer move/press/release, Escape) drive the
//! review modal; widgets are located through the AccessKit tree of the
//! previous frame, as an assistive client would. Nothing here can start a
//! process or reach rclone/IPC: in test builds `Target::prepare` is replaced
//! by `fake_prepare` and `Prepared::hand_off` only calls the fake opener
//! installed by `Prepared::for_test`. All files live in a private temporary
//! directory that the fixture owns. No network, no screen, no user data.
//!
//! Known limit: the double-click on an Explorer row that produces
//! `explorer.open_request` is not driven here (see `explorer::state`);
//! these tests start from that request.
use super::super::drive_state::DriveForm;
use super::{show, Review, Target};
use crate::drive_history::{app_session::Prepared, launch::Kind};
use crate::gui::i18n::tr;
use crate::pool::browse::{
    BrowseEntry, FileVersion, LocalChange, ObservedRevision, PoolBrowse, StoredContent, Versions,
};
use eframe::egui;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const POOL: &str = "rpool-open-file-test-pool";

type PrepareHook = Box<dyn FnMut(&Target) -> Result<Prepared, String>>;

thread_local! {
    static HOOK: RefCell<Option<PrepareHook>> = const { RefCell::new(None) };
    static PREPARES: Cell<usize> = const { Cell::new(0) };
}

/// Replaces the real preparation (rclone / workspace IPC) in test builds.
/// Runs on the UI (test) thread and answers synchronously.
pub(super) fn fake_prepare(target: &Target) -> Result<super::Job<Prepared>, String> {
    PREPARES.with(|n| n.set(n.get() + 1));
    let result = HOOK.with(|hook| match hook.borrow_mut().as_mut() {
        Some(prepare) => prepare(target),
        None => Err("test build: no fake prepare installed".to_owned()),
    });
    let (tx, rx) = mpsc::channel();
    tx.send(result).map_err(|e| e.to_string())?;
    Ok(rx)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Launch {
    dir: PathBuf,
    name: String,
    hash: String,
    size: u64,
    kind: Kind,
}

#[derive(Clone)]
struct Spec {
    path: &'static str,
    bytes: Vec<u8>,
    revision: &'static str,
    local_change: bool,
}

impl Spec {
    fn new(path: &'static str, bytes: &[u8]) -> Self {
        Self {
            path,
            bytes: bytes.to_vec(),
            revision: "rev-1",
            local_change: false,
        }
    }
}

fn notes() -> Spec {
    Spec::new("notes.txt", b"hello from the pool\n")
}

fn other() -> Spec {
    Spec::new("other.txt", b"another file\n")
}

fn browse(specs: &[Spec]) -> PoolBrowse {
    let mut entries = Vec::new();
    let mut versions = Versions::new();
    for spec in specs {
        let size = spec.bytes.len() as u64;
        entries.push(BrowseEntry {
            path: spec.path.into(),
            size,
            is_dir: false,
        });
        versions.insert(
            spec.path.into(),
            FileVersion {
                visible: Some(ObservedRevision {
                    id: spec.revision.into(),
                    worker: "peer-laptop".into(),
                }),
                pending: spec.local_change.then_some(LocalChange::Saved),
                stored: Some(StoredContent {
                    hash: blake3::hash(&spec.bytes),
                    size,
                    created_unix: 1_700_000_000,
                }),
                ..Default::default()
            },
        );
    }
    PoolBrowse {
        pool: POOL.into(),
        mode: "v6".into(),
        entries,
        notes: Vec::new(),
        versions,
    }
}

/// One accessibility node of the last frame.
struct Seen {
    role: egui::accesskit::Role,
    label: String,
    rect: egui::Rect,
    disabled: bool,
}

struct Screen {
    ctx: egui::Context,
    time: f64,
    seen: Vec<Seen>,
}

impl Screen {
    fn new() -> Self {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        Self {
            ctx,
            time: 0.0,
            seen: Vec::new(),
        }
    }

    fn frame(&mut self, form: &mut DriveForm, events: Vec<egui::Event>) {
        self.time += 0.1;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 700.0),
            )),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        let mut output = self.ctx.run_ui(input, |ui| {
            let _ = egui::CentralPanel::default().show(ui, |ui| {
                show(ui, form, "rclone-that-must-never-run");
            });
        });
        self.seen = output
            .platform_output
            .accesskit_update
            .take()
            .map(|update| {
                update
                    .nodes
                    .into_iter()
                    .filter_map(|(_, node)| {
                        let b = node.bounds()?;
                        Some(Seen {
                            role: node.role(),
                            label: node.label().unwrap_or_default().to_owned(),
                            rect: egui::Rect::from_min_max(
                                egui::pos2(b.x0 as f32, b.y0 as f32),
                                egui::pos2(b.x1 as f32, b.y1 as f32),
                            ),
                            disabled: node.is_disabled(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        output.textures_delta.clear();
    }

    fn find(&self, label: &str) -> Option<&Seen> {
        self.seen.iter().find(|s| {
            s.label == label
                && matches!(
                    s.role,
                    egui::accesskit::Role::Button | egui::accesskit::Role::CheckBox
                )
        })
    }

    fn widget(&self, label: &str) -> &Seen {
        self.find(label).unwrap_or_else(|| {
            let labels: Vec<_> = self.seen.iter().map(|s| s.label.as_str()).collect();
            panic!("no widget labelled {label:?}; last frame had {labels:?}")
        })
    }

    fn pointer(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// Hover, press and release in three frames, then one idle frame.
    fn click_at(&mut self, form: &mut DriveForm, pos: egui::Pos2) {
        self.frame(form, vec![egui::Event::PointerMoved(pos)]);
        self.frame(form, vec![Self::pointer(pos, true)]);
        self.frame(form, vec![Self::pointer(pos, false)]);
        self.frame(form, Vec::new());
    }

    fn click(&mut self, form: &mut DriveForm, label: &str) {
        let pos = self.widget(label).rect.center();
        self.click_at(form, pos);
    }

    fn key(&mut self, form: &mut DriveForm, key: egui::Key) {
        let event = |pressed| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(form, vec![event(true)]);
        self.frame(form, vec![event(false)]);
        self.frame(form, Vec::new());
    }
}

struct Fixture {
    form: DriveForm,
    screen: Screen,
    launches: Arc<Mutex<Vec<Launch>>>,
    staged: Rc<RefCell<Vec<PathBuf>>>,
    served: Rc<RefCell<Option<Vec<u8>>>>,
    failure: Arc<Mutex<Option<String>>>,
    _parent: tempfile::TempDir,
}

impl Fixture {
    fn new(specs: &[Spec]) -> Self {
        PREPARES.with(|n| n.set(0));
        let parent = tempfile::Builder::new()
            .prefix("rpool-open-ui-")
            .tempdir()
            .unwrap();
        let mut form = DriveForm::default();
        form.select(POOL.into());
        form.apply(POOL.into(), Ok(browse(specs)));
        let launches = Arc::new(Mutex::new(Vec::new()));
        let staged = Rc::new(RefCell::new(Vec::new()));
        let served = Rc::new(RefCell::new(None));
        let failure = Arc::new(Mutex::new(None::<String>));
        let files: Vec<(String, Vec<u8>)> = specs
            .iter()
            .map(|s| (s.path.to_owned(), s.bytes.clone()))
            .collect();
        let dir = parent.path().to_path_buf();
        let (log, fail, seen, bytes) = (
            launches.clone(),
            failure.clone(),
            staged.clone(),
            served.clone(),
        );
        let hook = move |target: &Target| -> Result<Prepared, String> {
            let bytes = bytes
                .borrow()
                .clone()
                .or_else(|| {
                    files
                        .iter()
                        .find(|(path, _)| *path == target.path)
                        .map(|(_, bytes)| bytes.clone())
                })
                .ok_or("unknown test file")?;
            let name = target.path.rsplit('/').next().unwrap_or_default();
            let (log, fail) = (log.clone(), fail.clone());
            let prepared =
                Prepared::for_test(&dir, name, &bytes, move |dir, name, hash, size, kind| {
                    log.lock().unwrap().push(Launch {
                        dir: dir.to_path_buf(),
                        name: name.into(),
                        hash: hash.into(),
                        size,
                        kind,
                    });
                    match fail.lock().unwrap().clone() {
                        Some(error) => anyhow::bail!(error),
                        None => Ok(()),
                    }
                })
                .map_err(|e| format!("{e:#}"))?;
            seen.borrow_mut().push(prepared.staged_path());
            Ok(prepared)
        };
        HOOK.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
        Self {
            form,
            screen: Screen::new(),
            launches,
            staged,
            served,
            failure,
            _parent: parent,
        }
    }

    fn request(&mut self, path: &str) {
        self.form.explorer.selected = Some(path.into());
        self.form.explorer.open_request = Some(path.into());
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.screen.frame(&mut self.form, Vec::new());
        }
    }

    fn click(&mut self, label: &'static str) {
        self.screen.click(&mut self.form, tr(label));
    }

    fn review(&self) -> Option<&Review> {
        self.form.opening.review.as_ref()
    }

    fn ready(&self) -> bool {
        self.review().is_some_and(|r| r.ready.is_some())
    }

    fn launches(&self) -> Vec<Launch> {
        self.launches.lock().unwrap().clone()
    }

    fn prepares(&self) -> usize {
        PREPARES.with(Cell::get)
    }

    fn staged(&self) -> Vec<PathBuf> {
        self.staged.borrow().clone()
    }

    fn message(&self) -> Option<&str> {
        self.form.opening.message.as_deref()
    }

    /// Request, review shown, explicit Prepare click, verified copy ready.
    fn open_ready(&mut self, path: &str) {
        self.request(path);
        self.frames(3);
        assert!(self.review().is_some(), "review should be shown");
        assert_eq!(self.prepares(), 0, "showing the review must not prepare");
        self.click("Prepare verified copy");
        self.frames(2);
        assert!(self.ready(), "verified copy should be ready");
        assert_eq!(self.prepares(), 1);
        assert_eq!(self.staged().len(), 1);
        assert!(self.staged()[0].exists());
    }

    fn wait_hand_off(&mut self) {
        let end = Instant::now() + Duration::from_secs(10);
        while self.form.opening.handing_off() {
            self.form.opening.poll();
            assert!(Instant::now() < end, "fake opener never finished");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The review is gone, nothing was dispatched and the staged copy was
    /// removed by `Prepared::drop`.
    fn assert_closed_without_launch(&self) {
        assert!(self.review().is_none(), "review must be closed");
        assert!(!self.form.opening.busy());
        assert!(self.launches().is_empty(), "nothing may be dispatched");
        for path in self.staged() {
            assert!(!path.exists(), "unopened staged copy must be removed");
        }
        assert!(self.screen.find(tr("Open with default app")).is_none());
        assert!(self.screen.find(tr("Run")).is_none());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        HOOK.with(|h| *h.borrow_mut() = None);
    }
}

#[test]
fn nothing_is_prepared_or_opened_until_the_user_clicks() {
    let mut t = Fixture::new(&[notes(), other()]);
    t.request("notes.txt");
    t.frames(10);
    let review = t.review().expect("a review for the exact selection");
    assert!(review.ready.is_none() && review.preparing.is_none());
    assert_eq!(review.target.path, "notes.txt");
    assert_eq!(review.target.kind, Kind::Document);
    assert_eq!(t.prepares(), 0, "no background work without a click");
    assert!(t.launches().is_empty());
    assert!(t.screen.find(tr("Prepare verified copy")).is_some());
    assert!(t.screen.find(tr("Open with default app")).is_none());
}

#[test]
fn prepare_then_open_dispatches_the_verified_snapshot_exactly_once() {
    let bytes = notes().bytes;
    let mut t = Fixture::new(&[notes(), other()]);
    t.open_ready("notes.txt");
    t.frames(10);
    assert!(t.launches().is_empty(), "a ready copy is not an approval");
    assert!(t.ready());
    t.click("Open with default app");
    // A second request while the hand-off is pending cannot open anything.
    t.request("notes.txt");
    t.frames(2);
    assert!(t.review().is_none());
    assert_eq!(t.prepares(), 1);
    t.wait_hand_off();
    t.frames(3);
    let launches = t.launches();
    assert_eq!(launches.len(), 1, "{launches:?}");
    let call = &launches[0];
    assert_eq!(call.name, "notes.txt");
    assert_eq!(call.size, bytes.len() as u64);
    assert_eq!(call.hash, blake3::hash(&bytes).to_hex().to_string());
    assert_eq!(call.kind, Kind::Document);
    assert_eq!(call.dir, t.staged()[0].parent().unwrap());
    assert_eq!(
        t.message(),
        Some(tr("Open request sent to the operating system."))
    );
    assert!(!t.form.opening.busy());
    // The working copy of an opened file is deliberately never unlinked.
    assert!(t.staged()[0].exists());
}

#[test]
fn opener_failure_is_reported_and_not_retried() {
    let mut t = Fixture::new(&[notes()]);
    *t.failure.lock().unwrap() = Some("the system could not open the file".into());
    t.open_ready("notes.txt");
    t.click("Open with default app");
    t.wait_hand_off();
    t.frames(3);
    assert_eq!(t.launches().len(), 1);
    assert_eq!(t.message(), Some("the system could not open the file"));
    assert!(t.review().is_none() && !t.form.opening.busy());
}

#[test]
fn cancel_before_prepare_does_no_work() {
    let mut t = Fixture::new(&[notes()]);
    t.request("notes.txt");
    t.frames(3);
    t.click("Cancel");
    t.frames(5);
    assert_eq!(t.prepares(), 0);
    assert!(t.message().is_none());
    t.assert_closed_without_launch();
}

#[test]
fn cancel_escape_and_backdrop_discard_a_ready_copy_without_dispatch() {
    for how in ["cancel", "escape", "backdrop"] {
        let mut t = Fixture::new(&[notes()]);
        t.open_ready("notes.txt");
        match how {
            "cancel" => t.click("Cancel"),
            "escape" => t.screen.key(&mut t.form, egui::Key::Escape),
            _ => t.screen.click_at(&mut t.form, egui::pos2(5.0, 5.0)),
        }
        t.frames(5);
        assert_eq!(t.prepares(), 1, "{how}");
        t.assert_closed_without_launch();
    }
}

#[test]
fn a_selection_version_or_workspace_change_invalidates_the_approval() {
    let cases: [(&str, fn(&mut Fixture)); 8] = [
        ("another file selected", |t| {
            t.form.explorer.selected = Some("other.txt".into())
        }),
        ("selection cleared", |t| t.form.explorer.selected = None),
        ("new revision published", |t| {
            let mut changed = notes();
            changed.revision = "rev-2";
            t.form.apply(POOL.into(), Ok(browse(&[changed, other()])));
        }),
        ("same revision, other content hash", |t| {
            let changed = Spec::new("notes.txt", b"HELLO FROM THE POOL\n");
            t.form.apply(POOL.into(), Ok(browse(&[changed, other()])));
        }),
        ("local change appeared", |t| {
            let mut changed = notes();
            changed.local_change = true;
            t.form.apply(POOL.into(), Ok(browse(&[changed, other()])));
        }),
        ("file disappeared", |t| {
            t.form.apply(POOL.into(), Ok(browse(&[other()])));
        }),
        ("refresh failed, listing no longer current", |t| {
            t.form.apply(POOL.into(), Err("offline".into()))
        }),
        ("trash view opened", |t| t.form.history.trash_open = true),
    ];
    for (name, change) in cases {
        let mut t = Fixture::new(&[notes(), other()]);
        t.open_ready("notes.txt");
        change(&mut t);
        t.frames(3);
        assert_eq!(
            t.message(),
            Some(tr(
                "The selection, version or workspace changed. Select the file again."
            )),
            "{name}"
        );
        t.assert_closed_without_launch();
    }
}

#[test]
fn an_old_verified_copy_expires() {
    let mut t = Fixture::new(&[notes()]);
    t.open_ready("notes.txt");
    let old = Instant::now()
        .checked_sub(Duration::from_secs(301))
        .expect("monotonic clock is too young for this test");
    t.form
        .opening
        .review
        .as_mut()
        .unwrap()
        .ready
        .as_mut()
        .unwrap()
        .1 = old;
    t.frames(2);
    assert!(t.message().is_some());
    t.assert_closed_without_launch();
}

#[test]
fn a_change_between_press_and_release_never_launches() {
    let mut t = Fixture::new(&[notes(), other()]);
    t.open_ready("notes.txt");
    let pos = t.screen.widget(tr("Open with default app")).rect.center();
    t.screen
        .frame(&mut t.form, vec![egui::Event::PointerMoved(pos)]);
    t.screen
        .frame(&mut t.form, vec![Screen::pointer(pos, true)]);
    t.form.explorer.selected = Some("other.txt".into());
    t.screen
        .frame(&mut t.form, vec![Screen::pointer(pos, false)]);
    t.frames(3);
    t.wait_hand_off();
    assert!(t.message().is_some());
    t.assert_closed_without_launch();
}

#[test]
fn a_selection_change_while_preparing_drops_the_prepared_file() {
    let mut t = Fixture::new(&[notes(), other()]);
    t.request("notes.txt");
    t.frames(3);
    let pos = t.screen.widget(tr("Prepare verified copy")).rect.center();
    t.screen
        .frame(&mut t.form, vec![egui::Event::PointerMoved(pos)]);
    t.screen
        .frame(&mut t.form, vec![Screen::pointer(pos, true)]);
    t.screen
        .frame(&mut t.form, vec![Screen::pointer(pos, false)]);
    assert!(t.review().unwrap().preparing.is_some(), "job is pending");
    t.form.explorer.selected = Some("other.txt".into());
    t.frames(3);
    assert!(t.message().is_some());
    assert_eq!(t.staged().len(), 1);
    t.assert_closed_without_launch();
}

#[test]
fn a_receipt_that_differs_from_the_listing_is_never_offered() {
    let mut t = Fixture::new(&[notes()]);
    // Same length, different bytes: the receipt hash differs from the listing.
    *t.served.borrow_mut() = Some(b"HELLO FROM THE POOL\n".to_vec());
    t.request("notes.txt");
    t.frames(3);
    t.click("Prepare verified copy");
    t.frames(3);
    assert_eq!(
        t.message(),
        Some(tr("The open request could not be confirmed."))
    );
    assert_eq!(t.prepares(), 1);
    t.assert_closed_without_launch();

    // A different size is refused the same way.
    let mut t = Fixture::new(&[notes()]);
    *t.served.borrow_mut() = Some(b"short".to_vec());
    t.request("notes.txt");
    t.frames(3);
    t.click("Prepare verified copy");
    t.frames(3);
    assert!(t.message().is_some());
    t.assert_closed_without_launch();
}

#[test]
fn a_failed_preparation_is_reported_and_nothing_opens() {
    let mut t = Fixture::new(&[notes()]);
    HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(|_: &Target| -> Result<Prepared, String> {
            Err("workspace is not ready".to_owned())
        }));
    });
    t.request("notes.txt");
    t.frames(3);
    t.click("Prepare verified copy");
    t.frames(3);
    assert_eq!(t.message(), Some("workspace is not ready"));
    t.assert_closed_without_launch();
}

#[test]
fn programs_and_shortcuts_are_rejected_before_copy_or_dispatch() {
    for name in [
        "tool",
        "tool.exe",
        "tool.EXE",
        "tool.elf",
        "tool.bin",
        "tool.out",
        "tool.AppImage",
        "tool.app",
        "tool.desktop",
        "tool.lnk",
        "tool.cmd",
        "tool.ps1",
        "tool.command",
    ] {
        let mut t = Fixture::new(&[Spec::new(name, b"synthetic")]);
        t.request(name);
        t.frames(3);
        assert_eq!(t.prepares(), 0, "{name}");
        t.assert_closed_without_launch();
    }
}

#[test]
fn a_document_never_shows_the_program_consent() {
    let mut t = Fixture::new(&[notes()]);
    t.open_ready("notes.txt");
    assert!(t.screen.find(tr("Run")).is_none());
    assert!(!t.screen.widget(tr("Open with default app")).disabled);
}

#[test]
fn unsupported_unpublished_or_mismatched_requests_open_no_review() {
    let mut local = notes();
    local.path = "dirty.txt";
    local.local_change = true;
    let script = Spec::new("run.sh", b"echo hi\n");
    let specs = [notes(), other(), local, script];
    let wrong = tr(
        "Select a current published file in a supported format. For other files, use Versions or Save local copy.",
    );
    type Prep = fn(&mut Fixture);
    let cases: [(&str, Prep); 5] = [
        ("script", |t| t.request("run.sh")),
        ("unpublished local change", |t| t.request("dirty.txt")),
        ("not in the listing", |t| t.request("missing.txt")),
        ("request differs from the selection", |t| {
            t.form.explorer.selected = Some("notes.txt".into());
            t.form.explorer.open_request = Some("other.txt".into());
        }),
        ("trash view open", |t| {
            t.form.history.trash_open = true;
            t.request("notes.txt");
        }),
    ];
    for (name, prepare) in cases {
        let mut t = Fixture::new(&specs);
        prepare(&mut t);
        t.frames(3);
        assert_eq!(t.message(), Some(wrong), "{name}");
        assert!(t.review().is_none(), "{name}");
        assert!(t.form.explorer.open_request.is_none(), "{name}");
        assert_eq!(t.prepares(), 0, "{name}");
        assert!(t.launches().is_empty(), "{name}");
    }
}

#[test]
fn a_new_request_does_not_replace_an_open_review() {
    let mut t = Fixture::new(&[notes(), other()]);
    t.request("notes.txt");
    t.frames(3);
    t.form.explorer.open_request = Some("other.txt".into());
    t.frames(3);
    assert_eq!(t.review().unwrap().target.path, "notes.txt");
    assert!(t.form.explorer.open_request.is_none());
    assert_eq!(t.prepares(), 0);
    assert!(t.launches().is_empty());
}
