//! Only inetd connections on an ephemeral IPv4 loopback socket. No persistent sshd.
use super::*;
use std::io::Read;
use std::net::{Ipv4Addr, TcpListener};
use std::os::fd::OwnedFd;
use std::sync::mpsc;

const HOST: &str = "127.0.0.1";
const SSHD: &str = "/usr/sbin/sshd";

fn sftp_server() -> Result<&'static Path> {
    [
        "/usr/libexec/sftp-server",
        "/usr/lib/openssh/sftp-server",
        "/usr/lib/ssh/sftp-server",
    ]
    .into_iter()
    .map(Path::new)
    .find(|p| p.is_file())
    .context("OpenSSH sftp-server")
}

fn safe_word(path: &Path) -> Result<&str> {
    let s = path.to_str().context("non-ASCII path")?;
    ensure!(s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b)));
    Ok(s)
}

fn key(root: &Path, name: &str) -> Result<String> {
    run(
        isolated(root, Path::new("/usr/bin/ssh-keygen"), "publisher")
            .args(["-q", "-t", "ed25519", "-C", "fixture", "-N", "", "-f", name]),
        "generate SSH key",
        None,
    )?;
    let public = fs::read_to_string(root.join(format!("{name}.pub")))?;
    ensure!(public.starts_with("ssh-ed25519 "));
    Ok(public
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" "))
}

fn configure(lab: &Lab, port: u16) -> Result<()> {
    let root = &lab.root;
    let r = safe_word(root)?;
    let exe = env::current_exe()?;
    let test = safe_word(&exe)?;
    let server = safe_word(sftp_server()?)?;
    let name = run(
        isolated(root, Path::new("/usr/bin/id"), "publisher").arg("-un"),
        "local uid",
        None,
    )?;
    let user = std::str::from_utf8(&name)?.trim();
    ensure!(
        !user.is_empty()
            && user
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    );
    let host = key(root, "host_key")?;
    let client = key(root, "client_key")?;
    put(
        &root.join("known_hosts"),
        format!("[{HOST}]:{port} {host}\n"),
    )?;
    put(
        &root.join("authorized_keys"),
        format!("restrict,from=\"{HOST}\" {client}\n"),
    )?;
    // StrictModes rejects AuthorizedKeysFile under a shared sticky ancestor. Keep
    // it enabled; the only key source is a fixed system reader of this private file.
    // Reserve original stdout via fd 2 for SFTP; discard libtest's progress output.
    let conf = format!(
        "HostKey {r}/host_key\nStrictModes yes\nAuthorizedKeysFile none\n\
        AuthorizedKeysCommand /bin/cat {r}/authorized_keys\nAuthorizedKeysCommandUser {user}\n\
        PidFile {r}/sshd.pid\nAllowUsers {user}\nUsePAM no\nUseDNS no\nLoginGraceTime 15\n\
        PasswordAuthentication no\nKbdInteractiveAuthentication no\nPermitRootLogin no\n\
        PubkeyAuthentication yes\nAuthenticationMethods publickey\n\
        DisableForwarding yes\nPermitTTY no\nPermitUserRC no\nPermitUserEnvironment no\n\
        SetEnv HOME={r}/publisher/home ZDOTDIR={r}/publisher/home\nSubsystem sftp {server}\n\
        ForceCommand exec /usr/bin/env -i HOME={r}/publisher/home TMPDIR={r}/publisher/tmp \
        RPOOL_R4_SUBSYSTEM={r} RPOOL_R4_LOOPBACK=YES RPOOL_R4_DISPOSABLE=YES \
        {test} --ignored --exact loopback::fixture_subsystem 2>&1 >/dev/null\n"
    );
    put(&root.join("sshd.conf"), conf)?;
    put(&root.join("crypt-input"), secret())?;
    let obscure = run(
        isolated(root, &lab.rclone, "publisher")
            .args(["obscure", "-"])
            .stdin(File::open(root.join("crypt-input"))?),
        "obscure crypt password",
        None,
    )?;
    let password = std::str::from_utf8(&obscure)?.trim();
    ensure!(
        password.len() > 64
            && password
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    );
    let crypt = |alias: &str, remote: &str| {
        format!("[{alias}]\ntype = crypt\nremote = {remote}\n\
        password = {password}\nfilename_encryption = standard\ndirectory_name_encryption = true\n\n")
    };
    let mut conf = crypt("oracle", &format!("{r}/oracle"));
    let mut routes = json!({});
    for alias in ALIASES {
        let remote = root.join("replicas").join(alias);
        private(&remote)?;
        private(&remote.join(".rpool-stage"))?;
        conf += &crypt(alias, &format!("raw_{alias}:/{alias}"));
        conf += &format!(
            "[raw_{alias}]\ntype = sftp\nhost = {HOST}\nport = {port}\nuser = {user}\n\
            key_file = {r}/client_key\nknown_hosts_file = {r}/known_hosts\n\
            shell_type = none\ndisable_hashcheck = true\n\n"
        );
        routes[alias] = json!({"ssh_executable":"/usr/bin/ssh", "host":HOST, "port":port, "user":user,
            "identity_file":root.join("client_key"), "known_hosts_file":root.join("known_hosts"),
            "sftp_root":format!("/{alias}")});
    }
    put(&root.join("rclone.conf"), conf)?;
    put(
        &root.join("routes.json"),
        serde_json::to_vec(&json!({"version":1, "routes":routes}))?,
    )?;
    put(&root.join("wire"), b"")?;
    put(&root.join("index-reads"), b"")?;
    Ok(())
}

