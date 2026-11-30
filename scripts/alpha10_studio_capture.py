#!/usr/bin/env python3
"""Capture the pinned public synthetic Studio model against a local BrixMS source.

The external checkout is read-only. A standalone snapshot is built in scratch;
world directories must be new. Raw stdout and errors are retained as JSONL.
This measures the full original model, including maintained song pairs.
"""

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import tarfile
import time

from cargo_local import build_lock, target_directory


def run(command, **kwargs):
    return subprocess.run(command, check=True, text=True, capture_output=True, **kwargs).stdout.strip()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def metric(pattern, output, cast=float):
    found = re.search(pattern, output)
    if not found:
        raise ValueError(f"missing metric {pattern!r} in successful scale output")
    return cast(found.group(1))


def build_snapshot(command, target, binary, env, log):
    """Copy Cargo's reported executable before another cooperating build runs."""
    with build_lock(target):
        build = subprocess.run(command, env=env, text=True, capture_output=True)
        log.write_text(build.stdout + build.stderr)
        if build.returncode == 0:
            artifacts = [json.loads(line) for line in build.stdout.splitlines() if line.strip()]
            executables = {item["executable"] for item in artifacts
                           if item.get("reason") == "compiler-artifact"
                           and item.get("target", {}).get("name") == "scale"
                           and "example" in item.get("target", {}).get("kind", [])
                           and item.get("executable")}
            if len(executables) != 1:
                raise ValueError("successful build must report exactly one scale executable")
            binary.parent.mkdir()
            shutil.copy2(Path(executables.pop()), binary)
        return build


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--studio", required=True, type=Path)
    parser.add_argument("--studio-commit", default="3a9ff30f98a6f3512c748f290e8facbebc112695")
    parser.add_argument("--runtime", required=True, type=Path, help="local brix-kb crate directory")
    parser.add_argument("--target-dir", type=Path, help="reusable Cargo cache; defaults to the runtime repository's shared cache")
    parser.add_argument("--scratch", required=True, type=Path, help="new directory, retained after capture")
    parser.add_argument("--output", required=True, type=Path, help="new JSONL file")
    parser.add_argument("--songs", default=300, type=int)
    parser.add_argument("--progressions", default=[40, 1000000], nargs="+", type=int)
    parser.add_argument("--repetitions", default=5, type=int)
    parser.add_argument("--optional-joins", action="store_true", help="rewrite only the pinned 3a9ff30 fixture")
    parser.add_argument("--ordinal-prejoin", action="store_true", help="attach song ordinals before expanding progression pairs in the pinned fixture")
    parser.add_argument("--factor-pair-witnesses", action="store_true", help="share distinct song-pair witnesses before the motif joins in the pinned fixture")
    parser.add_argument("--compact-storage", action="store_true", help="opt fresh captured worlds into compressed packs and compact indexes")
    parser.add_argument("--keep-worlds", action="store_true", help="retain generated worlds after successful capture")
    args = parser.parse_args()
    if not 1 <= args.songs <= 300 or not 1 <= args.repetitions <= 10:
        parser.error("songs must be 1..300, repetitions 1..10")
    if any(value < 1 for value in args.progressions):
        parser.error("progression pools must be positive")
    runtime = args.runtime.resolve()
    if not (runtime / "Cargo.toml").is_file():
        parser.error("--runtime must name the brix-kb crate")
    scratch = args.scratch.resolve()
    scratch.mkdir(parents=True, exist_ok=False)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    studio_commit = run(["git", "-C", str(args.studio), "rev-parse", args.studio_commit])
    archive = subprocess.run(
        ["git", "-C", str(args.studio), "archive", studio_commit, "crates/model"],
        check=True, capture_output=True,
    ).stdout
    with tarfile.open(fileobj=io.BytesIO(archive)) as bundle:
        bundle.extractall(scratch, filter="data")
    fixture = scratch / "crates/model"
    if args.optional_joins or args.ordinal_prejoin or args.factor_pair_witnesses or args.compact_storage:
        if studio_commit != "3a9ff30f98a6f3512c748f290e8facbebc112695":
            parser.error("Studio rewrites are defined only for the pinned 3a9ff30 source")
    if args.optional_joins:
        from alpha10_studio_rewrite import rewrite_snapshot
        rewrite_snapshot(fixture)
    if args.ordinal_prejoin:
        from alpha10_studio_rewrite import rewrite_ordinal_prejoin
        rewrite_ordinal_prejoin(fixture)
    if args.factor_pair_witnesses:
        from alpha10_studio_rewrite import rewrite_factor_pair_witnesses
        rewrite_factor_pair_witnesses(fixture)
    if args.compact_storage:
        from alpha10_studio_rewrite import rewrite_compact_storage
        rewrite_compact_storage(fixture)
    from alpha10_studio_rewrite import instrument_precise_metrics
    instrument_precise_metrics(fixture)
    # Cargo can otherwise reuse a same-named copied package whose source mtimes
    # predate the previous build in a shared target. Keep library imports stable
    # while making each retained capture's package identity unambiguous.
    fixture_package = "tea-model-capture-" + sha(str(fixture).encode())[:16]
    manifest = (
        f'[package]\nname={json.dumps(fixture_package)}\nversion="0.0.0"\nedition="2024"\n'
        '[lib]\nname="tea_model"\n'
        '[workspace]\n[dependencies]\n'
        f'brix-kb={{path={json.dumps(str(runtime))}}}\nserde_json="1"\n'
        '[dev-dependencies]\ntempfile="3"\n[profile.release]\nlto="thin"\n'
    )
    (fixture / "Cargo.toml").write_text(manifest)
    runtime_head = run(["git", "-C", str(runtime), "rev-parse", "HEAD"])
    runtime_root = Path(run(["git", "-C", str(runtime), "rev-parse", "--show-toplevel"]))
    source_paths = subprocess.run(
        ["git", "-C", str(runtime_root), "ls-files", "--cached", "--others", "--exclude-standard", "-z"],
        check=True, capture_output=True,
    ).stdout.decode().split("\0")
    source_hashes = {
        name: sha((runtime_root / name).read_bytes()) for name in sorted(set(source_paths))
        if name and (name.endswith((".rs", ".toml", ".brix")) or name == "Cargo.lock")
        and (runtime_root / name).is_file()
    }
    runtime_diff = subprocess.run(
        ["git", "-C", str(runtime), "diff", "HEAD"], check=True, capture_output=True,
    ).stdout
    metadata = {
        "schema": "brix.alpha10.studio-capture@1",
        "studio_commit": studio_commit,
        "studio_archive_sha256": sha(archive),
        "runtime_commit": runtime_head,
        "runtime_diff_sha256": sha(runtime_diff),
        "runtime_path": str(runtime),
        "runtime_source_sha256": sha(json.dumps(source_hashes, sort_keys=True).encode()),
        "fixture_manifest": manifest,
        "fixture_package": fixture_package,
        "host": platform.platform(),
        "machine": platform.machine(),
        "rustc": run(["rustc", "--version"]),
        "songs": args.songs,
        "optional_join_rewrite": args.optional_joins,
        "ordinal_prejoin_rewrite": args.ordinal_prejoin,
        "factored_pair_witnesses": args.factor_pair_witnesses,
        "compact_storage": args.compact_storage,
        "rewrite_sha256": sha(Path(__file__).with_name("alpha10_studio_rewrite.py").read_bytes()),
        "disk_accounting": "recursive file lengths, decimal MB, after twenty fixed edit commits",
        "timing_precision": "existing Instant values emitted as f64 seconds/milliseconds after measurement",
    }
    # Save the exact tracked runtime changes, rather than just their hash.
    (scratch / "runtime.patch").write_bytes(runtime_diff)
    (scratch / "runtime-sources.json").write_text(json.dumps(source_hashes, indent=2, sort_keys=True))
    target = target_directory(runtime_root, args.target_dir)
    env = dict(os.environ, CARGO_TARGET_DIR=str(target))
    metadata["cargo_target_dir"] = str(target)
    command = ["cargo", "build", "--offline", "--release", "--jobs", "2", "--message-format=json", "--manifest-path", str(fixture / "Cargo.toml"), "--example", "scale"]
    with args.output.open("x") as output:
        output.write(json.dumps({"phase": "build-start", "command": command, **metadata}) + "\n")
        output.flush()
        binary = scratch / "bin/scale"
        build = build_snapshot(command, target, binary, env, scratch / "build.log")
        if build.returncode:
            output.write(json.dumps({"phase": "build-failed", "returncode": build.returncode, "stderr": build.stderr, **metadata}) + "\n")
            raise SystemExit(build.returncode)
        metadata["binary_sha256"] = sha(binary.read_bytes())
        metadata["lockfile_sha256"] = sha((fixture / "Cargo.lock").read_bytes())
        for pool in args.progressions:
            for repetition in range(1, args.repetitions + 1):
                world = scratch / f"world-{pool}-{repetition}"
                command = [str(binary), str(world), str(args.songs)]
                print(f"progressions={pool} repetition={repetition}", flush=True)
                started = time.monotonic()
                result = subprocess.run(command, env=dict(env, PROGRESSIONS=str(pool)), text=True, capture_output=True)
                record = {
                    **metadata, "phase": "run", "progressions": pool, "repetition": repetition,
                    "command": command, "returncode": result.returncode,
                    "process_wall_seconds": time.monotonic() - started,
                    "stdout": result.stdout, "stderr": result.stderr,
                }
                if result.returncode == 0:
                    measurements = [json.loads(line.removeprefix("BRIX_STUDIO_METRICS "))
                                    for line in result.stdout.splitlines()
                                    if line.startswith("BRIX_STUDIO_METRICS ")]
                    if len(measurements) != 1:
                        raise ValueError("successful capture must emit one precise measurement record")
                    measurements = measurements[0]
                    disk_bytes = sum(path.stat().st_size for path in world.rglob("*") if path.is_file())
                    if disk_bytes != measurements["disk_bytes"]:
                        raise ValueError("independent recursive disk accounting differs from the example")
                    record.update({
                        "facts": metric(r"facts (\d+)", result.stdout, int),
                        "load_seconds": measurements["load_seconds"],
                        "disk_mb": disk_bytes / 1_000_000,
                        "disk_bytes": disk_bytes,
                        "commit_median_ms": measurements["commit_median_ms"],
                        "commit_p95_ms": measurements["commit_p95_ms"],
                        "reopen_ms": measurements["reopen_ms"],
                        "read_ms": measurements["read_ms"],
                        "reported_load_seconds": metric(r"load ([\d.]+) s", result.stdout),
                        "reported_disk_mb": metric(r"disk ([\d.]+) MB", result.stdout),
                    })
                output.write(json.dumps(record) + "\n")
                output.flush()
                if result.returncode:
                    raise SystemExit(result.returncode)
                if not args.keep_worlds:
                    # Only this process's newly created derived world is removed.
                    # Source snapshots, patches, logs and raw records are retained.
                    shutil.rmtree(world)


if __name__ == "__main__":
    main()
