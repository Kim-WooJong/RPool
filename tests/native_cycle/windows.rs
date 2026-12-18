//! Only a newly created private fixture, one mounted process at a time.
use super::*;
use anyhow::{bail, Context};
use std::{
    env, fs,
    io::{Read, Seek, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Foundation::{GetLastError, ERROR_FILE_NOT_FOUND};
use windows_sys::Win32::Storage::FileSystem::{
    FileDispositionInfo, GetDriveTypeW, GetFinalPathNameByHandleW, GetLogicalDrives,
    GetVolumeInformationW, QueryDosDeviceW, SetFileInformationByHandle, DELETE,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_READ, FILE_NAME_OPENED, VOLUME_NAME_NT,
};
use windows_sys::Win32::System::Threading::{GetProcessTimes, QueryFullProcessImageNameW};

fn wait_bounded(child: &mut Child, limit: u64) -> Result<()> {
    let end = Instant::now() + Duration::from_secs(limit);
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "fixture child exited unsuccessfully");
            return Ok(());
        }
        ensure!(Instant::now() < end, "fixture timed out; no retry");
        thread::sleep(Duration::from_millis(100));
    }
}

fn check_process(child: &Child, entry: &Value) -> Result<()> {
    let handle = child.as_raw_handle();
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut start, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
    let mut path = vec![0u16; 32768];
    let mut n = path.len() as u32;
    // SAFETY: child owns this handle; all destinations live through the calls.
    ensure!(
        unsafe {
            GetProcessTimes(handle, &mut start, &mut exit, &mut kernel, &mut user) != 0
                && QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut n) != 0
        },
        "cannot identify child"
    );
    let ticks = (u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime);
    let mut hash = blake3::Hasher::new();
    for word in &path[..n as usize] {
        hash.update(&word.to_le_bytes());
    }
    ensure!(
        ticks != 0
            && n > 0
            && entry["process_identity"]["creation_ticks"] == ticks
            && entry["process_identity"]["image_key"] == hash.finalize().to_hex().as_str(),
        "wrong process generation"
    );
    Ok(())
}

fn check_local_scratch(dir: &Path) -> Result<()> {
    let Some(std::path::Component::Prefix(prefix)) = dir.components().next() else {
        bail!("not a local path")
    };
    let std::path::Prefix::Disk(c) = prefix.kind() else {
        bail!("scratch must be a local drive")
    };
    let root = [u16::from(c), 58, 92, 0];
    // SAFETY: terminated drive root. DRIVE_FIXED == 3.
    ensure!(
        unsafe { GetDriveTypeW(root.as_ptr()) } == 3,
        "not a fixed local drive"
    );
    for ancestor in dir.ancestors() {
        ensure!(
            ancestor.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "reparse point in fixture path"
        );
    }
    Ok(())
}

fn mask() -> u32 {
    // SAFETY: no pointers, result zero is never treated as a free machine.
    unsafe { GetLogicalDrives() }
}

fn device(c: u8) -> Result<Option<Vec<u16>>> {
    let drive = [u16::from(c), 58, 0];
    let mut buf = [0u16; 1024];
    // SAFETY: name is terminated and capacity is in UTF-16 units.
    let n = unsafe { QueryDosDeviceW(drive.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if n == 0 {
        // SAFETY: query the calling thread's last error without intervening API calls.
        ensure!(
            unsafe { GetLastError() } == ERROR_FILE_NOT_FOUND,
            "ambiguous device"
        );
        return Ok(None);
    }
    Ok(Some(buf[..n as usize].to_vec()))
}

fn volume(c: u8) -> bool {
    let root = [u16::from(c), 58, 92, 0];
    let mut name = [0u16; 64];
    let mut fsname = [0u16; 64];
    // SAFETY: valid terminated root, two writable buffers, unused outputs null.
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            name.as_mut_ptr(),
            64,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fsname.as_mut_ptr(),
            64,
        )
    };
    let text =
        |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(0)]);
    ok != 0 && text(&name) == "RPool" && matches!(text(&fsname).as_str(), "RPool" | "WinFsp-RPool")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
fn json(p: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(p)?)?)
}

