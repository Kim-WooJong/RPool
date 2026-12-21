//! Native, disposable qualification of the launcher's signed engine switch.
//!
//! One `#[ignore]` test. The parent run only checks the CI guard, makes a
//! unique private folder under the runner's user folder, copies this very test
//! binary there as `rpool-gui` and runs the same test in that copy (the child).
//! Only the child touches an "installation": two inert fake engines (plain
//! deterministic data, never executed), a staged candidate, a synthetic signed
//! proof and a fake spawn callback. No engine, GUI, network, installer or
//! operator file is involved. Product code is called unchanged
//! (`apply::start`, `proof::verify`, `State`, `disk`); nothing is weakened.
//!
//! Where the platform protection refuses (elevated Windows), activation is NOT
//! claimed: the refusal itself and the platform independent checks are verified
//! and a different final text is printed.
use crate::disk::{self, clock, digest, required, Install, ENGINE, GATE, LAUNCHER};
use crate::state::{Installed, Mode, Pending, State, Trial, NEXT, PREVIOUS};
use crate::{apply, proof};
use data_encoding::HEXLOWER;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::{self, sleep, JoinHandle};
use std::time::{Duration, Instant};
use tempfile::{Builder, NamedTempFile};

/// Public synthetic test seed (same as the proof contract tests); never a release key.
const SEED: [u8; 32] = [0x42; 32];
/// A second public synthetic seed for the wrong-signer case.
const OTHER_SEED: [u8; 32] = [0x43; 32];
/// Installed (older) fake version: this build.
const FROM: &str = concat!("v", env!("CARGO_PKG_VERSION"));
/// Set only for the copied child process.
const CHILD: &str = "RPOOL_UPDATER_QA_CHILD";
/// Token file the child requires next to its own executable.
const MARKER: &str = "qa-root.marker";
/// Name prefix of the disposable folder.
const PREFIX: &str = "rpool-updater-qa-";
/// Content the launcher requires in the lifetime gate.
const GATE_MARKER: &[u8] = b"rpool-runtime-v1\n";
/// Fixed updater area name (private to `disk.rs`), used only for raw files.
const AREA: &str = ".rpool-updates-v1";
/// Fixed state file name (private to `state.rs`), read raw for snapshots.
const STATE: &str = "state.json";
/// Every shipped target name.
const TARGETS: [&str; 4] = ["windows-x86_64", "macos-arm64", "macos-x86_64", "linux-x86_64"];
/// Last line when the real activation, rollback and lock cycle was verified.
const FULL: &str = "RPOOL-UPDATER-QUALIFICATION: PASS activation=verified";
/// Last line when the platform refused activation; NOT an activation pass.
const PARTIAL: &str = "RPOOL-UPDATER-QUALIFICATION: PARTIAL activation=refused-elevated-windows independent-checks=verified";

/// Lowercase SHA-256 hex.
fn sha(bytes: &[u8]) -> String {
    HEXLOWER.encode(&Sha256::digest(bytes))
}

/// SHA-256 of a file read raw (observation only), `None` if unreadable.
fn digest_of(path: &Path) -> Option<String> {
    fs::read(path).ok().map(|bytes| sha(&bytes))
}

/// Deterministic inert bytes: a text header and a SHA-256 counter stream.
fn inert(label: &str, len: usize) -> Vec<u8> {
    let mut out = format!("RPOOL-QA-INERT-DATA {label}\n").into_bytes();
    let mut n = 0u32;
    while out.len() < len {
        out.extend_from_slice(&Sha256::digest([label.as_bytes(), &n.to_le_bytes()].concat()));
        n += 1;
    }
    out.truncate(len);
    out
}

/// Replaces `path` by `bytes` through the product's own atomic commit.
fn put(path: &Path, bytes: &[u8]) {
    let mut tmp = NamedTempFile::new_in(path.parent().unwrap()).unwrap();
    tmp.write_all(bytes).unwrap();
    disk::commit(tmp, path).unwrap();
}