struct Session(std::process::Child, Instant);
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(root: &Path, listener: TcpListener, stop: mpsc::Receiver<()>) -> Result<()> {
    let mut children: Vec<Session> = Vec::new();
    while matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        children.retain_mut(|s| {
            s.1.elapsed() < Duration::from_secs(120) && matches!(s.0.try_wait(), Ok(None))
        });
        match listener.accept() {
            Ok((socket, peer)) if peer.ip() == Ipv4Addr::LOCALHOST && children.len() < 16 => {
                socket.set_nonblocking(false)?;
                let input: OwnedFd = socket.try_clone()?.into();
                let output: OwnedFd = socket.into();
                let child = isolated(root, Path::new(SSHD), "publisher")
                    .args(["-i", "-e", "-f"])
                    .arg(root.join("sshd.conf"))
                    .stdin(input)
                    .stdout(output)
                    .stderr(Stdio::null())
                    .spawn()?;
                children.push(Session(child, Instant::now()));
            }
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5))
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub(super) fn with_server(lab: &Lab, exercise: impl FnOnce() -> Result<()>) -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    ensure!(port >= 1024);
    listener.set_nonblocking(true)?;
    configure(lab, port)?;
    thread::scope(|scope| {
        // The sender is dropped inside the scope even during panic unwinding.
        let (stop, rx) = mpsc::channel();
        let worker = scope.spawn(move || serve(&lab.root, listener, rx));
        let result = exercise();
        drop(stop);
        worker.join().expect("loopback worker panicked")?;
        result
    })
}

fn word(input: &mut &[u8]) -> Result<u32> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes)?;
    Ok(u32::from_be_bytes(bytes))
}

fn field<'a>(input: &mut &'a [u8]) -> Result<&'a str> {
    let n = word(input)? as usize;
    ensure!(n <= input.len());
    let (bytes, rest) = input.split_at(n);
    *input = rest;
    Ok(std::str::from_utf8(bytes)?)
}

fn frame(reader: &mut impl Read) -> Result<Option<Vec<u8>>> {
    let mut len = [0; 4];
    if reader.read(&mut len[..1])? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut len[1..])?;
    let n = u32::from_be_bytes(len) as usize;
    ensure!((5..=262144).contains(&n));
    let mut body = vec![0; n];
    reader.read_exact(&mut body)?;
    Ok(Some(body))
}

fn send(out: &mut impl Write, body: &[u8]) -> Result<()> {
    out.write_all(&(body.len() as u32).to_be_bytes())?;
    out.write_all(body)?;
    out.flush()?;
    Ok(())
}

fn string(out: &mut Vec<u8>, s: &str) {
    out.extend((s.len() as u32).to_be_bytes());
    out.extend(s.as_bytes());
}

// Export the private replicas directory as /, not the host's world-writable
// /private/tmp ancestor. No synthetic permission bits or success replies.
fn map_path(base: &Path, args: &mut &[u8], out: &mut Vec<u8>) -> Result<PathBuf> {
    let name = field(args)?;
    let suffix = name.strip_prefix('/').context("absolute SFTP name")?;
    if !suffix.is_empty() {
        ensure!(ALIASES.contains(&suffix.split('/').next().unwrap()));
        ensure!(suffix
            .split('/')
            .all(|part| !matches!(part, "" | "." | "..")));
    }
    let path = if suffix.is_empty() {
        base.to_owned()
    } else {
        base.join(suffix)
    };
    string(out, safe_word(&path)?);
    Ok(path)
}

fn realpath(base: &Path, reply: &[u8]) -> Result<Vec<u8>> {
    let mut args = &reply[5..];
    ensure!(word(&mut args)? == 1);
    let actual = Path::new(field(&mut args)?).strip_prefix(base)?;
    let _longname = field(&mut args)?;
    let name = format!("/{}", safe_word(actual)?);
    let mut out = reply[..9].to_vec();
    string(&mut out, &name);
    string(&mut out, &name);
    out.extend(args);
    Ok(out)
}