struct Fixture {
    root: PathBuf,
    rclone: PathBuf,
    letter: u8,
    baseline: u32,
    pool: String,
    proof: [u8; 32],
    proof_name: String,
}
impl Fixture {
    fn command(&self, exe: &Path) -> Command {
        let mut cmd = Command::new(exe);
        cmd.env_clear()
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for key in ["SystemRoot", "WINDIR", "SystemDrive"] {
            if let Some(v) = env::var_os(key) {
                cmd.env(key, v);
            }
        }
        for key in ["TMP", "TEMP", "USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
            cmd.env(key, &self.root);
        }
        cmd.env("RCLONE_CONFIG", self.root.join("isolated.conf"))
            .env("RPOOL_CONFIG_DIR", self.root.join("config"));
        cmd
    }
    fn cli(&self) -> Command {
        let mut cmd = self.command(Path::new(env!("CARGO_BIN_EXE_rpool")));
        cmd.arg("--rclone").arg(&self.rclone);
        cmd
    }
    fn free(&self) -> Result<()> {
        ensure!(
            mask() == self.baseline && device(self.letter)?.is_none(),
            "drive assignment changed; no retry"
        );
        Ok(())
    }
    fn phase(&self, name: &str, ro: bool, op: impl FnOnce(&Mount) -> Result<()>) -> Result<()> {
        self.free()?;
        let ws = self.root.join(name);
        fs::create_dir(&ws)?;
        let stop = self.root.join(format!("{name}.stop"));
        let err = self.root.join(format!("{name}.stderr"));
        let out = self.root.join(format!("{name}.stdout"));
        let log = fs::File::create_new(&err)?;
        let target = format!("{}:", self.letter as char);
        let mut cli = self.cli();
        cli.args([
            "mount",
            "--pool",
            &self.pool,
            "--frontend=winfsp",
            "--workspace",
        ])
        .arg(&ws)
        .args([
            "--mountpoint",
            &target,
            "--interval-seconds=3",
            "--stop-file",
        ])
        .arg(&stop)
        .stdout(fs::File::create_new(&out)?)
        .stderr(log);
        if ro {
            cli.arg("--native-read-only");
        }
        let mut child = cli.spawn()?;
        let mount = Mount {
            f: self,
            ws: &ws,
            stop: &stop,
            target: &target,
            ro,
            child: &mut child,
            identity: None,
            mount_id: None,
            stdout: &out,
        };
        let outcome = mount.exercise(op).with_context(|| format!("phase {name}"));
        // The exclusive stop path belongs only to this child. Do not remove
        // an OS drive, signal a PID or clean up anything under a live mount.
        let requested = child.try_wait()?.is_none();
        if requested {
            fs::File::create_new(&stop)?;
        }
        let shutdown = wait_bounded(&mut child, 90);
        let end = Instant::now() + Duration::from_secs(10);
        while self.free().is_err() && Instant::now() < end {
            thread::sleep(Duration::from_millis(100));
        }
        self.free()?;
        shutdown?;
        ensure!(requested, "unexpected exit before stop");
        let stdout = fs::read_to_string(&out)?;
        ensure!(
            stdout.contains("Native mount stopped;") && !stdout.contains("unmounted outside RPool"),
            "unconfirmed normal stop"
        );
        let channel = ws.join("drive-history");
        if channel.try_exists()? {
            for item in fs::read_dir(channel)? {
                ensure!(
                    !item?
                        .file_name()
                        .to_string_lossy()
                        .starts_with("copy-ready-"),
                    "stale access marker"
                );
            }
        }
        ensure!(
            !ws.join(".rpool/net-status.json").try_exists()?
                && fs::read_dir(self.root.join("config/mounts"))?
                    .next()
                    .is_none(),
            "stale registration"
        );
        let log = fs::read_to_string(err)?;
        ensure!(
            !log.contains("RPool WinFsp cleanup") && !log.contains("RPool WinFsp close"),
            "cleanup or close failed"
        );
        outcome?;
        println!("WINFSP_CYCLE phase={name} clean_exit=true detached=true");
        Ok(())
    }
}