/// The installed version with its patch number raised by `n`.
fn tag_plus(n: u32) -> String {
    let [x, y, z] = proof::version(FROM).unwrap();
    format!("v{x}.{y}.{}", z + n)
}

/// The data fields of a proof.
struct Spec {
    /// Offered tag.
    tag: String,
    /// Target name.
    target: String,
    /// Engine size.
    size: u64,
    /// Engine SHA-256 hex.
    sha: String,
    /// Expiry, unix seconds.
    expires: u64,
    /// Oldest installed version allowed.
    minimum: String,
}

impl Spec {
    /// Magic line plus fields, each LF-terminated: exactly the signed bytes.
    fn head(&self) -> String {
        format!(
            "RPOOL-UPDATE-V1\n{}\n{}\n{}\n{}\n{}\n{}\n",
            self.tag, self.target, self.size, self.sha, self.expires, self.minimum
        )
    }
}

/// `head` followed by the signature line.
fn assemble(head: &str, signature: &[u8; 64]) -> Vec<u8> {
    format!("{head}{}\n", HEXLOWER.encode(signature)).into_bytes()
}

/// `head` signed by `seed`.
fn signed(head: &str, seed: &[u8; 32]) -> Vec<u8> {
    assemble(head, &SigningKey::from_bytes(seed).sign(head.as_bytes()).to_bytes())
}

/// The two fake engine versions and the proofs derived from them.
struct Data {
    /// Inert bytes of the installed engine.
    old: Vec<u8>,
    /// Inert bytes of the staged candidate.
    new: Vec<u8>,
    /// Tag of the candidate.
    tag: String,
}

impl Data {
    /// Fixed fixture; the sizes cross the 64 KiB streaming buffer.
    fn new() -> Self {
        Self { old: inert("old", 150_001), new: inert("new", 190_003), tag: tag_plus(1) }
    }

    /// A valid proof for the candidate on this target.
    fn spec(&self) -> Spec {
        Spec {
            tag: self.tag.clone(),
            target: proof::target().expect("unsupported target").into(),
            size: self.new.len() as u64,
            sha: sha(&self.new),
            expires: clock().unwrap() + 3600,
            minimum: FROM.into(),
        }
    }

    /// The valid, signed proof.
    fn good(&self) -> Vec<u8> {
        signed(&self.spec().head(), &SEED)
    }

    /// Proofs that `proof::verify` itself must reject.
    fn bad(&self) -> Vec<(&'static str, Vec<u8>)> {
        let now = clock().unwrap();
        let [major, ..] = proof::version(FROM).unwrap();
        let other = TARGETS.into_iter().find(|t| Some(*t) != proof::target()).unwrap();
        let with = |edit: &dyn Fn(&mut Spec)| {
            let mut spec = self.spec();
            edit(&mut spec);
            signed(&spec.head(), &SEED)
        };
        let good = self.good();
        let mut flipped = good.clone();
        let at = flipped.len() - 129;
        flipped[at] = if flipped[at] == b'0' { b'1' } else { b'0' };
        let mut bigger = self.spec();
        bigger.size += 1;
        let mut trailing = good.clone();
        trailing.push(b'\n');
        let mut huge = good.clone();
        huge.resize(2049, b'\n');
        let sig = SigningKey::from_bytes(&SEED).sign(self.spec().head().as_bytes()).to_bytes();
        vec![
            ("proof: other platform", with(&|s| s.target = other.into())),
            ("proof: expired", with(&|s| s.expires = now - 10)),
            ("proof: not newer", with(&|s| s.tag = FROM.into())),
            ("proof: other major", with(&|s| s.tag = format!("v{}.0.0", major + 1))),
            ("proof: minimum above installed", with(&|s| s.minimum = s.tag.clone())),
            ("proof: non-strict tag", with(&|s| s.tag = format!("{}-rc.1", s.tag))),
            ("proof: other signer", signed(&self.spec().head(), &OTHER_SEED)),
            ("proof: signature bit flipped", flipped),
            ("proof: signed prefix edited", assemble(&bigger.head(), &sig)),
            ("proof: trailing LF", trailing),
            ("proof: truncated", good[..good.len() - 9].to_vec()),
            ("proof: oversized", huge),
        ]
    }

