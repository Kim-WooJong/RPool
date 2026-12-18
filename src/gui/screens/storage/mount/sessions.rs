//! Several pools mounted at once: the read-only list of running sessions
//! (also for other pages), and the conflicts that keep two sessions from
//! sharing a pool, a workspace or a mountpoint.
use super::form::MountForm;
use super::session::{MountSession, MountSessionId, SessionSpec};
use crate::gui::i18n::trf;
use crate::gui::screens::monitoring::{delivery::DeliveryView, MonitoringState};
use crate::gui::state::GuiState;
use std::path::{Path, PathBuf};

/// One running GUI-started `rpool mount` process (a drive mount, or a sync,
/// maintenance or recovery run of that pool).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MountedSession {
    pub(crate) id: MountSessionId,
    /// Pool of the session.
    pub(crate) pool: String,
    /// Workspace of the session.
    pub(crate) workspace: PathBuf,
    /// Drive letter or mount folder; empty when `mounted` is false.
    pub(crate) mountpoint: String,
    /// "FUSE", "WinFsp" or "WebDAV" for drive mounts; empty otherwise.
    pub(crate) frontend: &'static str,
    /// A drive mount, not a sync, maintenance or recovery run.
    pub(crate) mounted: bool,
    /// Unmount was requested; the process is finishing its writes.
    pub(crate) stopping: bool,
    /// The pool the Drive page currently shows.
    pub(crate) selected: bool,
}

/// Every running session, sorted by pool.
pub(crate) fn mounted_sessions(state: &GuiState) -> Vec<MountedSession> {
    state.mount.mounted_sessions()
}

/// Display name of a drive frontend ("FUSE", "WinFsp", "WebDAV").
pub(crate) fn frontend_label(frontend: crate::cli::Frontend) -> &'static str {
    use crate::cli::Frontend;
    match frontend {
        Frontend::Fuse => "FUSE",
        Frontend::Winfsp => "WinFsp",
        Frontend::Auto | Frontend::Dav => "WebDAV",
    }
}

/// Why a session cannot start next to the running ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Conflict {
    /// The pool already runs (in this GUI).
    Pool(String),
    /// The workspace (or one inside/around it) is used by the named pool.
    Workspace(String),
    /// The mountpoint is used by the named pool; a free drive letter if one is.
    Mountpoint(String, Option<String>),
}

impl Conflict {
    /// Translated explanation of the conflict, shown in the status bar.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Pool(pool) => trf("Pool {pool} is already mounted or busy. Unmount it first.", &[("pool", pool)]),
            Self::Workspace(pool) => trf("This workspace is already used by the running pool {pool}. Choose another workspace or unmount {pool} first.", &[("pool", pool)]),
            Self::Mountpoint(pool, Some(free)) => trf("This mountpoint is already used by pool {pool}. Free drive letter: {free}.", &[("pool", pool), ("free", free)]),
            Self::Mountpoint(pool, None) => trf("This mountpoint is already used by pool {pool}. Choose another one.", &[("pool", pool)]),
        }
    }
}

/// `R:`, `r:\` and `R:/` all name drive R.
fn drive_letter(value: &str) -> Option<char> {
    let mut chars = value.trim().chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    (chars.next() == Some(':') && matches!(chars.as_str(), "" | "\\" | "/"))
        .then(|| letter.to_ascii_uppercase())
}

/// A comparable form of a local path: the existing part resolved (symlinks,
/// `..`), trailing separators dropped, and on Windows case-insensitive.
fn path_key(value: &str) -> PathBuf {
    let path = Path::new(value.trim());
    let mut rest = Vec::new();
    let mut base = path;
    let resolved = loop {
        if let Ok(real) = std::fs::canonicalize(base) {
            break real;
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                base = parent;
            }
            _ => break path.to_path_buf(),
        }
    };
    let joined: PathBuf = if resolved == path {
        path.components().collect()
    } else {
        rest.iter().rev().fold(resolved, |acc, name| acc.join(name))
    };
    if cfg!(windows) {
        PathBuf::from(joined.to_string_lossy().replace('/', "\\").to_lowercase())
    } else {
        joined
    }
}

/// Comparable key of a mountpoint: `X:` for a drive letter, else the path
/// normalized lexically; `None` when empty. It never touches the file
/// system: this runs on the UI thread every frame, and a stat of a mounted
/// volume whose server hangs (macOS NFS) froze the whole window.
fn mount_key(value: &str) -> Option<String> {
    if value.trim().is_empty() {
        return None;
    }
    Some(match drive_letter(value) {
        Some(letter) => format!("{letter}:"),
        None => {
            let joined: PathBuf = Path::new(value.trim()).components().collect();
            if cfg!(windows) {
                joined.to_string_lossy().replace('/', "\\").to_lowercase()
            } else {
                joined.to_string_lossy().into_owned()
            }
        }
    })
}