// SFTP v3, one outstanding request (storage::sftp_publish::exchange).
fn inspect(root: &Path, request: &[u8], out: &mut Vec<u8>) -> Result<Option<(PathBuf, PathBuf)>> {
    let mut args = &request[5..];
    let replicas = root.join("replicas");
    out.extend(&request[..5]);
    let event = |byte: u8| {
        OpenOptions::new()
            .append(true)
            .open(root.join("wire"))?
            .write_all(&[byte])
    };
    match request[0] {
        1 | 4 | 5 | 6 | 12 => (), // INIT, CLOSE, READ, WRITE, READDIR (opaque handles)
        3 | 7 | 11 | 14 | 16 => {
            let path = map_path(&replicas, &mut args, out)?;
            ensure!(path != replicas || matches!(request[0], 7 | 16));
            if request[0] == 3 {
                let mut flags = args;
                if word(&mut flags)? & 0x3a != 0 {
                    ensure!(path.parent().is_some_and(|p| p.ends_with(".rpool-stage")));
                    event(b'O')?;
                } else {
                    let suffix: PathBuf =
                        path.strip_prefix(&replicas)?.components().skip(1).collect();
                    if root.join("oracle").join(suffix).is_file() {
                        OpenOptions::new()
                            .append(true)
                            .open(root.join("index-reads"))?
                            .write_all(b"R")?;
                    }
                }
            }
        }
        200 => {
            let extension = field(&mut args)?;
            string(out, extension);
            match extension {
                "fsync@openssh.com" => (),
                "statvfs@openssh.com" => {
                    map_path(&replicas, &mut args, out)?;
                }
                "hardlink@openssh.com" => {
                    let src = map_path(&replicas, &mut args, out)?;
                    let dst = map_path(&replicas, &mut args, out)?;
                    ensure!(args.is_empty());
                    let stage = src.parent().context("stage")?;
                    ensure!(
                        stage.ends_with(".rpool-stage")
                            && dst.starts_with(stage.parent().context("replica")?)
                    );
                    event(b'L')?;
                    return Ok(Some((src, dst)));
                }
                _ => anyhow::bail!("unexpected extension"),
            }
        }
        _ => anyhow::bail!("unexpected SFTP operation"),
    }
    out.extend(args);
    Ok(None)
}

fn exchange(root: &Path, server: &mut std::process::Child) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stderr().lock();
    let mut requests = server.stdin.take().context("server stdin")?;
    let mut replies = server.stdout.take().context("server stdout")?;
    while let Some(req) = frame(&mut input)? {
        let mut mapped = Vec::new();
        let link = inspect(root, &req, &mut mapped)?;
        send(&mut requests, &mapped)?;
        let mut reply = frame(&mut replies)?.context("missing response")?;
        if req[0] == 16 && reply[0] == 104 {
            reply = realpath(&root.join("replicas"), &reply)?;
        }
        if let Some((src, dst)) = link {
            ensure!(
                reply[0] == 101
                    && reply[1..5] == req[1..5]
                    && reply.get(5..9) == Some(&[0u8; 4][..])
            );
            if root.join("hold-first").is_file() && !root.join("sender-reaped").exists() {
                let (stage, final_file) = (src.symlink_metadata()?, dst.symlink_metadata()?);
                ensure!(
                    stage.is_file()
                        && final_file.is_file()
                        && (stage.dev(), stage.ino()) == (final_file.dev(), final_file.ino())
                );
                put(&root.join("first-link-ready"), b"FX_OK")?;
                let begin = Instant::now();
                while !root.join("sender-reaped").is_file() {
                    ensure!(begin.elapsed() < Duration::from_secs(20));
                    thread::sleep(Duration::from_millis(10));
                }
                return Ok(());
            }
            if let Ok(relative) = dst.strip_prefix(root.join("replicas").join(ALIASES[1])) {
                if root.join("oracle").join(relative).is_file() {
                    let (a, b) = (src.symlink_metadata()?, dst.symlink_metadata()?);
                    ensure!(a.is_file() && b.is_file() && (a.dev(), a.ino()) == (b.dev(), b.ino()));
                    // A single, exclusive FX_OK receipt. End this subsystem without
                    // writing the committed index-manifest STATUS back to the client.
                    put(&root.join("dropped"), b"FX_OK")?;
                    return Ok(());
                }
            }
        }
        send(&mut output, &reply)?;
    }
    Ok(())
}

#[test]
#[ignore = "private forced subsystem of restic_pool_cycle; not a standalone test"]
fn fixture_subsystem() {
    let Ok(root) = env::var("RPOOL_R4_SUBSYSTEM") else {
        return;
    };
    let root = Path::new(&root);
    assert!(
        env::var("RPOOL_R4_LOOPBACK").as_deref() == Ok("YES")
            && env::var("RPOOL_R4_DISPOSABLE").as_deref() == Ok("YES")
            && root.starts_with("/private/tmp")
            && physical(root).is_ok()
            && root
                .file_name()
                .is_some_and(|n| n.as_encoded_bytes().starts_with(b"r4-"))
            && root.join("wire").is_file()
    );
    let child = isolated(root, sftp_server().expect("system SFTP"), "publisher")
        .arg("-d")
        .arg(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start forced SFTP");
    let mut server = Session(child, Instant::now());
    assert!(
        exchange(root, &mut server.0).is_ok(),
        "fixture protocol failure"
    );
}