    /// Validly signed proofs describing other content than the staged bytes.
    fn wrong_content(&self) -> Vec<(&'static str, Vec<u8>)> {
        let mut size = self.spec();
        size.size += 1;
        let mut hash = self.spec();
        hash.sha = sha(&self.old);
        vec![
            ("proof: signed size differs from staged bytes", signed(&size.head(), &SEED)),
            ("proof: signed hash describes other bytes", signed(&hash.head(), &SEED)),
        ]
    }
}

/// Platform independent checks; none of them needs an activated installation.
fn independent(dir: &Path, data: &Data) {
    let now = clock().unwrap();
    let release = proof::verify(&data.good(), FROM, now).unwrap();
    assert_eq!(release.tag, data.tag);
    assert_eq!(release.size, data.new.len() as u64);
    assert_eq!(release.sha256, sha(&data.new));
    release.check(&data.new).unwrap();
    let mut flipped = data.new.clone();
    flipped[777] ^= 1;
    for (name, bytes) in [("flipped", flipped), ("shortened", data.new[1..].to_vec()), ("old", data.old.clone())] {
        assert!(release.check(&bytes).is_err(), "content accepted: {name}");
    }
    for (name, bytes) in data.bad() {
        assert!(proof::verify(&bytes, FROM, now).is_err(), "accepted: {name}");
    }
    for (name, bytes) in data.wrong_content() {
        proof::verify(&bytes, FROM, now).unwrap().check(&data.new).expect_err(name);
    }
    let [x, y, z] = proof::version(FROM).unwrap();
    let mut froms = vec![data.tag.clone(), FROM[1..].to_string(), format!("v{x}.{y}")];
    if z > 0 {
        froms.push(format!("v{x}.{y}.{}", z - 1));
    }
    let good = data.good();
    for from in froms {
        assert!(proof::verify(&good, &from, now).is_err(), "installed version accepted: {from}");
    }
    let scratch = dir.join("scratch.bin");
    put(&scratch, b"");
    assert!(digest(required(&scratch).unwrap(), None).is_err(), "empty engine accepted");
    put(&scratch, &data.new);
    let (len, hash) = digest(required(&scratch).unwrap(), None).unwrap();
    assert!(len == data.new.len() as u64 && hash == sha(&data.new));
    #[cfg(unix)]
    {
        let link = dir.join("link.bin");
        std::os::unix::fs::symlink(&scratch, &link).unwrap();
        assert!(required(&link).is_err(), "link accepted as an engine");
        fs::remove_file(&link).unwrap();
    }
    fs::remove_file(&scratch).unwrap();
    println!("qa ok: independent signature, policy, integrity and file checks");
}

/// Everything the launcher may touch, as hashes and names.
#[derive(Debug, PartialEq, Eq)]
struct Snap {
    /// Active engine.
    engine: Option<String>,
    /// Staged candidate.
    next: Option<String>,
    /// Backup of the previous engine.
    previous: Option<String>,
    /// Updater record.
    state: Option<String>,
    /// Sorted names in the install folder.
    dir: Vec<String>,
    /// Sorted names in the updater area.
    area: Vec<String>,
}

/// What a fake launch callback observed at the moment it was called.
struct Seen {
    /// Hash of the active engine.
    engine: String,
    /// Whether the write-ahead trial receipt was on disk.
    trial: bool,
}

/// Result of one `apply::start` call.
struct Run {
    /// Return value of `start`.
    result: Result<(), String>,
    /// One entry per fake launch.
    seen: Vec<Seen>,
}

/// A protected disposable installation with two fake engines.
struct Lab {
    /// Canonical install folder (the copied `rpool-gui` lives here).
    dir: PathBuf,
    /// The product's view of it.
    install: Install,
    /// Fixture data.
    data: Data,
}