/// One workspace inside (or equal to) the other: both would write the
/// same `.rpool` state or files.
pub(super) fn same_workspace(a: &str, b: &str) -> bool {
    !a.trim().is_empty() && !b.trim().is_empty() && path_key(a) == path_key(b)
}

pub(super) fn workspaces_overlap(a: &str, b: &str) -> bool {
    if a.trim().is_empty() || b.trim().is_empty() {
        return false;
    }
    let (a, b) = (path_key(a), path_key(b));
    a.starts_with(&b) || b.starts_with(&a)
}

/// A drive letter no other session uses (and, on Windows, not in use), R–Z
/// first, then D–Q.
pub(crate) fn free_drive_letter(taken: &[String]) -> Option<String> {
    let taken: Vec<char> = taken.iter().filter_map(|m| drive_letter(m)).collect();
    ('R'..='Z')
        .chain('D'..='Q')
        .filter(|letter| !taken.contains(letter))
        .find(|letter| !cfg!(windows) || !Path::new(&format!("{letter}:\\")).exists())
        .map(|letter| format!("{letter}:"))
}

/// The first conflict of `wanted` with the running `others`.
pub(crate) fn conflict<'a>(
    wanted: &SessionSpec,
    others: impl IntoIterator<Item = &'a SessionSpec>,
    check_pool: bool,
) -> Option<Conflict> {
    let others: Vec<&SessionSpec> = others.into_iter().collect();
    if others.is_empty() {
        return None;
    }
    if check_pool {
        if let Some(other) = others.iter().find(|o| o.pool.trim() == wanted.pool.trim()) {
            return Some(Conflict::Pool(other.pool.clone()));
        }
    }
    let mine: Vec<&String> = std::iter::once(&wanted.workspace)
        .chain(&wanted.reads)
        .collect();
    for other in &others {
        let theirs = std::iter::once(&other.workspace).chain(&other.reads);
        if theirs
            .flat_map(|t| mine.iter().map(move |m| (t, *m)))
            .any(|(t, m)| workspaces_overlap(t, m))
        {
            return Some(Conflict::Workspace(other.pool.clone()));
        }
    }
    let key = mount_key(&wanted.mountpoint)?;
    let other = others
        .iter()
        .find(|o| mount_key(&o.mountpoint).as_ref() == Some(&key))?;
    let suggestion = drive_letter(&wanted.mountpoint).and_then(|_| {
        let taken: Vec<String> = others.iter().map(|o| o.mountpoint.clone()).collect();
        free_drive_letter(&taken)
    });
    Some(Conflict::Mountpoint(other.pool.clone(), suggestion))
}

/// Entries registered by independent processes; these never grant stop ownership.
#[derive(Clone)]
struct ExternalMount {
    pid: u32,
    confirmed: bool,
    spec: SessionSpec,
}

fn external_mounts() -> Vec<ExternalMount> {
    if cfg!(test) {
        return Vec::new();
    }
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static CACHE: Mutex<Option<(Instant, Vec<ExternalMount>)>> = Mutex::new(None);
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((read, mounts)) = cache.as_ref() {
        if read.elapsed() < Duration::from_secs(2) {
            return mounts.clone();
        }
    }
    let mounts: Vec<_> = crate::monitor::active_mounts()
        .into_iter()
        .map(|entry| {
            let confirmed = crate::monitor::registry::presence(&entry)
                == crate::monitor::registry::Presence::Confirmed;
            ExternalMount {
                pid: entry.pid,
                confirmed,
                spec: SessionSpec {
                    pool: entry.pool,
                    workspace: entry.workspace,
                    mountpoint: entry.mountpoint,
                    frontend: None,
                    reads: Vec::new(),
                },
            }
        })
        .collect();
    *cache = Some((Instant::now(), mounts.clone()));
    mounts
}

fn is_owned_manual(entry: &ExternalMount, running: &[&MountSession]) -> bool {
    entry.confirmed
        && running.iter().any(|session| {
            session.is_mounted()
                && !session.login
                && session.runner.child_pid() == Some(entry.pid)
                && session.spec.as_ref().is_some_and(|spec| {
                    spec.pool == entry.spec.pool
                        && same_workspace(&spec.workspace, &entry.spec.workspace)
                        && mount_key(&spec.mountpoint) == mount_key(&entry.spec.mountpoint)
                })
        })
}

