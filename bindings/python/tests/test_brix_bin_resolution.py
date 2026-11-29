"""Unit tests for the pytest CLI binary lookup policy."""

import subprocess

import conftest
import pytest


def test_brix_bin_environment_override_wins_even_if_path_is_missing(monkeypatch, tmp_path):
    explicit = tmp_path / "custom" / "brix"
    monkeypatch.setenv("BRIX_BIN", str(explicit))
    monkeypatch.setenv("CARGO_TARGET_DIR", str(tmp_path / "cargo-target"))
    monkeypatch.setattr(conftest, "repo_root", lambda: tmp_path)

    assert conftest.resolve_brix_bin() == explicit


def test_missing_explicit_brix_bin_fails_instead_of_skipping(monkeypatch, tmp_path):
    explicit = tmp_path / "missing-brix"
    monkeypatch.setenv("BRIX_BIN", str(explicit))
    monkeypatch.setattr(conftest, "resolve_brix_bin", lambda: explicit)
    with pytest.raises(pytest.fail.Exception, match="BRIX_BIN points to a missing brix binary"):
        conftest.brix_bin.__wrapped__()


def test_cargo_target_dir_precedes_git_common_cache(monkeypatch, tmp_path):
    configured = tmp_path / "configured-target"
    monkeypatch.delenv("BRIX_BIN", raising=False)
    monkeypatch.setenv("CARGO_TARGET_DIR", str(configured))
    monkeypatch.setattr(conftest, "repo_root", lambda: tmp_path)
    monkeypatch.setattr(
        conftest.subprocess,
        "check_output",
        lambda *args, **kwargs: (_ for _ in ()).throw(
            AssertionError("Git policy must not override CARGO_TARGET_DIR")
        ),
    )

    assert conftest.resolve_brix_bin() == configured / "debug" / "brix"


def test_default_uses_git_common_directory_cache(monkeypatch, tmp_path):
    root = tmp_path / "worktree"
    common_dir = tmp_path / "main-checkout" / ".git"
    legacy = root / "target/debug/brix"
    shared = common_dir.parent / "target/cargo/debug/brix"
    for path, contents in [(legacy, "stale per-worktree binary"), (shared, "current shared binary")]:
        path.parent.mkdir(parents=True)
        path.write_text(contents)
    monkeypatch.delenv("BRIX_BIN", raising=False)
    monkeypatch.delenv("CARGO_TARGET_DIR", raising=False)
    monkeypatch.setattr(conftest, "repo_root", lambda: root)
    calls = []

    def git_output(args, **kwargs):
        calls.append((args, kwargs))
        return str(common_dir)

    monkeypatch.setattr(conftest.subprocess, "check_output", git_output)

    assert conftest.resolve_brix_bin() == shared
    assert conftest.resolve_brix_bin().read_text() == "current shared binary"
    assert calls[0][1]["cwd"] == root
    assert calls[0][0] == [
        "git", "rev-parse", "--path-format=absolute", "--git-common-dir"
    ]


def test_source_archive_falls_back_to_repo_cargo_cache(monkeypatch, tmp_path):
    monkeypatch.delenv("BRIX_BIN", raising=False)
    monkeypatch.delenv("CARGO_TARGET_DIR", raising=False)
    monkeypatch.setattr(conftest, "repo_root", lambda: tmp_path)

    def git_missing(*args, **kwargs):
        raise subprocess.CalledProcessError(128, "git")

    monkeypatch.setattr(conftest.subprocess, "check_output", git_missing)

    assert conftest.resolve_brix_bin() == tmp_path / "target/cargo/debug/brix"