impl Lab {
    /// Creates the updater area, its lock and the lifetime gate.
    fn new(install: Install, data: Data) -> Self {
        drop(install.transaction(true).unwrap());
        let lab = Self { dir: install.dir.clone(), install, data };
        put(&lab.dir.join(GATE), GATE_MARKER);
        lab
    }

    /// Active engine path.
    fn engine(&self) -> PathBuf {
        self.dir.join(ENGINE)
    }

    /// Staged candidate path.
    fn next(&self) -> PathBuf {
        self.install.area.join(NEXT)
    }

    /// Backup path.
    fn previous(&self) -> PathBuf {
        self.install.area.join(PREVIOUS)
    }

    /// Current updater record.
    fn state(&self) -> State {
        State::load(&self.install).unwrap()
    }

    /// Writes the updater record.
    fn save(&self, state: &mut State) {
        state.save(&self.install).unwrap();
    }

    /// A pending receipt for `proof`, from the installed fake version.
    fn pending(&self, proof: &[u8]) -> Pending {
        Pending { from: FROM.into(), before_hash: sha(&self.data.old), proof: String::from_utf8(proof.to_vec()).unwrap() }
    }

    /// Files and record of an opted-in, staged, not yet applied update.
    fn baseline(&self, proof: &[u8]) -> State {
        put(&self.engine(), &self.data.old);
        put(&self.next(), &self.data.new);
        let _ = fs::remove_file(self.previous());
        let mut state = State::fresh(&self.install);
        state.mode = Mode::Automatic;
        state.last_check = 1;
        state.highest = Some(self.data.tag.clone());
        state.installed = Some(Installed { tag: FROM.into(), hash: sha(&self.data.old) });
        state.pending = Some(self.pending(proof));
        state
    }

    /// Writes the baseline after `edit`.
    fn arm(&self, proof: &[u8], edit: impl FnOnce(&Lab, &mut State)) {
        let mut state = self.baseline(proof);
        edit(self, &mut state);
        self.save(&mut state);
    }

    /// Observation of the whole installation.
    fn snap(&self) -> Snap {
        let list = |dir: &Path| {
            let mut names: Vec<String> =
                fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        };
        Snap {
            engine: digest_of(&self.engine()),
            next: digest_of(&self.next()),
            previous: digest_of(&self.previous()),
            state: digest_of(&self.install.area.join(STATE)),
            dir: list(&self.dir),
            area: list(&self.install.area),
        }
    }

    /// The product's `start` with a scripted fake spawn; `hook(n)` runs inside launch `n`.
    fn run(&self, script: Vec<Result<(), String>>, mut hook: impl FnMut(usize)) -> Run {
        let mut script = script.into_iter();
        let mut seen = Vec::new();
        let result = apply::start(|| {
            let n = seen.len();
            let trial = State::load(&self.install).unwrap().trial.is_some();
            seen.push(Seen { engine: digest_of(&self.engine()).unwrap(), trial });
            hook(n);
            script.next().unwrap_or(Ok(()))
        });
        Run { result, seen }
    }

    /// `start` must launch once and leave every byte of the installation as it was.
    fn idle(&self, name: &str) {
        let before = self.snap();
        let run = self.run(vec![], |_| {});
        assert!(run.result.is_ok(), "{name}: {:?}", run.result);
        assert_eq!(run.seen.len(), 1, "{name}: launch count");
        assert_eq!(self.snap(), before, "{name}: installation changed");
        println!("qa ok: {name}");
    }

    /// Arms the baseline with `edit`, then requires [`Lab::idle`].
    fn blocked(&self, name: &str, proof: &[u8], edit: impl FnOnce(&Lab, &mut State)) {
        self.arm(proof, edit);
        self.idle(name);
    }

    /// Asserts the engine and trial hash seen/held after a failed recovery.
    fn stuck(&self, engine: &str, run: &Run, launches: usize, message: &str) {
        assert!(run.result.as_ref().is_err_and(|e| e.contains(message)), "{:?}", run.result);
        assert_eq!(run.seen.len(), launches);
        assert_eq!(digest_of(&self.engine()).as_deref(), Some(engine));
        let state = self.state();
        assert!(state.trial.is_some() && state.mode == Mode::Automatic, "trial receipt must survive");
    }
}

