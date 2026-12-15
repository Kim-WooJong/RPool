#!/usr/bin/env python3
"""Lose one real OpenSSH HARDLINK response during a synthetic CLI backup.

Run with an explicitly built --rpool binary on macOS/Linux. Requires Python
3.9+, rclone, the OpenSSH client tools, sftp-server, and an sshd that can run
in inetd mode as the invoking user. No system SSH configuration is changed.

The default is round-robin. Free-ratio-unbounded overrides only statvfs
capacity fields for three loopback test roots. Neither mode simulates or
establishes closure on a real provider.
"""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pwd
import re
import shlex
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading


HOST = "127.0.0.1"
POOL = "Synthetic"
JOB = "fixture"
ALIASES = ("fixture_a", "fixture_b", "fixture_c")
TARGET = ALIASES[1]  # Second required replica in pool order, not completion order.
ROUND_ROBIN, FREE_RATIO = "round-robin", "free-ratio-unbounded"
FREE_PERCENTS = (95, 94, 20)
QUOTA_BLOCK_BYTES, QUOTA_BLOCKS_PER_PERCENT = 4096, 2048  # 800 MiB per disk.
SNAPSHOT = re.compile(r"bki-v1-fixture-[0-9a-f]{16}-[0-9a-f]{32}")
BLOB = re.compile(r"bkb-v1-[0-9a-f]{32}")
CIPHER = re.compile(r"[0-9a-v]+")  # rclone crypt's standard base32hex encoding.
PAYLOAD_FILE = "sub/payload.bin"
MIB = 1 << 20
FXP_VERSION, FXP_OPEN, FXP_MKDIR, FXP_REALPATH = 2, 3, 14, 16
FXP_STATUS, FXP_EXTENDED, FXP_EXTENDED_REPLY = 101, 200, 201
FX_OK = 0
HARDLINK = b"hardlink@openssh.com"
STATVFS = b"statvfs@openssh.com"


def check(condition, message):
    if not condition:
        raise AssertionError(message)


def run(argv, env, expect=True, timeout=180):
    args = list(map(str, argv))
    result = subprocess.run(args, env=env, capture_output=True, timeout=timeout)
    check((result.returncode == 0) == expect,
          f"{args!r} -> {result.returncode}\n{command_output(result)}")
    return result


def command_output(result):
    return (result.stdout + b"\n" + result.stderr).decode("utf-8", "replace")


def private(path):
    path.mkdir(mode=0o700)
    return path


def json_file(path):
    return json.loads(path.read_bytes())


def publish_json(path, value):
    """Atomically publish a complete receipt with no replacement across sessions."""
    with tempfile.NamedTemporaryFile(dir=path.parent) as temp:
        temp.write(json.dumps(value).encode())
        temp.flush()
        os.fsync(temp.fileno())
        try:
            os.link(temp.name, path)
        except FileExistsError:
            return False
    return True