struct Mount<'a> {
    f: &'a Fixture,
    ws: &'a Path,
    stop: &'a Path,
    target: &'a str,
    ro: bool,
    child: &'a mut Child,
    identity: Option<Vec<u16>>,
    mount_id: Option<String>,
    stdout: &'a Path,
}
impl Mount<'_> {
    /// Verify the exact OS file handle, not a letter that may have been
    /// reassigned after readiness. All destructive operations retain this handle.
    fn pinned(&self, file: &fs::File, path: &Path) -> Result<()> {
        let device = self.identity.as_ref().context("missing device")?;
        let mut expected = device
            .iter()
            .copied()
            .take_while(|c| *c != 0)
            .collect::<Vec<_>>();
        ensure!(!expected.is_empty(), "missing volume target");
        let device_len = expected.len();
        expected.push(92);
        expected.extend(path.file_name().context("not a filename")?.encode_wide());
        let mut buf = vec![0u16; 32768];
        // SAFETY: owned handle and writable UTF-16 buffer, length in wchar_t.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                VOLUME_NAME_NT | FILE_NAME_OPENED,
            )
        } as usize;
        if len == 0 {
            return Err(std::io::Error::last_os_error()).context("query opened NT path");
        }
        ensure!(len < buf.len(), "opened NT path requires {len} units");
        ensure!(
            buf[..len].starts_with(&expected[..=device_len]),
            "opened NT device or root separator mismatch"
        );
        ensure!(buf[..len] == expected, "opened NT leaf mismatch");
        ensure!(
            file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "unexpected reparse point"
        );
        Ok(())
    }
    fn survivor(&self) -> Result<()> {
        let p = PathBuf::from(format!("{}\\{}", self.target, self.f.proof_name));
        let mut file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&p)?;
        self.pinned(&file, &p)?;
        let mut bytes = [0; 32];
        ensure!(file.metadata()?.len() == 32, "wrong proof size");
        file.read_exact(&mut bytes)?;
        ensure!(bytes == self.f.proof, "wrong mounted fixture");
        Ok(())
    }
    fn sample(&self) -> Result<Value> {
        let mut regs = fs::read_dir(self.f.root.join("config/mounts"))?;
        let path = regs.next().context("missing registration")??.path();
        ensure!(regs.next().is_none(), "unexpected registration");
        let entry = json(&path)?;
        let net = json(&self.ws.join(".rpool/net-status.json"))?;
        let key = blake3::hash(self.stop.as_os_str().as_encoded_bytes()).to_hex();
        let expected = Expected {
            pid: self.child.id(),
            pool: &self.f.pool,
            workspace: self.ws.to_str().context("workspace encoding")?,
            letter: self.target,
            control: key.as_str(),
        };
        ensure!(
            expected.matches(&entry, &net, now()),
            "receipt identity mismatch"
        );
        let id = entry["id"].as_str().context("missing id")?;
        check_process(self.child, &entry)?;
        ensure!(
            self.mount_id.as_deref().is_none_or(|p| p == id),
            "mount id changed"
        );
        ensure!(
            entry["process_identity"]["creation_ticks"]
                .as_u64()
                .is_some_and(|x| x > 0)
                && path.file_stem().and_then(|v| v.to_str()) == Some(id),
            "unverified process"
        );
        let marker = self.ws.join(format!("drive-history/copy-ready-{id}.json"));
        ensure!(
            if self.ro {
                !marker.try_exists()?
            } else {
                json(&marker)? == id
            },
            "access mode mismatch"
        );
        Ok(net)
    }
    fn owner(&self) -> Result<()> {
        ensure!(
            self.identity.is_some()
                && mask() == (self.f.baseline | (1 << (self.f.letter - b'A')))
                && device(self.f.letter)? == self.identity
                && volume(self.f.letter),
            "wrong volume; stop"
        );
        self.sample()?;
        Ok(())
    }
    fn exercise(mut self, op: impl FnOnce(&Self) -> Result<()>) -> Result<()> {
        let until = Instant::now() + Duration::from_secs(90);
        let mut reason = "no receipt".to_owned();
        while Instant::now() < until {
            ensure!(self.child.try_wait()?.is_none(), "worker quit before ready");
            match self.sample() {
                Err(e) => reason = e.to_string(),
                Ok(net) => {
                    reason = "volume format or native startup receipt unavailable".into();
                    let observed = device(self.f.letter)?;
                    let started = format!(
                        "Native Winfsp filesystem mounted at {} (read_only={})",
                        self.target, self.ro
                    );
                    if observed.is_some()
                        && fs::read_to_string(self.stdout)?.contains(&started)
                        && volume(self.f.letter)
                        && observed == device(self.f.letter)?
                    {
                        self.identity = observed;
                        self.mount_id = Some(
                            net["publication"]["mount_id"]
                                .as_str()
                                .context("missing mount id")?
                                .to_owned(),
                        );
                        break;
                    }
                }
            }
            thread::sleep(Duration::from_millis(150));
        }
        ensure!(self.identity.is_some(), "readiness deadline: {reason}");
        self.owner()?;
        self.survivor().context("pre-operation proof")?;
        op(&self).context("fixture operation")?;
        self.survivor().context("post-operation proof")?;
        let after = now();
        let until = Instant::now() + Duration::from_secs(120);
        while Instant::now() < until {
            ensure!(
                self.child.try_wait()?.is_none(),
                "worker exited during publication"
            );
            self.owner()?;
            let n = self.sample()?;
            if n["updated_unix"].as_u64().is_some_and(|t| t > after) && quiescent(&n) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(200));
        }
        bail!("publication not confirmed; no retry")
    }
}