/// Full cycle on a protected installation.
fn activation(data: Data) {
    let install = Install::locate(LAUNCHER).unwrap_or_else(|e| panic!("this host cannot hold a protected installation: {e:#}"));
    let lab = Lab::new(install, data);
    let good = lab.data.good();
    let (old_h, new_h) = (sha(&lab.data.old), sha(&lab.data.new));

    // Corrupt, foreign, expired or wrong-platform proofs and mismatching content.
    for (name, bytes) in lab.data.bad().into_iter().chain(lab.data.wrong_content()) {
        lab.blocked(name, &bytes, |_, _| {});
    }
    lab.blocked("staged bytes: one bit flipped", &good, |l, _| {
        let mut bytes = l.data.new.clone();
        bytes[1000] ^= 1;
        put(&l.next(), &bytes);
    });
    lab.blocked("staged bytes: truncated", &good, |l, _| put(&l.next(), &l.data.new[..l.data.new.len() - 1]));
    lab.blocked("staged bytes: extended", &good, |l, _| put(&l.next(), &[l.data.new.as_slice(), &[0u8][..]].concat()));
    lab.blocked("staged bytes: missing", &good, |l, _| fs::remove_file(l.next()).unwrap());
    lab.blocked("installed engine differs from receipt", &good, |l, _| put(&l.engine(), &inert("foreign", 4096)));
    lab.blocked("receipt: another version installed", &good, |_, s| {
        s.installed = Some(Installed { tag: FROM.into(), hash: sha(b"other") });
    });
    lab.blocked("receipt: superseded", &good, |_, s| s.highest = Some(tag_plus(2)));
    lab.blocked("receipt: clock moved backwards", &good, |_, s| s.last_check = clock().unwrap() + 1_000_000);

    // Cancellation: a withdrawn opt-in never activates, even with a valid staged update.
    lab.blocked("opt-out: notify only", &good, |_, s| s.mode = Mode::Notify);
    lab.blocked("opt-out: off", &good, |_, s| s.mode = Mode::Off);

    // Saving the write-ahead record must fail at the counter boundary. The
    // backup may have been made, but launch must still see the original engine.
    lab.arm(&good, |_, s| s.serial = u64::MAX - 1);
    assert_eq!(lab.state().serial, u64::MAX);
    let run = lab.run(vec![], |_| {});
    assert!(run.result.is_ok() && run.seen.len() == 1);
    assert!(run.seen[0].engine == old_h && !run.seen[0].trial);
    assert_eq!(digest_of(&lab.engine()).as_deref(), Some(old_h.as_str()));
    assert!(lab.state().pending.is_some() && lab.state().trial.is_none());
    println!("qa ok: failed write-ahead save kept the original engine runnable");

    // Interrupted before the rename: classified by bytes, held, never retried silently.
    lab.arm(&good, |_, s| {
        let pending = s.pending.take().unwrap();
        s.trial = Some(Trial { pending, verified_at: clock().unwrap() });
    });
    let run = lab.run(vec![], |_| {});
    assert!(run.result.is_ok() && run.seen.len() == 1 && run.seen[0].engine == old_h);
    let state = lab.state();
    assert!(state.mode == Mode::Notify && !state.rolled_back && state.pending.is_none() && state.trial.is_none());
    assert_eq!(digest_of(&lab.engine()).as_deref(), Some(old_h.as_str()));
    assert!(!lab.previous().exists());
    lab.idle("interrupted before rename: held, renewed opt-in required");

    // Locks: a running engine and a second updater both defer the switch without a trace.
    lab.arm(&good, |_, _| {});
    {
        let lease = File::open(lab.dir.join(GATE)).unwrap();
        lease.lock_shared().unwrap();
        lab.idle("running engine holds the shared lease");
    }
    {
        let _other = lab.install.transaction(false).unwrap();
        lab.idle("another updater holds the transaction lock");
    }
    fs::write(lab.dir.join(GATE), b"rpool-runtime-v0\n").unwrap();
    lab.idle("lifetime gate marker invalid");
    fs::write(lab.dir.join(GATE), GATE_MARKER).unwrap();

    // The same, untouched installation now switches: replacement.
    let run = lab.run(vec![], |_| {});
    assert!(run.result.is_ok(), "{:?}", run.result);
    assert_eq!(run.seen.len(), 1);
    assert!(run.seen[0].engine == new_h && run.seen[0].trial, "launch must follow the switch and a durable receipt");
    assert_eq!(digest_of(&lab.engine()).as_deref(), Some(new_h.as_str()));
    assert_eq!(digest_of(&lab.previous()).as_deref(), Some(old_h.as_str()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(lab.engine()).unwrap().permissions().mode() & 0o777, 0o700);
    }
    let state = lab.state();
    assert!(state.mode == Mode::Automatic && state.pending.is_none() && state.trial.is_none() && !state.rolled_back);
    let installed = state.installed.unwrap();
    assert!(installed.tag == lab.data.tag && installed.hash == new_h);
    println!("qa ok: signed update replaced the fake engine, previous copy kept");
    lab.idle("second start after activation");
    let mut state = lab.state();
    state.pending = Some(lab.pending(&good));
    lab.save(&mut state);
    lab.idle("replayed proof after activation");

    // Launch failure: restore the verified previous engine, hold, require renewed opt-in.
    lab.arm(&good, |_, _| {});
    let run = lab.run(vec![Err("fake spawn failure".into()), Ok(())], |_| {});
    assert!(run.result.is_ok(), "{:?}", run.result);
    assert_eq!(run.seen.len(), 2);
    assert!(run.seen[0].engine == new_h && run.seen[0].trial);
    assert!(run.seen[1].engine == old_h && !run.seen[1].trial);
    let state = lab.state();
    assert!(state.mode == Mode::Notify && state.rolled_back && state.pending.is_none() && state.trial.is_none());
    assert_eq!(state.last_check, 0);
    let installed = state.installed.unwrap();
    assert!(installed.tag == FROM && installed.hash == old_h);
    assert_eq!(digest_of(&lab.engine()).as_deref(), Some(old_h.as_str()));
    assert_eq!(digest_of(&lab.previous()).as_deref(), Some(old_h.as_str()));
    println!("qa ok: launch failure restored the previous engine");
    lab.idle("after rollback: renewed opt-in required");

    lab.arm(&good, |_, _| {});
    let run = lab.run(vec![Err("fake spawn failure".into()), Err("second fake failure".into())], |_| {});
    assert_eq!(run.result, Err("second fake failure".to_string()));
    assert_eq!(digest_of(&lab.engine()).as_deref(), Some(old_h.as_str()));
    println!("qa ok: restore succeeded, second launch failure reported");

    // Restore blocked by a corrupted backup: keep everything, never guess, then recover.
    lab.arm(&good, |_, _| {});
    let run = lab.run(vec![Err("fake spawn failure".into())], |n| {
        if n == 0 {
            let path = lab.previous();
            let mut bytes = fs::read(&path).unwrap();
            bytes[10] ^= 1;
            fs::write(&path, bytes).unwrap();
        }
    });
    lab.stuck(&new_h, &run, 1, "Preserve the previous copy");
    let run = lab.run(vec![], |_| {});
    lab.stuck(&new_h, &run, 0, "Cannot confirm the installed version");
    put(&lab.previous(), &lab.data.old);
    let run = lab.run(vec![], |_| {});
    assert!(run.result.is_ok() && run.seen.len() == 1 && run.seen[0].engine == new_h && run.seen[0].trial);
    let state = lab.state();
    assert!(state.trial.is_none() && state.mode == Mode::Automatic);
    assert_eq!(digest_of(&lab.engine()).as_deref(), Some(new_h.as_str()));
    assert_eq!(digest_of(&lab.previous()).as_deref(), Some(old_h.as_str()));
    println!("qa ok: corrupted backup blocked restore; repaired backup reconciled without reinstall");

    // Restore blocked by foreign engine bytes: they are never overwritten.
    lab.arm(&good, |_, _| {});
    let foreign = inert("foreign-engine", 5000);
    let run = lab.run(vec![Err("fake spawn failure".into())], |n| {
        if n == 0 {
            fs::write(lab.engine(), &foreign).unwrap();
        }
    });
    lab.stuck(&sha(&foreign), &run, 1, "Preserve the previous copy");
    assert_eq!(digest_of(&lab.previous()).as_deref(), Some(old_h.as_str()));
    let run = lab.run(vec![], |_| {});
    lab.stuck(&sha(&foreign), &run, 0, "Cannot confirm the installed version");
    println!("qa ok: unknown engine bytes were never overwritten");

    // Launcher lost after the rename but before spawn: reconcile the actual bytes.
    lab.arm(&good, |l, s| {
        put(&l.engine(), &l.data.new);
        put(&l.previous(), &l.data.old);
        let pending = s.pending.take().unwrap();
        s.trial = Some(Trial { pending, verified_at: clock().unwrap() });
        s.installed = Some(Installed { tag: l.data.tag.clone(), hash: sha(&l.data.new) });
    });
    let names = lab.snap();
    let run = lab.run(vec![], |_| {});
    assert!(run.result.is_ok() && run.seen.len() == 1 && run.seen[0].engine == new_h && run.seen[0].trial);
    assert!(lab.state().trial.is_none());
    let after = lab.snap();
    assert!((&after.engine, &after.previous, &after.dir, &after.area) == (&names.engine, &names.previous, &names.dir, &names.area));
    println!("qa ok: interrupted install after rename reconciled without reinstall");
}

