#!/usr/bin/env python3
"""Run Cargo with an isolated default cache per canonical workspace root.

Usage: python3 scripts/cargo_local.py build --workspace
Cargo arguments pass through unchanged. --target-dir and CARGO_TARGET_DIR win
without namespacing and are caller-managed. The Git default is isolated by the
canonical workspace-root path; source archives use their own target/cargo.
"""

from contextlib import contextmanager
import fcntl
import hashlib
import os
from pathlib import Path
import shlex
import subprocess
import sys


ROOT = Path(__file__).resolve().parent.parent


def target_directory(root=ROOT, explicit=None, environ=None):
    environ = os.environ if environ is None else environ
    selected = explicit or environ.get("CARGO_TARGET_DIR")
    if selected:
        return Path(selected).resolve()
    workspace_root = Path(root).resolve()
    try:
        common = subprocess.check_output(
            ["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
            cwd=workspace_root, stderr=subprocess.DEVNULL, text=True,
        ).strip()
    except (FileNotFoundError, subprocess.CalledProcessError):
        return workspace_root / "target/cargo"
    # Share the top-level target location across linked worktrees, but keep
    # first-party compiler outputs namespaced by their canonical source root.
    workspace_hash = hashlib.sha256(str(workspace_root).encode()).hexdigest()
    return Path(common).parent / "target/cargo/workspaces" / workspace_hash


@contextmanager
def build_lock(target):
    """Serialize cooperating builds and binary snapshots, including test phases.

    Keep the lock outside the cache so `cargo clean` cannot unlink a held lock.
    Direct Cargo commands do not participate; do not run them concurrently in
    the same cache while qualifying or capturing a benchmark.
    """
    target = Path(target).resolve()
    target.parent.mkdir(parents=True, exist_ok=True)
    identity = hashlib.sha256(str(target).encode()).hexdigest()[:16]
    with (target.parent / f".brix-build-{identity}.lock").open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print(f"Waiting for local build using {target}", flush=True)
            fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            yield
        finally:
            fcntl.flock(lock, fcntl.LOCK_UN)


def main(argv=None):
    args = list(sys.argv[1:] if argv is None else argv)
    if not args or args == ["--help"]:
        print(__doc__)
        return 0
    explicit = None
    # Do not interpret arguments passed to a program after Cargo's `--`.
    for index, value in enumerate(args):
        if value == "--":
            break
        if value == "--target-dir" and index + 1 < len(args):
            explicit = args[index + 1]
            args[index + 1] = str(Path(explicit).resolve())
        elif value.startswith("--target-dir="):
            explicit = value.split("=", 1)[1]
            args[index] = "--target-dir=" + str(Path(explicit).resolve())
    target = target_directory(explicit=explicit)
    print(f"Cargo cache: {target}\n{shlex.join(['cargo', *args])}", flush=True)
    with build_lock(target):
        return subprocess.run(["cargo", *args], cwd=ROOT,
                              env=dict(os.environ, CARGO_TARGET_DIR=str(target))).returncode


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        sys.exit(130)