impl MountForm {
    /// Read-only join to the app's existing samples. Never stat a mounted path
    /// on the UI thread, or infer permission to stop a process from status.
    pub(super) fn delivery(
        &self,
        id: MountSessionId,
        monitoring: &MonitoringState,
        now: u64,
    ) -> Option<DeliveryView> {
        let session = if id == self.session.id {
            &self.session
        } else {
            self.background.get(&id)?
        };
        if !session.is_mounted() {
            return None;
        }
        let pid = session.runner.child_pid()?;
        let spec = session.spec.as_ref()?;
        let expected = spec.frontend?.cli_value();
        // The CLI can fall back from native to DAV on auto startup. Do not
        // widen explicit frontend or read-only requests, or reuse another run.
        let auto_dav = session
            .profile
            .as_ref()
            .is_some_and(|p| p.frontend == crate::cli::Frontend::Auto && !p.native_read_only);
        // Same lexical normalization as MountMonitor::start, never canonicalize.
        if !Path::new(&spec.workspace).is_absolute() {
            return None;
        }
        let workspace = std::path::absolute(&spec.workspace).ok()?;
        let target = mount_key(&spec.mountpoint)?;
        let mut candidates = monitoring.mounts.iter().filter(|m| {
            let e = &m.entry;
            e.pid == pid
                && e.pool == spec.pool
                && Path::new(&e.workspace) == workspace
                && mount_key(&e.mountpoint).as_ref() == Some(&target)
        });
        let mount = candidates.next()?;
        let actual = mount.entry.frontend.as_str();
        if candidates.next().is_some() || !(actual == expected || (auto_dav && actual == "dav")) {
            return None;
        }
        let status = mount.status.as_ref()?;
        let key = status.publication.as_ref()?.control_key.as_deref()?;
        if key != crate::monitor::model::control_key(&session.control.as_ref()?.path().join("stop"))
        {
            return None;
        }
        DeliveryView::for_mount(&mount.entry, status, now)
    }

    pub(super) fn other_running(&self) -> impl Iterator<Item = &SessionSpec> {
        self.background
            .values()
            .filter(|s| s.is_running())
            .filter_map(|s| s.spec.as_ref())
    }

    pub(crate) fn conflict(&self, action: u8) -> Option<Conflict> {
        self.conflict_for(action, false)
    }

    pub(super) fn conflict_for(&self, action: u8, login: bool) -> Option<Conflict> {
        if let Some((pool, workspace)) = crate::drive_history::app_session::reservation() {
            let active = SessionSpec { pool, workspace, mountpoint: String::new(), frontend: None, reads: vec![] };
            if let Some(blocked) = conflict(&self.spec_for(action), [&active], true) {
                return Some(blocked);
            }
        }
        self.conflict_with(action, login, &external_mounts())
    }

    pub(crate) fn explorer_conflict(&self, pool: &str, workspace: &str) -> Option<Conflict> {
        let wanted = SessionSpec { pool: pool.into(), workspace: workspace.into(), mountpoint: String::new(), frontend: None, reads: vec![] };
        let external = external_mounts();
        let selected = self.session.spec.as_ref().filter(|_| self.session.is_running());
        let others = self.other_running().chain(selected).chain(external.iter().map(|e| &e.spec));
        for other in others {
            if let Some(blocked) = conflict(&wanted, [other], true) {
                return Some(blocked);
            }
            if workspaces_overlap(workspace, &other.mountpoint) {
                return Some(Conflict::Workspace(other.pool.clone()));
            }
        }
        None
    }

    fn conflict_with(
        &self,
        action: u8,
        login: bool,
        external: &[ExternalMount],
    ) -> Option<Conflict> {
        if self.session.is_running() {
            return Some(Conflict::Pool(self.pool.clone()));
        }
        let wanted = self.spec_for(action);
        let manual = action == 0 && !login;
        let specs = self.other_running().chain(external.iter().map(|m| &m.spec));
        if let Some(blocked) = conflict(&wanted, specs, !manual) {
            return Some(blocked);
        }
        if manual {
            let running: Vec<_> = self
                .background
                .values()
                .filter(|s| s.is_running())
                .collect();
            let same_pool = |p: &str| p.trim() == wanted.pool.trim();
            // The extra-mount feature is for manual mounts owned by this GUI.
            if running.iter().any(|s| {
                s.spec.as_ref().is_some_and(|spec| same_pool(&spec.pool))
                    && (!s.is_mounted() || s.login)
            }) || external
                .iter()
                .any(|m| same_pool(&m.spec.pool) && !is_owned_manual(m, &running))
            {
                return Some(Conflict::Pool(wanted.pool));
            }
        }
        None
    }

    pub(crate) fn mounted_sessions(&self) -> Vec<MountedSession> {
        let mut sessions: Vec<_> = std::iter::once(&self.session)
            .chain(self.background.values())
            .filter(|s| s.is_running())
            .filter_map(|s| {
                let spec = s.spec.as_ref()?;
                let mounted = s.is_mounted();
                Some(MountedSession {
                    id: s.id,
                    pool: spec.pool.clone(),
                    workspace: PathBuf::from(spec.workspace.trim()),
                    mountpoint: if mounted {
                        spec.mountpoint.trim().to_string()
                    } else {
                        String::new()
                    },
                    frontend: spec
                        .frontend
                        .filter(|_| mounted)
                        .map(frontend_label)
                        .unwrap_or(""),
                    mounted,
                    stopping: s.stopping,
                    selected: s.id == self.session.id,
                })
            })
            .collect();
        sessions
            .sort_by(|a, b| (&a.pool, &a.mountpoint, a.id).cmp(&(&b.pool, &b.mountpoint, b.id)));
        sessions
    }