/// Windows elevated sessions: activation is refused by the product, so it is not claimed.
fn refusal(dir: &Path, data: &Data) {
    let error = Install::locate(LAUNCHER).err().expect("an elevated Windows session must be refused").to_string();
    assert!(error.contains("no elevated updates"), "unexpected refusal reason: {error}");
    let (engine, area) = (dir.join(ENGINE), dir.join(AREA));
    put(&engine, &data.old);
    put(&dir.join(GATE), GATE_MARKER);
    fs::create_dir(&area).unwrap();
    put(&area.join(NEXT), &data.new);
    let before = (digest_of(&engine), digest_of(&area.join(NEXT)));
    let mut calls = 0;
    apply::start(|| {
        calls += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(before, (digest_of(&engine), digest_of(&area.join(NEXT))));
    assert!(!area.join(PREVIOUS).exists());
    println!("qa ok: elevated Windows refused activation and only launched; activation NOT verified here");
}

/// Whether this process is an elevated Windows administrator.
#[cfg(windows)]
fn elevated() -> bool {
    // SAFETY: shell API takes no parameters.
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}

/// Elevation is a Windows-only refusal reason.
#[cfg(not(windows))]
fn elevated() -> bool {
    false
}

/// The copied process: refuses to run anywhere but in the marked disposable folder.
fn child(token: OsString) {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().to_path_buf();
    assert!(exe.file_name().is_some_and(|n| n == LAUNCHER), "child guard: not the rpool-gui copy");
    assert!(dir.file_name().is_some_and(|n| n.to_string_lossy().starts_with(PREFIX)), "child guard: folder");
    assert!(fs::read(dir.join(MARKER)).is_ok_and(|m| m == token.as_encoded_bytes()), "child guard: marker");
    assert!(proof::official(), "child guard: not an official-signature build");
    let data = Data::new();
    println!("qa fixture: {FROM} -> {} (inert data, never executed)", data.tag);
    independent(&dir, &data);
    let verdict = if cfg!(windows) && elevated() {
        refusal(&dir, &data);
        "activation=refused-elevated-windows"
    } else {
        activation(data);
        "activation=verified"
    };
    println!("RPOOL-QA-CHILD-RESULT {} {verdict}", token.to_string_lossy());
}

/// Kills the child if the parent unwinds.
struct Reap(Child);

impl Drop for Reap {
    /// Never leaves the copy running.
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// Collects a pipe on its own thread so the child never blocks on a full pipe.
fn drain(mut pipe: impl Read + Send + 'static) -> JoinHandle<String> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// CI-only guard, disposable folder, self copy named `rpool-gui`, child run.
fn parent() {
    let env = |key: &str| std::env::var(key).unwrap_or_default();
    assert!(env("RPOOL_UPDATER_QA") == "disposable", "refused: RPOOL_UPDATER_QA=disposable is required");
    assert!(env("GITHUB_ACTIONS") == "true", "refused: GitHub Actions only");
    assert!(env("RUNNER_ENVIRONMENT") == "github-hosted", "refused: GitHub-hosted runner only");
    assert!(env("RPOOL_RELEASE_TAG") == FROM, "refused: RPOOL_RELEASE_TAG must equal the package version");
    let public = HEXLOWER.encode(SigningKey::from_bytes(&SEED).verifying_key().as_bytes());
    assert!(
        env("RPOOL_UPDATE_PUBLIC_KEY") == public && option_env!("RPOOL_UPDATE_PUBLIC_KEY") == Some(public.as_str()),
        "refused: RPOOL_UPDATE_PUBLIC_KEY must be the synthetic fixture key, set at compile time too"
    );
    assert!(proof::official() && proof::target().is_some(), "refused: build is not an official-signature build on a shipped target");

    let home = PathBuf::from(std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).expect("no user folder"));
    assert!(home.is_absolute() && home.is_dir(), "user folder unavailable");
    let root = Builder::new().prefix(PREFIX).tempdir_in(&home).expect("cannot create the disposable folder");
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let token = sha(format!("{}|{nanos}", root.path().display()).as_bytes());
    fs::write(root.path().join(MARKER), &token).unwrap();
    let copy = root.path().join(LAUNCHER);
    fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&copy, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let name = format!("{}::signed_update_cycle", module_path!().split_once("::").expect("module path").1);
    let mut command = Command::new(&copy);
    command
        .current_dir(root.path())
        .env_clear()
        .env(CHILD, &token)
        .env("RUST_BACKTRACE", "1")
        .args([name.as_str(), "--ignored", "--exact", "--test-threads=1", "--nocapture"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for key in ["PATH", "SystemRoot", "windir", "HOME", "USERPROFILE", "TMPDIR", "TMP", "TEMP", "LANG"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let mut tries = 0;
    let spawned = loop {
        match command.spawn() {
            Ok(child) => break child,
            Err(e) if e.kind() == ErrorKind::ExecutableFileBusy && tries < 20 => {
                tries += 1;
                sleep(Duration::from_millis(100));
            }
            Err(e) => panic!("cannot start the rpool-gui copy: {e}"),
        }
    };
    let mut child = Reap(spawned);
    let (out, err) = (drain(child.0.stdout.take().unwrap()), drain(child.0.stderr.take().unwrap()));
    let deadline = Instant::now() + Duration::from_secs(300);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "the rpool-gui copy timed out");
        sleep(Duration::from_millis(50));
    };
    let (out, err) = (out.join().unwrap(), err.join().unwrap());
    println!("--- rpool-gui copy output ---\n{out}");
    if !status.success() {
        eprintln!("--- rpool-gui copy stderr ---\n{err}");
    }
    assert!(status.success(), "the rpool-gui copy failed: {status}");
    let prefix = format!("RPOOL-QA-CHILD-RESULT {token} ");
    let verdict = out.lines().rev().find_map(|line| line.strip_prefix(prefix.as_str()));
    match verdict {
        Some("activation=verified") => println!("{FULL}"),
        Some("activation=refused-elevated-windows") if cfg!(windows) => println!("{PARTIAL}"),
        other => panic!("unexpected verdict from the copy: {other:?}"),
    }
}

/// One signed-update cycle on a native, disposable, protected installation.
#[test]
#[ignore = "native disposable updater qualification; run only by the dedicated CI step"]
fn signed_update_cycle() {
    match std::env::var_os(CHILD) {
        Some(token) => child(token),
        None => parent(),
    }
}
