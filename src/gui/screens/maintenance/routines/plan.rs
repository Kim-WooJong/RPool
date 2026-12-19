//! Typed, session-only maintenance schedules. No arbitrary commands or keys.
use crate::gui::i18n::tr;
use crate::gui::task::{JobStatus, LogKind, TaskRunner};
use std::ffi::OsString;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Kind {
    #[default]
    Snapshot,
    Verify,
    Scrub,
    Drill,
}
impl Kind {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Snapshot => tr("Strict folder backup"),
            Self::Verify => tr("Verify latest backup"),
            Self::Scrub => tr("Full archive scrub"),
            Self::Drill => tr("Restore drill"),
        }
    }
    fn task(self) -> &'static str {
        match self {
            Self::Snapshot => "Scheduled folder backup",
            Self::Verify => "Scheduled backup verification",
            Self::Scrub => "Scheduled integrity scrub",
            Self::Drill => "Scheduled restore drill",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Draft {
    pub kind: Kind,
    pub pool: String,
    pub name: String,
    pub path: String,
    pub routes: String,
    pub snapshot: String,
    pub hours: u64,
}
impl Default for Draft {
    fn default() -> Self {
        Self {
            kind: Kind::Verify,
            pool: String::new(),
            name: String::new(),
            path: String::new(),
            routes: String::new(),
            snapshot: String::new(),
            hours: 24,
        }
    }
}

fn absolute(text: &str) -> bool {
    Path::new(text).is_absolute() && text.trim() == text && !text.chars().any(char::is_control)
}

impl Draft {
    pub(super) fn valid(&self) -> bool {
        if !crate::backup::STRICT_SCHEDULES && (self.kind == Kind::Snapshot || !self.routes.is_empty()) {
            return false;
        }
        if ![1, 6, 12, 24, 168].contains(&self.hours) {
            return false;
        }
        if self.kind == Kind::Scrub {
            return absolute(&self.path);
        }
        crate::pool::validate_pool_name(&self.pool).is_ok()
            && !matches!(self.pool.as_str(), "." | "..")
            && (self.routes.is_empty() || absolute(&self.routes))
            && (1..=32).contains(&self.name.len())
            && self
                .name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && (self.kind == Kind::Verify
                || (self.kind == Kind::Drill && absolute(&self.path) && self.hours >= 24
                    && self.snapshot.strip_prefix(&format!("bki-v1-{}-", self.name))
                    .and_then(|s| s.split_once('-')).is_some_and(|(ms, nonce)| {
                        ms.len() == 16 && nonce.len() == 32 && ms.bytes().chain(nonce.bytes()).all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                    }))
                || (self.kind == Kind::Snapshot && cfg!(any(target_os = "macos", target_os = "linux"))
                    && absolute(&self.path)
                    && absolute(&self.routes)))
    }
    pub(super) fn conflicts(&self, other: &Self) -> bool {
        self.kind == other.kind
            && if self.kind == Kind::Scrub {
                self.path == other.path
            } else {
                self.pool == other.pool && self.name == other.name
            }
    }
    pub(super) fn label(&self) -> String {
        let target = if self.kind == Kind::Scrub {
            self.path.clone()
        } else {
            format!("{} / {}", self.pool, self.name)
        };
        format!("{} · {target} · {} h", self.kind.title(), self.hours)
    }
    /// Bind what the user reviewed. Only compare inside this process; the
    /// strict CLI also validates the original filesystem identity and route.
    pub(super) fn binding(&self, rclone: &str) -> Option<blake3::Hash> {
        if !self.valid() {
            return None;
        }
        let store = crate::pool::load_pool_store().ok()?;
        let pool = if self.kind == Kind::Scrub {
            None
        } else {
            Some(store.pools.get(&self.pool)?)
        };
        let roots = crate::remote_root::load_remote_root_store().ok()?;
        let route_digest = if self.routes.is_empty() {
            None
        } else {
            let path = Path::new(&self.routes);
            let meta = std::fs::symlink_metadata(path).ok()?;
            if !meta.is_file() || meta.len() > 1024 * 1024 { return None; }
            Some(*blake3::hash(&std::fs::read(path).ok()?).as_bytes())
        };
        let bytes = serde_json::to_vec(&(rclone, pool, roots.roots, route_digest)).ok()?;
        Some(blake3::hash(&bytes))
    }
    fn args(&self, bound: u64) -> Vec<OsString> {
        if self.kind == Kind::Scrub {
            return vec![
                "scrub".into(),
                self.path.as_str().into(),
                "--workers=2".into(),
            ];
        }
        let mut args: Vec<OsString> = vec![
            "backup".into(),
            format!("--pool={}", self.pool).into(),
            format!("--name={}", self.name).into(),
        ];
        if !self.routes.is_empty() {
            args.push(format!("--sftp-routes={}", self.routes).into());
        }
        match self.kind {
            Kind::Snapshot => {
                args.push("run-due".into());
                args.push(self.path.as_str().into());
                args.push(format!("--since-unix={bound}").into());
            }
            Kind::Verify => {
                args.push("verify-due".into());
                args.push(format!("--since-unix={bound}").into());
            }
            Kind::Drill => {
                let to = Path::new(&self.path).join(format!("drill-{}-{bound}",self.snapshot));
                args.push("restore-drill".into());
                args.push(self.snapshot.as_str().into());
                args.push("--to".into());
                args.push(to.into_os_string());
            }
            Kind::Scrub => unreachable!(),
        }
        args
    }
}

#[derive(Debug)]
pub(super) struct Plan {
    pub draft: Draft,
    pub binding: blake3::Hash,
    pub enabled: bool,
    pub next: u64,
    pub last_success: Option<u64>,
    pub notice: Option<&'static str>,
    bound: u64,
}
impl Plan {
    pub(super) fn new(draft: Draft, binding: blake3::Hash) -> Self {
        Self {
            draft,
            binding,
            enabled: true,
            next: 0,
            last_success: None,
            notice: None,
            bound: 0,
        }
    }
    fn hold(&mut self) {
        self.enabled = false;
        self.notice = Some("Paused. Review the job result and settings before enabling again.");
    }
    pub(super) fn start(&mut self, task: &mut TaskRunner, rclone: &str, now: u64) -> bool {
        let period = self.draft.hours * 3600;
        let bound = now - now % period;
        if bound == 0 || bound < self.bound || self.draft.binding(rclone) != Some(self.binding) {
            self.hold();
            return false;
        }
        self.bound = bound;
        self.notice = None;
        if task
            .start_rpool(self.draft.kind.task(), rclone, self.draft.args(bound))
            .is_err()
        {
            self.hold();
            return false;
        }
        true
    }
    pub(super) fn finish(&mut self, task: &TaskRunner, status: JobStatus, now: u64) {
        if status != JobStatus::Completed
            || now < self.bound
            || task
                .last_task()
                .is_none_or(|t| t.name != self.draft.kind.task())
        {
            self.hold();
            return;
        }
        // run-due may have reconciled only an older interrupted ID. Never
        // infer that the current period was covered from exit status alone.
        if self.draft.kind == Kind::Snapshot {
            let prefix = format!("snapshot=bki-v1-{}-", self.draft.name);
            let timestamp = task
                .logs()
                .iter()
                .rev()
                .filter(|line| matches!(line.kind, LogKind::Stdout))
                .find_map(|line| line.text.strip_prefix(&prefix))
                .and_then(|tail| tail.split_whitespace().next())
                .and_then(|id| id.split_once('-'))
                .filter(|(ms, nonce)| {
                    ms.len() == 16
                        && nonce.len() == 32
                        && nonce.bytes().all(|b| b.is_ascii_hexdigit())
                })
                .and_then(|(ms, _)| u64::from_str_radix(ms, 16).ok())
                .map(|ms| ms / 1000);
            match timestamp {
                Some(t) if t > 0 && t < self.bound => {
                    self.next = now.saturating_add(300);
                    self.notice =
                        Some("An earlier backup resumed. The current period is still due.");
                    return;
                }
                Some(t) if t >= self.bound && t <= now => (),
                _ => {
                    self.hold();
                    return;
                }
            }
        }
        self.last_success = Some(now);
        self.next = self.bound.saturating_add(self.draft.hours * 3600);
    }
}