def log_event(root, event, **fields):
    line = (json.dumps(dict(event=event, session=os.getpid(), **fields)) + "\n").encode()
    fd = os.open(root / "wire.jsonl", os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
    try:
        check(os.write(fd, line) == len(line), "incomplete SFTP evidence log record")
    finally:
        os.close(fd)


def state_path(root, required=True):
    paths = list((root / "config" / "backup-runs-v1").glob("pool-*/job-fixture/run-*/state.json"))
    if not paths and not required:
        return None
    check(len(paths) == 1, f"expected one frozen backup run, got {paths}")
    return paths[0]


def run_state(root, required=True):
    path = state_path(root, required)
    return json_file(path) if path is not None else None


def archive_ids(state):
    index = state["id"]
    blob = state["entries"][PAYLOAD_FILE]["archive"]
    check(SNAPSHOT.fullmatch(index) and BLOB.fullmatch(blob), "unexpected frozen archive IDs")
    return index, blob


def replica(root, alias):
    return root / "replicas" / alias


def cipher_tree(raw):
    """The oracle has exactly one encrypted archive with known test filenames."""
    archive, = raw.iterdir()
    manifest, = (p for p in archive.iterdir() if p.is_file())
    children = {len(list(p.iterdir())): p for p in archive.iterdir() if p.is_dir()}
    check(set(children) == {1, 2}, "unexpected local crypt oracle tree")
    check(all(CIPHER.fullmatch(p.name) for p in raw.rglob("*")), "nonstandard crypt oracle path")
    return {"archive": archive.name, "manifest": manifest.name,
            "data": children[2].name, "parity": children[1].name}


def learn_cipher_names(root, settings, path):
    """Use a local independent crypt oracle, never create any replica parent."""
    relative = path.removeprefix(str(root / "replicas") + "/").split("/")
    if (len(relative) not in (2, 3) or relative[0] not in ALIASES
            or not all(CIPHER.fullmatch(part) for part in relative[1:])):
        return
    target = root / "cipher-names.json"
    if target.exists():
        return
    with (root / "provision.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if target.exists():
            return
        state = run_state(root, required=False)
        if state is None:
            return
        names = {}
        for which, archive in zip(("index", "blob"), archive_ids(state)):
            run([settings["rclone"], "--config", root / "oracle.conf", "copy",
                 root / "oracle-source", f"oracle_{which}:{archive}"], settings["env"], timeout=30)
            names[which] = cipher_tree(root / f"oracle-{which}")
        check(relative[1] in {item["archive"] for item in names.values()},
              f"SFTP archive path does not match frozen IDs: {path}")
        check(publish_json(target, names), "cipher name configuration unexpectedly raced")


def read_exact(fd, length):
    data = bytearray()
    while len(data) < length:
        chunk = os.read(fd, length - len(data))
        if not chunk:
            if not data:
                return None
            raise EOFError("truncated SFTP frame")
        data.extend(chunk)
    return bytes(data)


def read_frame(fd):
    header = read_exact(fd, 4)
    if header is None:
        return None
    size, = struct.unpack(">I", header)
    check(0 < size <= (2 << 20), f"unexpected SFTP frame size: {size}")
    body = read_exact(fd, size)
    if body is None:
        raise EOFError("missing SFTP frame body")
    return header, body


def write_frame(fd, frame):
    pending = memoryview(frame[0] + frame[1])
    while pending:
        pending = pending[os.write(fd, pending):]


def u32(body, offset):
    return struct.unpack_from(">I", body, offset)[0]


def string(body, offset):
    end = offset + 4 + u32(body, offset)
    check(end <= len(body), "truncated SFTP string")
    return body[offset + 4:end], end


def stage_path(root, raw):
    path = Path(os.fsdecode(raw))
    check(path.parent.name == ".rpool-stage" and path.parent.parent.parent == root / "replicas"
          and path.parent.parent.name in ALIASES and re.fullmatch(r"[0-9a-f]{32}", path.name),
          f"unexpected SFTP stage path: {path}")
    return path


def advertised_statvfs(body):
    offset = 5  # VERSION has a protocol version, not a request ID.
    versions = []
    while offset < len(body):
        extension, offset = string(body, offset)
        version, offset = string(body, offset)
        if extension == STATVFS:
            versions.append(version)
    return versions == [b"2"]


def rewrite_statvfs(frame, percent):
    header, body = frame
    check(body[0] == FXP_EXTENDED_REPLY and len(body) == 5 + 11 * 8,
          "invalid OpenSSH statvfs v2 reply")
    # Keep packet type, request ID, all inode counts, fsid, flags, and namemax.
    free = percent * QUOTA_BLOCKS_PER_PERCENT
    capacity = struct.pack(">5Q", QUOTA_BLOCK_BYTES, QUOTA_BLOCK_BYTES,
                           100 * QUOTA_BLOCKS_PER_PERCENT, free, free)
    return header, body[:5] + capacity + body[5 + len(capacity):]


def relay(root):
    """Pass object I/O through to OpenSSH; fault one status and optionally model disk quotas."""
    settings = json_file(root / "fixture.json")
    quota_mode = settings["placement"] == FREE_RATIO
    quota_paths = {os.fsencode(replica(root, alias)): i for i, alias in enumerate(ALIASES)}
    statvfs_advertised = threading.Event()
    outstanding = {}
    statvfs = {}
    mutex = threading.Lock()
    with subprocess.Popen([settings["sftp_server"], "-d", root], cwd=root,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0) as server:
        def forward_requests():
            try:
                while (frame := read_frame(0)) is not None:
                    body = frame[1]
                    if body[0] == FXP_REALPATH:
                        path, _ = string(body, 5)
                        learn_cipher_names(root, settings, os.fsdecode(path))
                    elif body[0] == FXP_MKDIR:
                        path, offset = string(body, 5)
                        check(u32(body, offset) == 4 and u32(body, offset + 4) == 0o700,
                              "archive parent request was not private")
                        log_event(root, "mkdir", path=os.fsdecode(path))
                    elif body[0] == FXP_OPEN:
                        path, offset = string(body, 5)
                        if u32(body, offset) & (2 | 8 | 16 | 32):  # WRITE/CREAT/TRUNC/EXCL
                            log_event(root, "stage_open", stage=str(stage_path(root, path)))
                    elif body[0] == FXP_EXTENDED:
                        extension, offset = string(body, 5)
                        if quota_mode and extension == STATVFS:
                            path, end = string(body, offset)
                            check(end == len(body), "invalid statvfs request")
                            request = u32(body, 1)
                            with mutex:
                                check(request not in statvfs and request not in outstanding,
                                      "duplicate SFTP request ID")
                                statvfs[request] = path
                            log_event(root, "statvfs_request", request=request, path=os.fsdecode(path))
                        elif extension == HARDLINK:
                            src, offset = string(body, offset)
                            dst, end = string(body, offset)
                            stage = stage_path(root, src)
                            final = Path(os.fsdecode(dst))
                            parts = final.relative_to(stage.parent.parent).parts
                            check(end == len(body) and len(parts) in (2, 3)
                                  and all(CIPHER.fullmatch(p) for p in parts), "invalid fixture HARDLINK")
                            target = json_file(root / "cipher-names.json")["index"]
                            if final == replica(root, TARGET) / target["archive"] / target["manifest"]:
                                index, _ = archive_ids(run_state(root))
                                address = f"{TARGET}:{index}/manifest.json".encode()
                                digest = subprocess.check_output(
                                    [settings["rclone"], "--config", root / "oracle.conf", "hashsum", "blake3", "-"],
                                    input=address, env=settings["env"], timeout=15,
                                ).decode().split()[0]
                                markers = list((root / "config" / "backup-runs-v1").glob(
                                    f"pool-*/job-fixture/run-*/{digest}.json"))
                                check(len(markers) == 1 and json_file(markers[0])["address_id"] == digest,
                                      "the exact final link was requested before the dispatch marker existed")
                                log_event(root, "marker_before_target_link")
                            request = u32(body, 1)
                            detail = dict(request=request, stage=str(stage), final=str(final))
                            with mutex:
                                check(request not in outstanding and request not in statvfs,
                                      "duplicate SFTP request ID")
                                outstanding[request] = detail
                            log_event(root, "link_request", **detail)
                    write_frame(server.stdin.fileno(), frame)
            except BrokenPipeError:
                pass
            finally:
                server.stdin.close()

        threading.Thread(target=forward_requests, daemon=True).start()
        while (frame := read_frame(server.stdout.fileno())) is not None:
            body = frame[1]
            if quota_mode and body[0] == FXP_VERSION and advertised_statvfs(body):
                statvfs_advertised.set()
            if quota_mode and body[0] in (FXP_STATUS, FXP_EXTENDED_REPLY):
                request = u32(body, 1)
                with mutex:
                    path = statvfs.pop(request, None)
                if path in quota_paths:
                    if body[0] == FXP_EXTENDED_REPLY:
                        check(statvfs_advertised.is_set(), "OpenSSH did not advertise statvfs v2")
                        percents = (FREE_PERCENTS[::-1] if (root / "quota-inverted.json").is_file()
                                    else FREE_PERCENTS)
                        percent = percents[quota_paths[path]]
                        frame = rewrite_statvfs(frame, percent)
                        log_event(root, "statvfs_reply", request=request, path=os.fsdecode(path),
                                  free_percent=percent)
                    else:
                        # A real server error must reach the client unmodified.
                        log_event(root, "statvfs_status", request=request, path=os.fsdecode(path),
                                  status=u32(body, 5))
            if body[0] == FXP_STATUS:
                with mutex:
                    detail = outstanding.pop(u32(body, 1), None)
                if detail is not None:
                    status = u32(body, 5)
                    log_event(root, "link_status", status=status, **detail)
                    index = json_file(root / "cipher-names.json")["index"]
                    target = replica(root, TARGET) / index["archive"] / index["manifest"]
                    if status == FX_OK and detail["final"] == str(target):
                        check(os.path.samefile(detail["stage"], target),
                              "OpenSSH FX_OK did not produce the expected hardlink")
                        receipt = dict(session=os.getpid(), status=status, **detail)
                        if publish_json(root / "dropped.json", receipt):
                            log_event(root, "drop_status", status=status, **detail)
                            # The server has committed. Do not forward the STATUS.
                            # Shut down only this subsystem and its sftp-server.
                            server.terminate()
                            try:
                                server.wait(timeout=3)
                            except subprocess.TimeoutExpired:
                                server.kill()
                            return 71
            write_frame(1, frame)
        return server.wait(timeout=3)


def generate_key(root, name, keygen, env):
    run([keygen, "-q", "-t", "ed25519", "-N", "", "-f", root / name], env, timeout=15)
    return " ".join((root / (name + ".pub")).read_text().split()[:2])


def inetd(connection, sshd, conf, errors, env):
    with connection, errors.open("ab", buffering=0) as stderr:
        with subprocess.Popen([sshd, "-i", "-e", "-f", conf], stdin=connection,
                              stdout=connection, stderr=stderr, env=env) as child:
            try:
                child.wait(timeout=60)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
                raise


def accept_loop(listener, stop, sshd, conf, errors, env):
    active = set()
    with ThreadPoolExecutor(max_workers=16) as workers:
        while not stop.is_set():
            try:
                connection, _ = listener.accept()
            except socket.timeout:
                pass
            else:
                active.add(workers.submit(inetd, connection, sshd, conf, errors, env))
            done = {work for work in active if work.done()}
            for work in done:
                work.result()
            active -= done
        for work in active:
            work.result()


@contextmanager
def loopback(root, sshd, env, user, host_pub):
    conf = root / "sshd.conf"
    errors = root / "sshd.log"
    relay_script = root / "relay.py"
    shutil.copyfile(Path(__file__).resolve(), relay_script)
    command = shlex.join([str(Path(sys.executable).resolve()), "-I", "-B", str(relay_script),
                          "--relay", str(root)])
    conf.write_text(f"HostKey {root}/host_key\nAuthorizedKeysFile {root}/authorized_keys\n"
                    f"PidFile {root}/sshd.pid\nAllowUsers {user}\nUsePAM no\n"
                    "PasswordAuthentication no\nKbdInteractiveAuthentication no\n"
                    "PubkeyAuthentication yes\nAuthorizedKeysCommand none\nDisableForwarding yes\n"
                    "PermitTTY no\nPermitUserRC no\nPermitUserEnvironment no\n"
                    f"Subsystem sftp {command}\nForceCommand {command}\n")
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
        listener.bind((HOST, 0))
        listener.listen(32)
        listener.settimeout(0.1)
        port = listener.getsockname()[1]
        (root / "known_hosts").write_text(f"[{HOST}]:{port} {host_pub}\n")
        stop = threading.Event()
        with ThreadPoolExecutor(max_workers=1) as acceptor:
            task = acceptor.submit(accept_loop, listener, stop, sshd, conf, errors, env)
            try:
                yield port
            finally:
                stop.set()
                task.result()


def crypt_section(alias, remote, password):
    return (f"[{alias}]\ntype = crypt\nremote = {remote}\npassword = {password}\n"
            "filename_encryption = standard\ndirectory_name_encryption = true\n\n")


def configure(root, rclone, ssh, sftp_server, port, user, env, placement):
    pin = root / "known_hosts"
    credential = root / "client_key"
    password = run([rclone, "obscure", "synthetic-sftp-resume-only"], env).stdout.decode().strip()
    roots = {}
    config = ""
    for alias in ALIASES:
        remote = replica(root, alias)
        config += crypt_section(alias, f"raw_{alias}:{remote}", password)
        config += (f"[raw_{alias}]\ntype = sftp\nhost = {HOST}\nport = {port}\nuser = {user}\n"
                   f"key_file = {credential}\nknown_hosts_file = {pin}\n"
                   "shell_type = none\ndisable_hashcheck = true\n\n")
        roots[alias] = dict(ssh_executable=str(ssh), host=HOST, port=port, user=user,
                            identity_file=str(credential), known_hosts_file=str(pin),
                            sftp_root=str(remote))
    (root / "rclone.conf").write_text(config)
    (root / "routes.json").write_text(json.dumps(dict(version=1, routes=roots)))
    if placement == FREE_RATIO:
        # Separate synthetic disk quotas, not independent outage domains: all
        # three aliases still use this one real loopback SSH server.
        domains = {f"raw_{alias}": dict(capacity=f"disk-{alias}", failure="fixture-loopback")
                   for alias in ALIASES}
        (root / "config" / "provider_domains.json").write_text(json.dumps(dict(version=1, remotes=domains)))
    oracle = ""
    for which in ("index", "blob"):
        oracle += crypt_section(f"oracle_{which}", private(root / f"oracle-{which}"), password)
    (root / "oracle.conf").write_text(oracle)
    source = private(root / "oracle-source")
    private(source / "data")
    private(source / "parity")
    for name in ("manifest.json", "data/00000000.bin", "data/00000001.bin", "parity/g00000000-p000.bin"):
        (source / name).touch()
    (root / "fixture.json").write_text(json.dumps(dict(rclone=str(rclone), sftp_server=str(sftp_server),
                                                     env=env, placement=placement)))


def events(root):
    return [json.loads(line) for line in (root / "wire.jsonl").read_bytes().splitlines()]


def fingerprints(root):
    result = {}
    for alias in ALIASES:
        for path in replica(root, alias).rglob("*"):
            if path.is_file() and ".rpool-stage" not in path.parts:
                info = path.stat()
                result[str(path)] = (info.st_ino, hashlib.sha256(path.read_bytes()).hexdigest())
    return result


def check_wire(root, initial, before):
    wire = events(root)
    links = [event for event in wire if event["event"] == "link_request"]
    statuses = [event for event in wire if event["event"] == "link_status"]
    stages = [event["stage"] for event in wire if event["event"] == "stage_open"]
    drops = [event for event in wire if event["event"] == "drop_status"]
    fields = ("session", "request", "stage", "final")

    def ident(event):
        return tuple(event[k] for k in fields)

    check(wire[:len(initial)] == initial, "initial wire evidence changed")
    check(len(drops) == 1 and drops[0]["status"] == FX_OK
          and {k: v for k, v in drops[0].items() if k != "event"} == json_file(root / "dropped.json")
          and ident(drops[0]) in {ident(e) for e in statuses}, f"unexpected lost responses: {drops}")
    check(Counter(ident(e) for e in statuses) == Counter(ident(e) for e in links)
          and all(e["status"] == FX_OK for e in statuses), "unconfirmed or failed server link")
    check(Counter(stages) == Counter(e["stage"] for e in links) and len(set(stages)) == len(stages),
          "unused or duplicate stage upload")
    after = fingerprints(root)
    check(Counter(e["final"] for e in links) == Counter(after.keys()),
          "a final object was shipped more than once or lacks a wire receipt")
    check(all(after.get(path) == fingerprint for path, fingerprint in before.items()),
          "a committed object was replaced or changed during resume")
    check(all(e["final"] not in before for e in wire[len(initial):] if e["event"] == "link_request"),
          "resume re-dispatched a previously committed final object")
    return wire, len(links), len(stages)


def check_manifest_destinations(root, names, aliases):
    actual = tuple(alias for alias in ALIASES
                   if (replica(root, alias) / names["archive"] / names["manifest"]).is_file())
    check(actual == aliases, f"unexpected manifest destinations: {actual}, expected {aliases}")


def manifest_replicas(rclone, env, archive, aliases):
    copies = [run([rclone, "cat", f"{alias}:{archive}/manifest.json"], env).stdout for alias in aliases]
    check(copies[0] and all(c == copies[0] for c in copies), f"divergent replicas for {archive}")
    manifest = json.loads(copies[0])
    check(manifest["version"] == 2 and manifest["archive_id"] == manifest["original_name"] == archive,
          f"wrong manifest identity for {archive}")
    coding = manifest["coding"]
    check((coding["algorithm"], coding["data_shards"], coding["parity_shards"])
          == ("reed-solomon-gf256", 2, 1), f"wrong RS parameters for {archive}")
    return manifest


def frozen_layout(root, *archives):
    directory = state_path(root).parent
    return {(archive, suffix): (directory / (archive + suffix)).read_bytes()
            for archive in archives for suffix in (".rpool.upload.json", ".rpool.json")}


def check_unbounded_layout(frozen, index, blob):
    a, b, _ = (alias + ":" for alias in ALIASES)
    expected = {
        index: [(0, 0, "data", a), (0, 2, "parity", b)],
        blob: [(0, 0, "data", a), (0, 1, "data", b), (0, 2, "parity", a)],
    }
    for archive, layout in expected.items():
        plan = json.loads(frozen[archive, ".rpool.upload.json"])
        manifest = json.loads(frozen[archive, ".rpool.json"])
        check(plan["archive_id"] == manifest["archive_id"] == archive
              and plan["placement"] == FREE_RATIO and plan["coding"] == manifest["coding"]
              and plan["remotes"] == [alias + ":" for alias in ALIASES],
              f"unexpected frozen plan header for {archive}")
        planned, published = plan["shards"], manifest["shards"]
        check(sorted((s["group"], s["slot"], s["kind"], s["remote"]) for s in planned) == layout,
              f"wrong unbounded assignment for {archive}: {planned}")
        check([{k: v for k, v in shard.items() if k != "blake3"} for shard in published] == planned,
              f"frozen manifest changed planned shards for {archive}")
        if archive == blob:
            counts = Counter(s["remote"] for s in published)
            check(max(counts.values()) > manifest["coding"]["parity_shards"],
                  "blob must exceed the per-remote parity-based outage cap")


def check_quota_wire(root, wire, percents, rounds=None):
    requests = [e for e in wire if e["event"] == "statvfs_request"]
    replies = [e for e in wire if e["event"] == "statvfs_reply"]

    def key(event):
        return event["session"], event["request"], event["path"]

    expected = {(str(replica(root, alias)), percent) for alias, percent in zip(ALIASES, percents)}
    observed = Counter((e["path"], e["free_percent"]) for e in replies)
    check(Counter(map(key, requests)) == Counter(map(key, replies))
          and set(observed) == expected and (rounds is None or set(observed.values()) == {rounds}),
          f"unexpected OpenSSH statvfs exchanges: requests={requests}, replies={replies}")


def check_inverted_quotas(root, rclone, env, wire):
    # Probe after resume/reads so these explicit requests cannot hide a replan.
    for alias, percent in zip(ALIASES, FREE_PERCENTS[::-1]):
        remote = f"raw_{alias}:{replica(root, alias)}"
        usage = json.loads(run([rclone, "about", "--json", "--", remote], env).stdout)
        unit = QUOTA_BLOCK_BYTES * QUOTA_BLOCKS_PER_PERCENT
        check((usage["total"], usage["free"], usage["used"]) == (100 * unit, percent * unit, (100 - percent) * unit),
              f"rclone did not observe the inverted quota for {alias}: {usage}")
    check_quota_wire(root, events(root)[len(wire):], FREE_PERCENTS[::-1], 1)


def check_tree(expected, actual):
    def inventory(root):
        return {p.relative_to(root): None if p.is_dir() else p.read_bytes() for p in root.rglob("*")}
    check(inventory(expected) == inventory(actual), f"restore is not byte exact: {actual.name}")


def exercise(root, app, rclone, env, placement):
    quota_mode = placement == FREE_RATIO
    manifest_aliases = ALIASES[:2] if quota_mode else ALIASES
    prefix = [app, "--rclone", rclone]
    run(prefix + ["pool", "set", POOL, *(v for alias in ALIASES for v in ("--remote", alias + ":")),
                  "--placement", placement, "--shard-mib", "1", "--data-shards", "2",
                  "--parity-shards", "1", "--workers", "1", "--retries", "1"], env)
    legacy = prefix + ["backup", "--pool", POOL, "--name", JOB]
    strict = legacy + ["--sftp-routes", root / "routes.json"]
    source = root / "source"
    cycle = strict + ["run-due", source, "--since-unix", "1"]
    create = run(cycle if quota_mode else strict + ["create", source], env, expect=False)
    create_output = command_output(create)
    check((root / "dropped.json").is_file(), f"create failed before the targeted FX_OK: {create_output}")
    state = run_state(root)
    index, blob = archive_ids(state)
    check(not state["completed"] and index in create_output
          and "conditional SFTP publication not confirmed" in create_output,
          f"create did not report the expected unknown outcome: {create_output}")
    receipt = json_file(root / "dropped.json")
    names = json_file(root / "cipher-names.json")
    target = replica(root, TARGET) / names["index"]["archive"] / names["index"]["manifest"]
    check(receipt["status"] == FX_OK and receipt["final"] == str(target)
          and os.path.samefile(receipt["stage"], target), "missing server-committed target hardlink")
    initial = events(root)
    before = fingerprints(root)
    check(str(target) in before, "the dropped acknowledgment must leave the target committed")
    check(sum(e["event"] == "marker_before_target_link" for e in initial) == 1,
          "the targeted dispatch marker was not observed before its real link")
    mkdirs = {e["path"] for e in initial if e["event"] == "mkdir"}
    check(all(str(Path(p).parent) in mkdirs for p in before),
          "a final directory was pre-created instead of provided by the product")
    check_manifest_destinations(root, names["blob"], manifest_aliases)
    if quota_mode:
        # Both layouts are already allocated and both sets of replicas linked.
        check_manifest_destinations(root, names["index"], manifest_aliases)
        check(len(before) == 2 + 3 + 2 * len(manifest_aliases)
              and all(not Path(path).is_relative_to(replica(root, ALIASES[2])) for path in before),
              "wrong committed object count or an unused replica contains an object")
        check_quota_wire(root, initial, FREE_PERCENTS)
        frozen = frozen_layout(root, index, blob)
        check_unbounded_layout(frozen, index, blob)
        check(publish_json(root / "quota-inverted.json", True), "quota ranking was already inverted")
    rejected = run(strict + ["resume", source],
                   dict(env, RCLONE_SFTP_SSH="fixture-never-executed"), expect=False)
    check("SFTP environment overrides" in command_output(rejected), "SFTP override was not refused")
    pin = root / "known_hosts"
    exact_pin = pin.read_bytes()
    pin.write_bytes(exact_pin + b"# changed synthetic trust file\n")
    try:
        rejected = run(strict + ["resume", source], env, expect=False)
        check("configuration changed" in command_output(rejected), "changed trust contents were not refused")
    finally:
        pin.write_bytes(exact_pin)
    if sys.platform == "darwin":
        routes = root / "routes.json"
        run(["/bin/chmod", "+a", "everyone allow write", routes], env)
        try:
            rejected = run(strict + ["resume", source], env, expect=False)
            check("grant in an extended ACL" in command_output(rejected), "ACL grant was not refused")
        finally:
            run(["/bin/chmod", "-N", routes], env)
    check(events(root) == initial and fingerprints(root) == before,
          "a refused resume touched a final object or attempted shipment")
    resume = run(cycle if quota_mode else strict + ["resume", source], env)
    check(f"snapshot={index} " in resume.stdout.decode(), f"resume changed snapshot: {command_output(resume)}")
    state = run_state(root)
    check(state["completed"] and archive_ids(state) == (index, blob), "different or incomplete saved run")
    wire, links, stages = check_wire(root, initial, before)
    if quota_mode:
        check(not any(e["event"] == "statvfs_request" for e in wire[len(initial):]),
              "resume queried quota even though both layouts were already allocated")
        check(not any(e["event"] == "link_request" for e in wire[len(initial):]),
              "resume linked an object even though every object was already committed")
        check(frozen_layout(root, index, blob) == frozen, "resume changed a frozen plan or manifest")
    sealed = fingerprints(root)
    repeat = run(strict + ["resume", source], env)
    check(f"snapshot={index} already_completed=true" in repeat.stdout.decode(), "resume is not idempotent")
    check(f"snapshot={index} already_completed=true" in run(cycle, env).stdout.decode(),
          "same-bound scheduler invocation created a new backup")
    checked = run(strict + ["verify", index], env).stdout.decode()
    check(f"snapshot={index} payloads_readable=true" in checked,
          "backup verify did not read the exact recovered payloads")
    preview = run(strict + ["retention-preview", "--keep-last", "1", "--max-logical-bytes", "1"], env).stdout.decode()
    check("review_count=0 deleted=0" in preview and "protected_over_budget=true" in preview,
          "retention preview must protect the latest snapshot above the budget")
    check(run(strict + ["list"], env).stdout.decode().splitlines() == [index], "strict list is not a singleton")
    manifests = {}
    for which, archive in (("index", index), ("blob", blob)):
        check_manifest_destinations(root, names[which], manifest_aliases)
        manifests[which] = manifest_replicas(rclone, env, archive, manifest_aliases)
        if quota_mode:
            check(manifests[which] == json.loads(frozen[archive, ".rpool.json"]),
                  f"published {which} manifest differs from its frozen manifest")
    manifest = manifests["blob"]
    shards = sorted(manifest["shards"], key=lambda shard: shard["slot"])
    check([(s["group"], s["slot"], s["kind"]) for s in shards]
          == [(0, 0, "data"), (0, 1, "data"), (0, 2, "parity")]
          and {s["remote"] for s in shards} == {alias + ":" for alias in manifest_aliases},
          "fixture did not place one full RS group on the expected roots")
    restored = root / "restored-strict"
    run(strict + ["restore", index, "--to", restored], env)
    check_tree(source, restored)

    recovery = private(root / "recovery-config")
    shutil.copyfile(root / "config" / "pools.json", recovery / "pools.json")
    legacy_env = dict(env, RPOOL_CONFIG_DIR=str(recovery))
    check(run(legacy + ["list"], legacy_env).stdout.decode().splitlines() == [index],
          "legacy reader did not list the same singleton snapshot")
    restored = root / "restored-legacy"
    run(legacy + ["restore", index, "--to", restored], legacy_env)
    check_tree(source, restored)

    # Force reconstruction, not merely a successful read of intact data shards.
    data_alias = shards[0]["remote"].removesuffix(":")
    data_dir = replica(root, data_alias) / names["blob"]["archive"] / names["blob"]["data"]
    missing, = data_dir.iterdir()
    held = root / "withheld-ciphertext"
    missing.rename(held)
    try:
        restored = root / "restored-with-parity"
        run(strict + ["restore", index, "--to", restored], env)
        check_tree(source, restored)
    finally:
        held.rename(missing)
    check(events(root) == wire and fingerprints(root) == sealed,
          "read-only commands or repeat resume changed a final object or attempted a shipment")
    result = dict(snapshot=index, blob=blob, dropped_replies=1, server_status="FX_OK",
                  scheduled_resume=quota_mode, same_cycle_idempotent=True,
                  verify_exact=True, retention_read_only=True,
                  dropped_replica=TARGET, required_replicas=len(manifest_aliases),
                  hardlinks=links, stage_uploads=stages,
                  new_links_on_resume=sum(e["event"] == "link_request" for e in wire[len(initial):]),
                  strict_restore_exact=True, legacy_restore_exact=True, parity_restore_exact=True)
    if quota_mode:
        check_inverted_quotas(root, rclone, env, wire)
        check(fingerprints(root) == sealed, "quota probes changed committed objects")
        result.update(placement=placement, manifest_destinations=list(manifest_aliases),
                      frozen_layout_unchanged=True, quota_queries_on_resume=0,
                      blob_max_shards_per_remote=2, real_provider_closure_tested=False)
    return result


def executable(value):
    path = Path(shutil.which(str(value)) or value).resolve(strict=True)
    check(path.is_file() and os.access(path, os.X_OK), f"not executable: {path}")
    return path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rpool", type=Path, required=True, help="explicit path to the newly built CLI")
    parser.add_argument("--rclone", required=True)
    parser.add_argument("--placement", choices=(ROUND_ROBIN, FREE_RATIO), default=ROUND_ROBIN,
                        help="backup placement fixture (default: %(default)s)")
    parser.add_argument("--scratch", type=Path, required=True,
                        help="existing protected path, not a shared writable /tmp tree")
    parser.add_argument("--sshd", default="/usr/sbin/sshd")
    parser.add_argument("--sftp-server", default=next((p for p in ("/usr/libexec/sftp-server",
                        "/usr/lib/openssh/sftp-server", "/usr/lib/ssh/sftp-server") if Path(p).is_file()),
                        "sftp-server"))
    args = parser.parse_args()
    # Never resolve an installed RPool from PATH.
    app = executable(args.rpool.resolve(strict=True))
    rclone, sshd, sftp_server = map(executable, (args.rclone, args.sshd, args.sftp_server))
    ssh, keygen = map(executable, ("/usr/bin/ssh", "/usr/bin/ssh-keygen"))
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix="rpool-sftp-resume-", dir=args.scratch) as temp:
        root = Path(temp).resolve(strict=True)
        check(re.fullmatch(r"[A-Za-z0-9_./-]+", str(root)), "choose a path without SSH metacharacters")
        user = pwd.getpwuid(os.geteuid()).pw_name
        check(re.fullmatch(r"[A-Za-z0-9_.-]+", user), "fixture requires a plain local SSH username")
        for directory in ("home", "source", "replicas", "config", "tmp", "cache"):
            private(root / directory)
        source = root / "source"
        private(source / "sub")
        private(source / "empty-dir")
        (source / "empty.txt").touch()
        (source / PAYLOAD_FILE).write_bytes(hashlib.shake_256(b"synthetic RS payload").digest(MIB + 4097))
        for alias in ALIASES:
            private(private(replica(root, alias)) / ".rpool-stage")
        env = dict(PATH=os.defpath, HOME=str(root / "home"), TMPDIR=str(root / "tmp"),
                   TMP=str(root / "tmp"), TEMP=str(root / "tmp"), XDG_CACHE_HOME=str(root / "cache"),
                   XDG_CONFIG_HOME=str(root / "config"), RPOOL_CONFIG_DIR=str(root / "config"),
                   RCLONE_CONFIG=str(root / "rclone.conf"), LC_ALL="C")
        host_pub = generate_key(root, "host_key", keygen, env)
        client_pub = generate_key(root, "client_key", keygen, env)
        (root / "authorized_keys").write_text(f"restrict {client_pub}\n")
        try:
            with loopback(root, sshd, env, user, host_pub) as port:
                configure(root, rclone, ssh, sftp_server, port, user, env, args.placement)
                result = exercise(root, app, rclone, env, args.placement)
            print(json.dumps(result))
        except Exception:
            for name in ("wire.jsonl", "sshd.log"):
                path = root / name
                if path.is_file():
                    print(f"--- {name} (tail) ---\n" + "\n".join(path.read_text(errors="replace").splitlines()[-80:]),
                          file=sys.stderr)
            raise


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--relay":
        os.umask(0o077)
        sys.exit(relay(Path(sys.argv[2])))
    main()
