//! DAV bridge tests over real loopback HTTP.

use super::*;

mod rclone_vfs;

fn request(
    server: &Server,
    method: &str,
    path: &str,
    headers: &str,
    body: &[u8],
    auth: bool,
) -> String {
    let mut socket = std::net::TcpStream::connect(server.address).unwrap();
    socket
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    let authorization = if auth {
        format!("Authorization: Bearer {}\r\n", server.token)
    } else {
        String::new()
    };
    write!(socket,"{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n{authorization}{headers}\r\n",body.len()).unwrap();
    socket.write_all(body).unwrap();
    let mut bytes = vec![];
    socket.read_to_end(&mut bytes).unwrap();
    String::from_utf8(bytes).unwrap()
}

/// Requests waiting for the namespace lock run on the blocking pool, so the
/// server keeps answering others: rclone's NFS server queues all of a Mac's
/// requests behind each one. Requests beyond the limit wait for a slot and
/// are then served; idle keep-alive connections hold no slot, so a new
/// request is answered while many of them stay open.
#[test]
fn waiting_requests_and_idle_connections_never_stall_others() {
    use std::time::{Duration, Instant};
    let temp = tempfile::tempdir().unwrap();
    let drive = Arc::new(super::super::virtual_drive::fixture(temp.path()));
    let server = Arc::new(Server::start(drive.clone(), false).unwrap());
    let listing = || {
        let server = server.clone();
        std::thread::spawn(move || request(&server, "PROPFIND", "/", "Depth: 1\r\n", b"", true))
    };
    let guard = drive.state.lock().unwrap();
    let waiting: Vec<_> = (0..REQUEST_LIMIT + 2).map(|_| listing()).collect();
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    let unrelated = request(&server, "GET", "/file", "", b"", false);
    assert!(unrelated.starts_with("HTTP/1.1 401"), "{unrelated}");
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(guard);
    for listed in waiting {
        let listed = listed.join().unwrap();
        assert!(listed.starts_with("HTTP/1.1 207"), "{listed}");
    }
    let idle: Vec<_> = (0..REQUEST_LIMIT + 8)
        .map(|_| std::net::TcpStream::connect(server.address).unwrap())
        .collect();
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    let listed = listing().join().unwrap();
    assert!(listed.starts_with("HTTP/1.1 207"), "{listed}");
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(idle);
}

