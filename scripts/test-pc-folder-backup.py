#!/usr/bin/env python3
"""Exercise incremental backups against a disposable local rclone crypt pool."""
import argparse
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import tempfile


def run(argv, env, expect=True, failure_contains=None):
    result = subprocess.run(list(map(str, argv)), env=env, capture_output=True,
                            encoding="utf-8", errors="replace", timeout=180)
    if (result.returncode == 0) != expect or (
            failure_contains and failure_contains not in result.stderr):
        raise AssertionError(f"{argv[0]} {argv[1:4]} -> {result.returncode}\n"
                             f"{result.stdout}\n{result.stderr}")
    return result.stdout


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rpool", type=Path, required=True)
    parser.add_argument("--rclone", required=True)
    parser.add_argument("--scratch", type=Path, required=True)
    args = parser.parse_args()
    app = args.rpool.resolve(strict=True)
    rclone = Path(shutil.which(args.rclone) or args.rclone).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="backup-fixture-", dir=args.scratch) as within:
        root = Path(within).resolve(strict=True)
        config = root / "fixture.conf"
        home = root / "pc-first"
        recovery = root / "pc-recovery"
        cloud = root / "ciphertext"
        source = root / "local-folder"
        scratch = root / "private-scratch"
        for folder in (home, recovery, cloud, source, scratch):
            folder.mkdir()
        env = {k: v for k, v in os.environ.items()
               if not k.startswith(("RPOOL_", "RCLONE_"))}
        env.update(RPOOL_CONFIG_DIR=str(home), RCLONE_CONFIG=str(config))
        for key in ("TMPDIR", "TEMP", "TMP"):
            env[key] = str(scratch)
        secret = run([rclone, "obscure", "disposable-fixture-only"], env).strip()
        config.write_text(f"[cipher]\ntype = crypt\nremote = {cloud.as_posix()}\n"
                          f"password = {secret}\nfilename_encryption = standard\n", encoding="utf-8")
        prefix = [app, "--rclone", rclone]
        run(prefix + ["pool", "set", "backup-test", "--remote", "cipher:backup-root",
                      "--shard-mib", "1", "--data-shards", "1", "--parity-shards", "0",
                      "--workers", "1", "--retries", "1"], env)
        backup = prefix + ["backup", "--pool", "backup-test", "--name", "fixture"]
        with config.open("a", encoding="utf-8") as handle:
            handle.write("\n[plaintext]\ntype = local\n")
        denied = root / "plaintext-target"
        pool_file = home / "pools.json"
        settings = json.loads(pool_file.read_text(encoding="utf-8"))
        settings["pools"]["unencrypted"] = dict(settings["pools"]["backup-test"],
                                                  remotes=[f"plaintext:{denied.as_posix()}"])
        pool_file.write_text(json.dumps(settings), encoding="utf-8")
        run(prefix + ["backup", "--pool", "unencrypted", "--name", "fixture", "create", source],
            env, expect=False)
        assert not denied.exists()
        print("PASS: refuses plaintext backup destination before creating objects")

        def create(uploaded, reused):
            output = run(backup + ["create", source], env)
            match = re.search(r"^snapshot=(\S+) uploaded_files=(\d+) reused_files=(\d+)$",
                              output, re.M)
            assert match and tuple(map(int, match.groups()[1:])) == (uploaded, reused), output
            return match[1]

        def blob_ids():
            names = run([rclone, "lsf", "--dirs-only", "cipher:backup-root"], env).splitlines()
            return {name.rstrip("/") for name in names if name.startswith("bkb-v1-")}

        (source / "sub").mkdir()
        (source / "empty-directory").mkdir()
        (source / "empty.txt").touch()
        (source / "sub" / "unchanged.txt").write_bytes(b"unchanged content")
        (source / "deleted.txt").write_bytes(b"will be deleted")
        changed = source / "change.txt"
        changed.write_bytes(b"before")
        original = changed.stat()
        first = create(3, 0)
        assert len(blob_ids()) == 3
        changed.write_bytes(b"after!")  # same length; deliberately restore the original mtime
        os.utime(changed, ns=(original.st_atime_ns, original.st_mtime_ns))
        (source / "deleted.txt").unlink()
        (source / "added.txt").write_bytes(b"new file")
        (source / "sub").rename(source / "renamed")
        second = create(2, 1)
        assert len(blob_ids()) == 5
        assert run(backup + ["list"], env).splitlines() == [second, first]
        # Read-only checks never change either snapshot or create a new one.
        assert f"snapshot={second} payloads_readable=true" in run(backup + ["verify", "latest"], env)
        preview = run(backup + ["retention-preview", "--keep-last", "1", "--max-logical-bytes", "1"], env)
        assert "review_count=1 deleted=0" in preview and f"review_snapshot={first}" in preview
        assert f"review_snapshot={second}" not in preview
        run(backup + ["run-due", source, "--since-unix", "1"], env, expect=False,
            failure_contains="run-due requires --sftp-routes")
        # The release binary must reject candidate routes before opening them,
        # without falling through to the legacy writer or creating a snapshot.
        for action in (["create", source], ["resume", source],
                       ["run-due", source, "--since-unix", "1"], ["list"]):
            run(backup + ["--sftp-routes", source / "absent-routes.json"] + action,
                env, expect=False, failure_contains="strict SFTP routes are disabled in this build")
        print("PASS: release rejects strict routes without legacy fallback")
        assert run(backup + ["list"], env).splitlines() == [second, first]
        print("PASS: latest payload verification, non-destructive retention and strict scheduling boundary")
        assert not list(source.rglob("*.rpool*"))
        print("PASS: same-size/same-mtime edit and additions upload; rename reuses; delete is not mirrored")

        link = source / "zz-link"
        link_target = root / "link-target"
        link_target.mkdir()
        if os.name == "nt":
            run([env["COMSPEC"], "/d", "/c", "mklink", "/J", link, link_target], env)
        else:
            link.symlink_to(link_target, target_is_directory=True)
        run(backup + ["create", source], env, expect=False,
            failure_contains="the backup source contains a link")
        assert run(backup + ["list"], env).splitlines() == [second, first]
        if os.name == "nt":
            link.rmdir()
        else:
            link.unlink()
        print("PASS: failed capture creates no snapshot or damage to earlier snapshots")

        # A fresh PC only has restored pool settings and the same crypt keys.
        shutil.copyfile(home / "pools.json", recovery / "pools.json")
        env["RPOOL_CONFIG_DIR"] = str(recovery)
        assert run(backup + ["list"], env).splitlines() == [second, first]
        # A malformed, unrelated index must not stop exact recovery of good data.
        bad_index = "bki-v1-fixture-ffffffffffffffff-" + "0" * 32
        corrupt = root / "corrupt-payload"
        corrupt.write_bytes(b"{}")
        run([rclone, "copyto", corrupt, f"cipher:backup-root/{bad_index}/manifest.json"], env)
        assert run(backup + ["list"], env).splitlines() == [second, first]
        older = root / "recover-older"
        newer = root / "recover-newer"
        run(backup + ["restore", first, "--to", older], env)
        run(backup + ["restore", second, "--to", newer], env)
        assert (older / "deleted.txt").read_bytes() == b"will be deleted"
        assert (older / "change.txt").read_bytes() == b"before"
        assert (older / "sub" / "unchanged.txt").read_bytes() == b"unchanged content"
        assert (older / "empty-directory").is_dir() and (older / "empty.txt").read_bytes() == b""
        assert not (older / "added.txt").exists()
        assert not (newer / "deleted.txt").exists()
        assert (newer / "change.txt").read_bytes() == b"after!"
        assert (newer / "added.txt").read_bytes() == b"new file"
        assert (newer / "renamed" / "unchanged.txt").read_bytes() == b"unchanged content"
        if os.name != "nt":
            wrapper = root / "rclone-no-listing"
            wrapper.write_text('#!/bin/sh\nfor arg do\n  [ "$arg" != lsf ] || exit 1\ndone\n'
                               f'exec {shlex.quote(str(rclone))} "$@"\n', encoding="utf-8")
            wrapper.chmod(0o700)
            unlisted = [app, "--rclone", wrapper] + backup[3:]
            run(unlisted + ["list"], env, expect=False)
            exact = root / "no-listing-output"
            run(unlisted + ["restore", first, "--to", exact], env)
            assert (exact / "deleted.txt").read_bytes() == b"will be deleted"
            print("PASS: exact snapshot recovery does not require root listings")
        run(backup + ["restore", second, "--to", older], env, expect=False)
        assert (older / "change.txt").read_bytes() == b"before"
        assert all("bkb-v1-" not in p.name and "bki-v1-" not in p.name
                   for p in cloud.rglob("*"))
        print("PASS: fresh-PC recovery with damaged unrelated index, old/new data, no-overwrite")

        integrity = root / "integrity-folder"
        integrity.mkdir()
        (integrity / "data").write_bytes(b"GOOD")
        other = prefix + ["backup", "--pool", "backup-test", "--name", "integrity"]
        known = blob_ids()
        run(other + ["create", integrity], env)
        damaged, = blob_ids() - known
        names = run([rclone, "lsf", "-R", "--files-only", f"cipher:backup-root/{damaged}"], env).splitlines()
        shard, = (name for name in names if name != "manifest.json")
        corrupt.write_bytes(b"EVIL")
        run([rclone, "copyto", "--ignore-times", corrupt, f"cipher:backup-root/{damaged}/{shard}"], env)
        result = run(other + ["create", integrity], env)
        snapshot, = re.findall(r"^snapshot=(\S+) uploaded_files=1 reused_files=0$", result, re.M)
        assert len(blob_ids() - known) == 2
        recovered = root / "repaired-output"
        run(other + ["restore", snapshot, "--to", recovered], env)
        assert (recovered / "data").read_bytes() == b"GOOD"
        print("PASS: same-size remote corruption is not reused; new verified archive restores")

        # A shard-valid replacement with the same archive name and size must still
        # match the original snapshot's file-wide BLAKE3 before being reused.
        replacement, = blob_ids() - known - {damaged}
        forged = root / replacement
        forged.write_bytes(b"EVIL")
        run(prefix + ["put", forged, "--pool", "backup-test", "--id", replacement], env)
        final = run(other + ["create", integrity], env)
        final_id, = re.findall(r"^snapshot=(\S+) uploaded_files=1 reused_files=0$", final, re.M)
        final_output = root / "file-digest-output"
        run(other + ["restore", final_id, "--to", final_output], env)
        assert (final_output / "data").read_bytes() == b"GOOD"
        print("PASS: even a shard-valid wrong file is not reused across snapshots")

        # Model the standard migration output, not a destructive retire: new
        # locations and physical IDs, the original logical names and bytes.
        # The recovery pool does not contain or list any original objects.
        final_blob, = blob_ids() - known - {damaged, replacement}
        staged = root / "relocation-input"
        staged.mkdir()
        run(prefix + ["pool", "set", "restore-only", "--remote", "cipher:relocated-only",
                      "--shard-mib", "1", "--data-shards", "1", "--parity-shards", "0",
                      "--workers", "1", "--retries", "1"], env)
        for number, logical in enumerate((final_id, final_blob), 1):
            payload = staged / logical
            run(prefix + ["get", f"cipher:backup-root/{logical}/manifest.json", payload], env)
            run(prefix + ["put", payload, "--pool", "restore-only",
                          "--id", f"migrate-{number:024x}"], env)
        moved = prefix + ["backup", "--pool", "restore-only", "--name", "integrity"]
        assert run(moved + ["list"], env).splitlines() == [final_id]
        relocated_output = root / "relocated-only-output"
        run(moved + ["restore", final_id, "--to", relocated_output], env)
        assert (relocated_output / "data").read_bytes() == b"GOOD"
        result = run(moved + ["create", integrity], env)
        assert re.search(r"^snapshot=\S+ uploaded_files=0 reused_files=1$", result, re.M), result
        print("PASS: relocated-only archive discovery, restore, and verified reuse")


if __name__ == "__main__":
    main()
