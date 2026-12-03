"""Shared fixtures for the brix-client pytest suite.

Locates `brix` using `BRIX_BIN`, then `CARGO_TARGET_DIR`, then the shared
Git-worktree cache used by `scripts/cargo_local.py`. Plain Cargo builds can
still be selected explicitly with `BRIX_BIN` or `CARGO_TARGET_DIR`.
"""

import hashlib
import os
from pathlib import Path
import subprocess

import pytest


def repo_root() -> Path:
    # bindings/python/tests/conftest.py -> repo root is three parents up.
    return Path(__file__).resolve().parents[3]


def _cargo_target_dir(root: Path, environ: dict[str, str]) -> Path:
    configured = environ.get("CARGO_TARGET_DIR")
    if configured:
        return Path(configured).resolve()
    try:
        common = subprocess.check_output(
            ["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
            cwd=root,
            stderr=subprocess.DEVNULL,
            text=True,
        ).strip()
    except (FileNotFoundError, subprocess.CalledProcessError):
        return root.resolve() / "target/cargo"
    canonical_root = root.resolve()
    workspace_hash = hashlib.sha256(str(canonical_root).encode()).hexdigest()
    return Path(common).parent / "target/cargo/workspaces" / workspace_hash


def resolve_brix_bin() -> Path:
    env_bin = os.environ.get("BRIX_BIN")
    if env_bin:
        return Path(env_bin)
    root = repo_root()
    return _cargo_target_dir(root, os.environ) / "debug" / "brix"


@pytest.fixture(scope="session")
def brix_bin() -> str:
    bin_path = resolve_brix_bin()
    if not bin_path.exists():
        if os.environ.get("BRIX_BIN"):
            pytest.fail(f"BRIX_BIN points to a missing brix binary: '{bin_path}'")
        pytest.skip(
            f"brix binary not found at '{bin_path}' (set BRIX_BIN or "
            "CARGO_TARGET_DIR to the build output, or run "
            "`python3 scripts/cargo_local.py build -p brix-cli`)"
        )
    return str(bin_path)


@pytest.fixture(scope="session")
def examples_dir() -> Path:
    return repo_root()