#[test]
fn fragmented_write_is_one_seal_and_short_body_is_not_sealed() {
    let temp = tempfile::tempdir().unwrap();
    let drive = Arc::new(super::super::virtual_drive::fixture(temp.path()));
    let stats = Arc::new(WriteStats::default());
    let fs = VirtualFs {
        drive: drive.clone(),
        quota_unavailable: Arc::new(AtomicBool::new(false)),
        write_stats: stats.clone(),
        read_guard: None,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let path = DavPath::new("/file").unwrap();
        let mut file = DavFileSystem::open(
            &fs,
            &path,
            dav_server::fs::OpenOptions {
                write: true,
                create: true,
                truncate: true,
                size: Some(64 * 4096),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        for _ in 0..64 {
            file.write_bytes(Bytes::from(vec![b'x'; 4096]))
                .await
                .unwrap();
        }
        assert!(drive.state.lock().unwrap().pending.is_empty());
        file.flush().await.unwrap();
        file.flush().await.unwrap();
        assert_eq!(drive.state.lock().unwrap().pending.len(), 1);
        assert_eq!(drive.spool_bytes().unwrap(), 64 * 4096);
        assert_eq!(stats.seals.load(Ordering::Relaxed), 1);

        let short = DavPath::new("/short").unwrap();
        let mut incomplete = DavFileSystem::open(
            &fs,
            &short,
            dav_server::fs::OpenOptions {
                write: true,
                create: true,
                truncate: true,
                size: Some(6),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        incomplete
            .write_bytes(Bytes::from_static(b"abc"))
            .await
            .unwrap();
        assert!(incomplete.flush().await.is_err());
        assert_eq!(drive.state.lock().unwrap().pending.len(), 1);
        assert_eq!(stats.incomplete.load(Ordering::Relaxed), 1);
    });
}
#[test]
fn range_put_checks_body_length_not_resulting_file_length() {
    let temp = tempfile::tempdir().unwrap();
    let drive = Arc::new(super::super::virtual_drive::fixture(temp.path()));
    let server = Server::start(drive.clone(), false).unwrap();
    assert!(request(&server, "PUT", "/file", "", b"abcdef", true).starts_with("HTTP/1.1 201"));
    let response = request(
        &server,
        "PUT",
        "/file",
        "Content-Range: bytes 2-3/6\r\n",
        b"XY",
        true,
    );
    assert!(response.starts_with("HTTP/1.1 204"), "{response}");
    let content = request(&server, "GET", "/file", "", b"", true);
    assert!(content.ends_with("abXYef"), "{content}");
    assert_eq!(
        server.write_stats.ranged_attempts.load(Ordering::Relaxed),
        1
    );
    assert_eq!(
        server
            .write_stats
            .baseline_copy_bytes
            .load(Ordering::Relaxed),
        6
    );
}
#[test]
fn repeated_full_prefix_puts_have_distinct_acknowledged_revisions() {
    let temp = tempfile::tempdir().unwrap();
    let drive = Arc::new(super::super::virtual_drive::fixture(temp.path()));
    let server = Server::start(drive.clone(), false).unwrap();
    for prefix in 1..=16 {
        let body = vec![b'x'; prefix * 32768];
        let response = request(&server, "PUT", "/file", "", &body, true);
        assert!(
            response.starts_with("HTTP/1.1 201") || response.starts_with("HTTP/1.1 204"),
            "{response}"
        );
    }
    assert_eq!(drive.state.lock().unwrap().pending.len(), 16);
    assert_eq!(drive.spool_bytes().unwrap(), 32768 * (1..=16).sum::<u64>());
    assert_eq!(server.write_stats.put_successes.load(Ordering::Relaxed), 16);
    assert_eq!(server.write_stats.seals.load(Ordering::Relaxed), 16);
    assert_eq!(
        server
            .write_stats
            .baseline_copy_bytes
            .load(Ordering::Relaxed),
        0
    );
}
#[test]
fn real_http_auth_put_range_listing_and_quota() {
    let temp = tempfile::tempdir().unwrap();
    let drive = Arc::new(super::super::virtual_drive::fixture(temp.path()));
    *drive.capacity.lock().unwrap() = Some(super::super::capacity::CapacityStatus {
        logical_used: 0,
        additional_estimate: 100,
        eligible: vec!["test:".into()],
        observed_unix: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
        ..Default::default()
    });
    let server = Server::start(drive.clone(), false).unwrap();
    assert!(request(&server, "GET", "/file", "", b"", false).starts_with("HTTP/1.1 401"));
    assert!(request(&server, "PUT", "/file", "", b"hello", true).starts_with("HTTP/1.1 201"));
    assert_eq!(drive.state.lock().unwrap().pending.len(), 1);
    let response = request(&server, "GET", "/file", "Range: bytes=1-3\r\n", b"", true);
    assert!(response.starts_with("HTTP/1.1 206"), "{response}");
    assert!(response.ends_with("ell"), "{response}");
    let listing = request(&server, "PROPFIND", "/", "Depth: 1\r\n", b"", true);
    assert!(listing.starts_with("HTTP/1.1 207"), "{listing}");
    assert!(listing.contains("file"));
    let body=br#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:"><d:prop><d:quota-used-bytes/><d:quota-available-bytes/></d:prop></d:propfind>"#;
    let quota = request(
        &server,
        "PROPFIND",
        "/",
        "Depth: 0\r\nContent-Type: application/xml\r\n",
        body,
        true,
    );
    // A write queued after the last quota sample is charged against its
    // estimate instead of zeroing the free space.
    assert!(quota.contains(">5</"), "{quota}");
    assert!(quota.contains(">95</"), "{quota}");
    {
        let state = drive.state.lock().unwrap();
        let mut cached = drive.capacity.lock().unwrap();
        let c = cached.as_mut().unwrap();
        c.logical_used = 5;
        c.pending_ids = state.pending.iter().map(|i| i.id.clone()).collect();
    }
    let quota = request(
        &server,
        "PROPFIND",
        "/",
        "Depth: 0\r\nContent-Type: application/xml\r\n",
        body,
        true,
    );
    assert!(
        quota.contains(">5</") && quota.contains(">100</"),
        "{quota}"
    );
    drive
        .capacity
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .observed_unix = 0;
    let quota = request(
        &server,
        "PROPFIND",
        "/",
        "Depth: 0\r\nContent-Type: application/xml\r\n",
        body,
        true,
    );
    // Missing quota properties make rclone invent a 1 PiB volume. Stale
    // capacity must instead expose known usage and no verified free bytes.
    assert!(!quota.contains("404"), "{quota}");
    assert!(quota.contains(">5</") && quota.contains(">0</"), "{quota}");
    *drive.capacity.lock().unwrap() = None;
    let quota = request(
        &server,
        "PROPFIND",
        "/",
        "Depth: 0\r\nContent-Type: application/xml\r\n",
        body,
        true,
    );
    assert!(!quota.contains("404"), "{quota}");
    assert!(quota.contains(">5</") && quota.contains(">0</"), "{quota}");
    {
        let state = drive.state.lock().unwrap();
        *drive.capacity.lock().unwrap() = Some(super::super::capacity::CapacityStatus {
            logical_used: 5,
            additional_estimate: 200,
            eligible: vec!["test:".into()],
            observed_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
            pending_ids: state.pending.iter().map(|i| i.id.clone()).collect(),
            ..Default::default()
        });
    }
    let quota = request(
        &server,
        "PROPFIND",
        "/",
        "Depth: 0\r\nContent-Type: application/xml\r\n",
        body,
        true,
    );
    assert!(
        quota.contains(">5</") && quota.contains(">200</"),
        "{quota}"
    );
    let bad = request(&server, "PUT", "/%2e%2e/outside", "", b"bad", true);
    assert!(!bad.starts_with("HTTP/1.1 201"));
}
#[test]
fn pool_sync_verified_publication_preserves_only_the_read_image() {
    use crate::mount::virtual_tests::content;
    let root = tempfile::tempdir().unwrap();
    let mut fixture = super::super::virtual_drive::fixture(root.path());
    fixture.pool_sync_roots = vec!["synthetic:metadata".into()];
    fixture.state.lock().unwrap().version = 6;
    let drive = Arc::new(fixture);
    let server = Server::start(drive.clone(), false).unwrap();
    let old = b"abcdef";
    let new = b"UVWXYZ";
    assert!(request(&server, "PUT", "/file", "", old, true).starts_with("HTTP/1.1 201"));
    let prefix = request(&server, "GET", "/file", "Range: bytes=0-2\r\n", b"", true);
    assert!(prefix.starts_with("HTTP/1.1 206") && prefix.ends_with("abc"));
    let pending = drive.state.lock().unwrap().pending[0].clone();
    assert_eq!(drive.peer_read_pins.lock().unwrap()["file"], pending.id);
    assert!(drive.commit_uploaded(&pending, Some(content(new))).is_err());
    assert_eq!(drive.peer_read_pins.lock().unwrap()["file"], pending.id);

    let uploaded = content(old);
    // Read the committed synthetic shard through the normal verified cache,
    // without a remote or any ambient provider configuration.
    fs::write(drive.cache.path(&uploaded.manifest.shards[0]), old).unwrap();
    // DAV resolves the visible revision before begin_dav takes the state lock.
    // Keep that pre-commit snapshot to exercise the race deterministically.
    let before_publication = drive.visible_revision("file").unwrap().unwrap();
    let bases_before = drive.state.lock().unwrap().bases.clone();
    drive.commit_uploaded(&pending, Some(uploaded)).unwrap();
    assert_eq!(drive.state.lock().unwrap().bases, bases_before);
    let published = drive.visible_revision("file").unwrap().unwrap();
    assert_eq!(before_publication.id(), pending.id);
    assert_ne!(published.id(), pending.id);
    let concurrent_put = drive.begin_dav("file", Some(&before_publication)).unwrap();
    assert_eq!(concurrent_put.parents, [published.id()]);
    assert!(concurrent_put.depends_on.is_none());
    drive.discard_unsealed(&concurrent_put).unwrap();
    let suffix = request(&server, "GET", "/file", "Range: bytes=3-5\r\n", b"", true);
    assert!(
        suffix.starts_with("HTTP/1.1 206") && suffix.ends_with("def"),
        "{suffix}"
    );
    assert_eq!(drive.peer_read_pins.lock().unwrap()["file"], published.id());

    assert!(request(&server, "PUT", "/file", "", new, true).starts_with("HTTP/1.1 204"));
    let replacement = drive.state.lock().unwrap().pending[0].clone();
    let unread_replacement = drive.visible_revision("file").unwrap().unwrap();
    assert_eq!(unread_replacement.id(), replacement.id);
    drive.commit_uploaded(&replacement, Some(content(new))).unwrap();
    let refused = request(&server, "GET", "/file", "Range: bytes=3-5\r\n", b"", true);
    assert!(
        refused.starts_with("HTTP/1.1 409") && !refused.contains("XYZ"),
        "{refused}"
    );
    assert_eq!(drive.peer_read_pins.lock().unwrap()["file"], published.id());
    // Having a receipt is not enough: this different image was never read,
    // so a stale open still follows its previously observed edit base.
    let concurrent_put = drive.begin_dav("file", Some(&unread_replacement)).unwrap();
    assert_eq!(concurrent_put.parents, [published.id()]);
    drive.discard_unsealed(&concurrent_put).unwrap();
}
#[test]
fn pool_sync_http_range_requests_never_mix_replaced_revisions() {
    let temp = tempfile::tempdir().unwrap();
    let mut fixture = super::super::virtual_drive::fixture(temp.path());
    fixture.pool_sync_roots = vec!["crypt:pool".into()];
    fixture.state.lock().unwrap().version = 6;
    let drive = Arc::new(fixture);
    let server = Server::start(drive.clone(), false).unwrap();
    assert!(request(&server, "PUT", "/file", "", b"abcdef", true).starts_with("HTTP/1.1 201"));
    let first = request(&server, "GET", "/file", "Range: bytes=0-2\r\n", b"", true);
    assert!(
        first.starts_with("HTTP/1.1 206") && first.ends_with("abc"),
        "{first}"
    );
    let original = drive.view().unwrap()["file"].clone();
    let put = request(&server, "PUT", "/file", "", b"UVWXYZ", true);
    assert!(put.starts_with("HTTP/1.1 204"), "{put}");
    let current = drive.view().unwrap()["file"].clone();
    assert_ne!(current.id(), original.id());
    assert_eq!(drive.read(&current, 3, 3).unwrap(), b"XYZ");
    let second = request(&server, "GET", "/file", "Range: bytes=3-5\r\n", b"", true);
    assert!(second.starts_with("HTTP/1.1 409"), "{second}");
    assert!(second.contains("x-rpool-read-error: revision-conflicts-with-legacy-pin"));
    assert!(!second.contains("content-range:") && !second.contains("XYZ"));

    // Metadata can discover the new revision, but doesn't silently release the old
    // rclone/NFS pin. Matching exact reads are separate from that editor session.
    let head = request(&server, "HEAD", "/file", "", b"", true);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(
        head.contains(&format!("etag: \"{}\"", current.id())),
        "{head}"
    );
    let stale = format!("If-Match: \"{}\"\r\nRange: bytes=3-5\r\n", original.id());
    let rejected = request(&server, "GET", "/file", &stale, b"", true);
    assert!(rejected.starts_with("HTTP/1.1 412"), "{rejected}");
    assert!(!rejected.contains("content-range:") && !rejected.contains("XYZ"));
    let exact = format!("If-Match: \"{}\"\r\nRange: bytes=3-5\r\n", current.id());
    let accepted = request(&server, "GET", "/file", &exact, b"", true);
    assert!(
        accepted.starts_with("HTTP/1.1 206") && accepted.ends_with("XYZ"),
        "{accepted}"
    );
    let whole = format!("If-Match: \"{}\"\r\n", current.id());
    let accepted = request(&server, "GET", "/file", &whole, b"", true);
    assert!(
        accepted.starts_with("HTTP/1.1 200") && accepted.ends_with("UVWXYZ"),
        "{accepted}"
    );
    // Conditions that do not select one immutable revision can't bypass the fence.
    for header in [
        "If-Match: *\r\n".into(),
        format!("If-Match: W/\"{}\"\r\n", current.id()),
        format!("If-Match: \"{}\", \"{}\"\r\n", current.id(), original.id()),
        format!("If-Range: \"{}\"\r\n", current.id()),
        format!(
            "If-Match: \"{}\"\r\nIf-Match: \"{}\"\r\n",
            current.id(),
            current.id()
        ),
    ] {
        let response = request(
            &server,
            "GET",
            "/file",
            &(header + "Range: bytes=3-5\r\n"),
            b"",
            true,
        );
        assert!(response.starts_with("HTTP/1.1 409"), "{response}");
        assert!(!response.contains("XYZ"));
    }
    let unauthorized = request(&server, "GET", "/file", &exact, b"", false);
    assert!(unauthorized.starts_with("HTTP/1.1 401"));
    let still_fenced = request(&server, "GET", "/file", "Range: bytes=3-5\r\n", b"", true);
    assert!(still_fenced.starts_with("HTTP/1.1 409"), "{still_fenced}");
    assert_eq!(drive.read(&original, 3, 3).unwrap(), b"def");
}
#[test]
fn head_and_exact_handle_do_not_change_legacy_pins_or_mix_a_replacement() {
    let temp = tempfile::tempdir().unwrap();
    let mut fixture = super::super::virtual_drive::fixture(temp.path());
    fixture.pool_sync_roots = vec!["crypt:pool".into()];
    fixture.state.lock().unwrap().version = 6;
    let drive = Arc::new(fixture);
    let server = Server::start(drive.clone(), false).unwrap();
    assert!(request(&server, "PUT", "/file", "", b"abcdef", true).starts_with("HTTP/1.1 201"));
    let original = drive.view().unwrap()["file"].clone();
    let legacy = drive.peer_read_pins.lock().unwrap().clone();
    let bases = drive.state.lock().unwrap().bases.clone();
    let pins = || {
        drive
            .pins
            .lock()
            .unwrap()
            .iter()
            .map(|(p, r)| (p.clone(), r.id().to_owned()))
            .collect::<BTreeMap<_, _>>()
    };
    let before = pins();
    assert!(request(&server, "HEAD", "/file", "", b"", true).starts_with("HTTP/1.1 200"));
    let meta = hyper::Request::builder()
        .method("GET")
        .header("if-match", format!("\"{}\"", original.id()))
        .body(())
        .unwrap();
    let fs = VirtualFs {
        drive: drive.clone(),
        quota_unavailable: Arc::new(AtomicBool::new(false)),
        write_stats: server.write_stats.clone(),
        read_guard: super::read_guard::ReadGuard::for_request(&meta),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut file = DavFileSystem::open(
            &fs,
            &DavPath::new("/file").unwrap(),
            dav_server::fs::OpenOptions {
                read: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(file.read_bytes(3).await.unwrap().as_ref(), b"abc");
        assert_eq!(*drive.peer_read_pins.lock().unwrap(), legacy);
        assert_eq!(drive.state.lock().unwrap().bases, bases);
        assert_eq!(pins(), before);
        assert!(request(&server, "PUT", "/file", "", b"UVWXYZ", true).starts_with("HTTP/1.1 204"));
        assert_eq!(
            file.metadata().await.unwrap().etag().as_deref(),
            Some(original.id())
        );
        assert_eq!(file.read_bytes(3).await.unwrap().as_ref(), b"def");
    });
}

#[test]
fn lost_spool_body_is_not_a_revision_conflict_or_zero_filled_success() {
    let temp = tempfile::tempdir().unwrap();
    let drive = Arc::new(super::super::virtual_drive::fixture(temp.path()));
    let server = Server::start(drive.clone(), false).unwrap();
    assert!(request(&server, "PUT", "/file", "", b"abcdef", true).starts_with("HTTP/1.1 201"));
    let revision = drive.view().unwrap()["file"].clone();
    let Revision::Local { path, .. } = revision else {
        panic!("fixture must use a local spool image")
    };
    // Fault only this disposable source. Its pinned metadata still advertises
    // the original length; losing the payload must fail the HTTP stream.
    fs::remove_file(path).unwrap();
    let out = request(&server, "GET", "/file", "", b"", true);
    assert!(
        !out.starts_with("HTTP/1.1 409") && !out.starts_with("HTTP/1.1 412"),
        "{out:?}"
    );
    assert!(!out.contains('\0') && !out.ends_with("abcdef"), "{out:?}");
    let body = out.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    assert!(body.len() < 6, "unexpected synthesized body: {out:?}");
}

#[test]
fn endpoint_identity_is_stable_and_occupied_port_never_changes_it() {
    let temp = tempfile::tempdir().unwrap();
    let (listener, token) = endpoint(temp.path()).unwrap();
    let address = listener.local_addr().unwrap();
    let before = fs::read(temp.path().join("dav-identity.json")).unwrap();
    assert!(endpoint(temp.path()).is_err());
    assert_eq!(
        before,
        fs::read(temp.path().join("dav-identity.json")).unwrap()
    );
    drop(listener);
    let (again, same) = endpoint(temp.path()).unwrap();
    assert_eq!(again.local_addr().unwrap(), address);
    assert_eq!(same, token);
}
#[test]
fn same_size_revisions_have_distinct_cache_metadata() {
    let a = Meta {
        size: 4,
        directory: false,
        tag: "a".into(),
    };
    let b = Meta {
        size: 4,
        directory: false,
        tag: "b".into(),
    };
    assert_ne!(a.modified().unwrap(), b.modified().unwrap());
    assert_ne!(a.etag(), b.etag());
}