#[test]
#[ignore = "Windows MSVC, disposable isolated test host, local crypt only"]
fn native_copy_lock_reopen() -> Result<()> {
    ensure!(
        cfg!(target_env = "msvc")
            && env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
            && env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted")
            && env::var("RPOOL_WINFSP_QA").as_deref() == Ok("dedicated-disposable"),
        "explicit disposable host required"
    );
    let temp = PathBuf::from(env::var_os("RUNNER_TEMP").context("missing dedicated scratch")?);
    let rclone = PathBuf::from(env::var_os("RPOOL_TEST_RCLONE").context("missing pinned rclone")?);
    ensure!(
        temp.is_absolute() && temp.is_dir() && rclone.is_absolute() && rclone.is_file(),
        "invalid QA paths"
    );
    check_local_scratch(&temp)?;
    let baseline = mask();
    let letter = candidate(baseline, |c| matches!(device(c), Ok(None)))
        .context("no free disposable letter")?;
    let root = tempfile::Builder::new()
        .prefix("rpool-native-")
        .tempdir_in(&temp)?
        .keep();
    let pool = root
        .file_name()
        .and_then(|v| v.to_str())
        .context("fixture name")?
        .to_owned();
    let mut proof = [0; 32];
    getrandom::fill(&mut proof).map_err(|_| anyhow::anyhow!("fixture entropy unavailable"))?;
    let (proof_name, data_name) = fixture_names(&pool);
    let f = Fixture {
        root,
        rclone,
        letter,
        baseline,
        pool,
        proof,
        proof_name,
    };
    fs::create_dir(f.root.join("config"))?;
    fs::create_dir(f.root.join("cipher"))?;
    let mut cmd = f.command(&f.rclone);
    let mut obscure = cmd
        .args(["obscure", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut rand = [0u8; 32];
    getrandom::fill(&mut rand).map_err(|_| anyhow::anyhow!("fixture entropy unavailable"))?;
    obscure
        .stdin
        .take()
        .context("no fixture pipe")?
        .write_all(blake3::hash(&rand).to_hex().as_bytes())?;
    wait_bounded(&mut obscure, 30)?;
    let key = obscure.wait_with_output()?;
    ensure!(key.status.success(), "fixture initialization failed");
    let disk = f
        .root
        .join("cipher")
        .to_str()
        .context("fixture encoding")?
        .replace('\\', "/");
    ensure!(!disk.contains(['\r', '\n']), "invalid temporary path");
    let mut config = fs::File::create_new(f.root.join("isolated.conf"))?;
    writeln!(
        config,
        "[disk]\ntype = local\n[cryptqa]\ntype = crypt\nremote = disk:{disk}\npassword = {}",
        std::str::from_utf8(&key.stdout)?.trim()
    )?;
    drop(config);
    let mut create = f
        .cli()
        .args([
            "pool",
            "set",
            &f.pool,
            "--remote=cryptqa:",
            "--data-shards=1",
            "--parity-shards=0",
            "--shard-mib=1",
            "--workers=1",
            "--retries=1",
        ])
        .spawn()?;
    wait_bounded(&mut create, 60)?;
    let token = f.proof_name.as_str();
    fs::File::create_new(f.root.join(token))?.write_all(&f.proof)?;
    wait_bounded(
        &mut f.cli().args(["put", token, "--pool", &f.pool]).spawn()?,
        90,
    )?;
    let seed = f.root.join("seed");
    fs::create_dir(&seed)?;
    wait_bounded(
        &mut f
            .cli()
            .args(["mount", "--sync-only", "--pool", &f.pool, "--workspace"])
            .arg(seed)
            .arg("--manifest")
            .arg(f.root.join(format!("{token}.rpool.json")))
            .spawn()?,
        120,
    )?;
    let local = f.root.join("source.bin");
    let small = f.root.join("short.bin");
    let mut data = vec![0x5au8; 1024 * 1024 + 37];
    data[..32].copy_from_slice(&f.proof);
    let short = &f.proof[..16];
    fs::write(&local, &data)?;
    fs::write(&small, short)?;
    let path = PathBuf::from(format!("{}:\\{data_name}", f.letter as char));
    f.phase("write", false, |m| {
        ensure!(!path.try_exists()?, "target already exists");
        m.owner()?;
        let mut dst = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        m.pinned(&dst, &path).context("new file")?;
        std::io::copy(&mut fs::File::open(&local)?, &mut dst)?;
        dst.sync_all()?;
        drop(dst);
        expect_bytes(&path, &data)?;
        m.owner()?;
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)?;
        let blocked = fs::File::open(&path).err().and_then(|e| e.raw_os_error());
        drop(held);
        ensure!(blocked == Some(32), "sharing lock not honored");
        m.owner()?;
        let mut dst = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        m.pinned(&dst, &path).context("short overwrite")?;
        let mut previous = Vec::new();
        (&mut dst)
            .take(data.len() as u64 + 1)
            .read_to_end(&mut previous)?;
        ensure!(previous == data, "unexpected overwrite target");
        dst.rewind()?;
        dst.set_len(0)?;
        std::io::copy(&mut fs::File::open(&small)?, &mut dst)?;
        dst.sync_all()?;
        drop(dst);
        expect_bytes(&path, short)
    })?;
    f.phase("read", true, |m| {
        expect_bytes(&path, short)?;
        let back = f.root.join("roundtrip.bin");
        fs::copy(&path, &back)?;
        expect_bytes(&back, short)?;
        m.owner()?;
        let attempt = fs::OpenOptions::new().write(true).open(&path);
        ensure!(
            matches!(attempt.err().and_then(|e| e.raw_os_error()), Some(5 | 19)),
            "missing write-protection denial"
        );
        expect_bytes(&path, short)
    })?;
    f.phase("delete", false, |m| {
        expect_bytes(&path, short)?;
        m.owner()?;
        let mut file = fs::OpenOptions::new()
            .read(true)
            .access_mode(DELETE | FILE_GENERIC_READ)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        m.pinned(&file, &path).context("delete handle")?;
        let mut previous = Vec::new();
        (&mut file).take(17).read_to_end(&mut previous)?;
        ensure!(previous == short, "unexpected deletion target");
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: apply disposition to the verified open handle only.
        ensure!(
            unsafe {
                SetFileInformationByHandle(
                    file.as_raw_handle(),
                    FileDispositionInfo,
                    std::ptr::from_ref(&disposition).cast(),
                    std::mem::size_of_val(&disposition) as u32,
                )
            } != 0,
            "verified delete failed"
        );
        drop(file);
        Ok(())
    })?;
    f.phase("verify", true, |_| {
        ensure!(!path.try_exists()?, "deleted file returned");
        Ok(())
    })?;
    expect_bytes(&local, &data)?;
    expect_bytes(&small, short)?;
    println!(
        "WINFSP_CYCLE_OK: copy,exclusive-lock,short-overwrite,unicode,read-only,delete,fresh-peer"
    );
    Ok(())
}