    pub(super) fn finished_background(&self) -> Vec<(MountSessionId, SessionSpec)> {
        self.background
            .iter()
            .filter(|(_, s)| !s.is_running())
            .filter_map(|(&id, s)| s.spec.clone().map(|spec| (id, spec)))
            .collect()
    }

    pub(crate) fn any_running(&self) -> bool {
        self.session.is_running() || self.background.values().any(MountSession::is_running)
    }

    /// A pool-only view cannot guess which workspace owns its unpublished files.
    pub(crate) fn has_multiple_workspaces(&self, pool: &str) -> bool {
        let external = external_mounts();
        let owned = std::iter::once(&self.session)
            .chain(self.background.values())
            .filter(|session| session.is_mounted())
            .filter_map(|session| session.spec.as_ref());
        let mut paths = owned
            .chain(external.iter().map(|m| &m.spec))
            .filter(|spec| spec.pool == pool && !spec.workspace.trim().is_empty());
        let Some(first) = paths.next() else {
            return false;
        };
        paths.any(|other| !same_workspace(&first.workspace, &other.workspace))
    }

    /// Only a GUI-owned live session may receive its own stop-file request.
    pub(super) fn stop_session(&mut self, id: MountSessionId) -> Result<(), String> {
        if id == self.session.id {
            return self.request_stop();
        }
        self.background
            .get_mut(&id)
            .ok_or_else(|| crate::gui::i18n::tr("This mount session has ended.").to_string())?
            .request_stop()
    }

    pub(crate) fn stop_all(&mut self) {
        let sessions = std::iter::once(&mut self.session).chain(self.background.values_mut());
        for session in sessions.filter(|s| s.is_running() && !s.stopping) {
            let _ = session.request_stop();
        }
    }

    pub(super) fn avoid_taken_drive_letter(&mut self) {
        if let Some(Conflict::Mountpoint(_, Some(free))) = self.conflict(0) {
            self.mountpoint = free;
        }
    }

    pub(super) fn suggest_extra_mountpoint(&mut self) {
        if cfg!(windows) {
            let taken: Vec<_> = self
                .other_running()
                .map(|s| s.mountpoint.clone())
                .chain(external_mounts().into_iter().map(|m| m.spec.mountpoint))
                .collect();
            self.mountpoint = free_drive_letter(&taken).unwrap_or_default();
        }
    }
}

#[cfg(test)]
mod ownership_tests {
    use super::*;

    #[test]
    fn an_external_record_only_matches_the_verified_exact_manual_child() {
        let root = tempfile::tempdir().unwrap();
        let mut form = MountForm::default();
        form.pool = "P".into();
        form.workspace = root.path().join("second").display().to_string();
        form.mountpoint = "S:".into();
        let spec = SessionSpec {
            pool: "P".into(),
            workspace: root.path().join("first").display().to_string(),
            mountpoint: "R:".into(),
            frontend: Some(crate::cli::Frontend::Winfsp),
            reads: vec![],
        };
        let mut owned = MountSession::fake_running(spec.clone(), None);
        owned.runner.fake_child_started(4321);
        let id = owned.id;
        form.background.insert(id, owned);
        let mut observed = ExternalMount {
            pid: 4321,
            confirmed: true,
            spec,
        };
        assert_eq!(
            form.conflict_with(0, false, std::slice::from_ref(&observed)),
            None
        );
        let blocked = Some(Conflict::Pool("P".into()));
        observed.pid = 4322;
        assert_eq!(
            form.conflict_with(0, false, std::slice::from_ref(&observed)),
            blocked
        );
        observed.pid = 4321;
        observed.confirmed = false;
        assert_eq!(
            form.conflict_with(0, false, std::slice::from_ref(&observed)),
            blocked
        );
        observed.confirmed = true;
        observed.spec.mountpoint = "T:".into();
        assert_eq!(
            form.conflict_with(0, false, std::slice::from_ref(&observed)),
            blocked
        );
        observed.spec.mountpoint = "R:".into();
        form.background.get_mut(&id).unwrap().login = true;
        assert_eq!(
            form.conflict_with(0, false, std::slice::from_ref(&observed)),
            blocked
        );
        form.background.get_mut(&id).unwrap().login = false;
        form.background.get_mut(&id).unwrap().last_action = 1;
        assert_eq!(form.conflict_with(0, false, &[]), blocked);
    }
}
