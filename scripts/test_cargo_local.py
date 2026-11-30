"""Cache selection and benchmark isolation regressions (no Rust compilation)."""

import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import alpha10_studio_capture as capture
import cargo_local


class CacheTests(unittest.TestCase):
    def test_explicit_target_overrides_environment_without_git(self):
        with patch.object(cargo_local.subprocess, "check_output") as git:
            target = cargo_local.target_directory(explicit="target/custom", environ={"CARGO_TARGET_DIR": "elsewhere"})
        self.assertEqual(target, Path("target/custom").resolve())
        git.assert_not_called()

    def test_environment_target_is_resolved_from_callers_directory(self):
        self.assertEqual(cargo_local.target_directory(environ={"CARGO_TARGET_DIR": "relative-cache"}),
                         Path("relative-cache").resolve())

    def test_same_worktree_reuses_its_namespace_under_common_cache(self):
        with patch.object(cargo_local.subprocess, "check_output", return_value="/repo/.git\n"):
            root = Path("/tmp/worktree").resolve()
            expected = Path("/repo/target/cargo/workspaces") / hashlib.sha256(
                str(root).encode()
            ).hexdigest()
            self.assertEqual(cargo_local.target_directory(root, environ={}), expected)

    def test_different_worktrees_get_distinct_namespaces_under_common_cache(self):
        with patch.object(cargo_local.subprocess, "check_output", return_value="/repo/.git\n"):
            left = cargo_local.target_directory(Path("/tmp/worktree-a"), environ={})
            right = cargo_local.target_directory(Path("/tmp/worktree-b"), environ={})
        self.assertNotEqual(left, right)
        self.assertEqual(left.parent, Path("/repo/target/cargo/workspaces"))
        self.assertEqual(right.parent, Path("/repo/target/cargo/workspaces"))

    def test_source_archive_falls_back_to_its_own_cache(self):
        with patch.object(cargo_local.subprocess, "check_output", side_effect=subprocess.CalledProcessError(128, "git")):
            self.assertEqual(cargo_local.target_directory(Path("/archive"), environ={}),
                             Path("/archive/target/cargo"))

    def test_lock_excludes_another_process_and_releases_after_exception(self):
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / "cache"
            with self.assertRaisesRegex(RuntimeError, "interrupted"):
                with cargo_local.build_lock(target):
                    lock = next(Path(directory).glob(".brix-build-*.lock"))
                    probe = ["python3", "-c", "import fcntl,sys; f=open(sys.argv[1], 'a'); fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)", str(lock)]
                    result = subprocess.run(probe, capture_output=True)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(b"BlockingIOError", result.stderr)
                    raise RuntimeError("interrupted")
            self.assertEqual(subprocess.run(probe, capture_output=True).returncode, 0)

    def test_wrapper_preserves_failure_and_cargo_argument_precedence(self):
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / "explicit"
            with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(Path(directory) / "environment")}), \
                    patch.object(cargo_local.subprocess, "run", return_value=subprocess.CompletedProcess([], 101)) as cargo, \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(cargo_local.main(["build", f"--target-dir={target}"]), 101)
                self.assertEqual(cargo.call_args.kwargs["env"]["CARGO_TARGET_DIR"], str(target.resolve()))

    def test_program_arguments_do_not_change_cache(self):
        with tempfile.TemporaryDirectory() as directory:
            with patch.dict(os.environ, {"CARGO_TARGET_DIR": directory}), \
                    patch.object(cargo_local.subprocess, "run", return_value=subprocess.CompletedProcess([], 0)) as cargo, \
                    contextlib.redirect_stdout(io.StringIO()):
                cargo_local.main(["run", "--", "--target-dir=program-argument"])
                self.assertEqual(cargo.call_args.kwargs["env"]["CARGO_TARGET_DIR"], str(Path(directory).resolve()))


class SnapshotTests(unittest.TestCase):
    def test_capture_pins_reported_executable_independently_of_shared_cache(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            executable = root / "shared/some-target/release/examples/scale"
            executable.parent.mkdir(parents=True)
            executable.write_bytes(b"measured version")
            executable.chmod(0o755)
            message = json.dumps({"reason": "compiler-artifact", "target": {"name": "scale", "kind": ["example"]}, "executable": str(executable)})
            build = subprocess.CompletedProcess([], 0, stdout=message, stderr="")
            binary = root / "scratch/bin/scale"
            binary.parent.parent.mkdir()
            with patch.object(capture.subprocess, "run", return_value=build):
                capture.build_snapshot([], root / "shared", binary, {}, root / "build.log")
            executable.write_bytes(b"next build")
            self.assertEqual(binary.read_bytes(), b"measured version")
            self.assertTrue(os.access(binary, os.X_OK))

    def test_failed_build_cannot_use_stale_binary(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            build = subprocess.CompletedProcess([], 101, stdout="", stderr="compile failed")
            binary = root / "bin/scale"
            with patch.object(capture.subprocess, "run", return_value=build):
                self.assertEqual(capture.build_snapshot([], root / "cache", binary, {}, root / "build.log").returncode, 101)
            self.assertFalse(binary.exists())
            self.assertEqual((root / "build.log").read_text(), "compile failed")


if __name__ == "__main__":
    unittest.main()
