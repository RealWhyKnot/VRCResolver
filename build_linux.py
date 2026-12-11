#!/usr/bin/env python3
from __future__ import annotations

import argparse
import hashlib
import os
import re
import shutil
import stat
import subprocess
import sys
import zipfile
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from typing import NoReturn

VERSION_PATTERN = re.compile(r"^\d{4}\.\d+\.\d+\.\d+(-([A-Fa-f0-9]{4}|beta))?$")
BINARIES = ("vrcresolver", "vrcresolver-updater", "vrcresolver-uninstaller")
MANIFEST_RELATIVE = "data/release-manifest.tsv"
CARGO_TIMEOUT_SECONDS = 900


@dataclass(frozen=True)
class BuildOptions:
    version: str
    package: bool
    skip_zip: bool
    ytdlp_exe: str
    artifacts_dir: str


@dataclass(frozen=True)
class BuildLayout:
    repo_root: Path
    target_dir: Path
    build_dir: Path


def fail(message: str) -> NoReturn:
    sys.stderr.write(f"{message}\n")
    raise SystemExit(1)


def find_program(name: str) -> str:
    resolved = shutil.which(name)
    if not resolved:
        fail(f"Required executable not found in PATH: {name}")
    return resolved


def git_output(repo_root: Path, arguments: list[str]) -> str:
    git_program = shutil.which("git")
    if not git_program:
        return ""
    try:
        completed = subprocess.run(
            [git_program, *arguments],
            cwd=repo_root,
            check=False,
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=15,
            **({"creationflags": getattr(subprocess, "CREATE_NO_WINDOW", 0)} if os.name == "nt" else {}),
        )
    except OSError:
        return ""
    if completed.returncode != 0:
        return ""
    return completed.stdout.strip()


def resolve_version(repo_root: Path, requested: str) -> str:
    if requested:
        if not VERSION_PATTERN.match(requested):
            fail(f"Invalid --version '{requested}'. Expected YYYY.M.D.N, YYYY.M.D.N-XXXX, or YYYY.M.D.N-beta.")
        return requested
    today = datetime.now(UTC).strftime("%Y.%-m.%-d")
    short_head = git_output(repo_root, ["rev-parse", "--short=4", "HEAD"]).upper() or "0000"
    return f"{today}.0-{short_head}"


def resolve_channel(full_version: str, git_dirty: str) -> str:
    if full_version.endswith("-beta"):
        return "nightly"
    dirty_local = os.environ.get("GITHUB_ACTIONS") != "true" and bool(git_dirty)
    if "-" in full_version or dirty_local:
        return "dev"
    return "release"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest().upper()


def write_manifest(root_dir: Path, output_file: Path, skip_relative: str) -> list[str]:
    rows: list[tuple[str, str, int]] = []
    for path in sorted(root_dir.rglob("*")):
        if not path.is_file():
            continue
        relative = path.relative_to(root_dir).as_posix()
        if skip_relative and relative == skip_relative:
            continue
        if relative.endswith((".manifest.tsv", ".zip")):
            continue
        rows.append((relative, sha256_file(path), path.stat().st_size))
    lines = [f"{sha}\t{size}\t{relative}" for relative, sha, size in rows]
    output_file.write_text("\n".join(lines) + ("\n" if lines else ""), encoding="utf-8", newline="\n")
    return lines


def stage_ytdlp_wrapper(
    layout: BuildLayout,
    options: BuildOptions,
    *,
    require_wrapper: bool,
    environment: dict[str, str],
) -> None:
    destination = layout.build_dir / "tools" / "yt-dlp.exe"
    candidate = Path(options.ytdlp_exe) if options.ytdlp_exe else layout.repo_root / "dist" / "tools" / "yt-dlp.exe"
    if options.ytdlp_exe:
        if not candidate.is_file():
            fail(f"yt-dlp.exe not found at {candidate}")
        shutil.copy2(candidate, destination)
        return
    if candidate.is_file():
        shutil.copy2(candidate, destination)
        return
    rustup_program = shutil.which("rustup")
    if shutil.which("x86_64-w64-mingw32-gcc") and rustup_program:
        targets = subprocess.run(
            [rustup_program, "target", "list", "--installed"],
            check=False,
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=15,
            **({"creationflags": getattr(subprocess, "CREATE_NO_WINDOW", 0)} if os.name == "nt" else {}),
        )
        if targets.returncode == 0 and "x86_64-pc-windows-gnu" in targets.stdout.splitlines():
            cargo_program = find_program("cargo")
            subprocess.run(
                [
                    cargo_program,
                    "build",
                    "--release",
                    "--locked",
                    "--target",
                    "x86_64-pc-windows-gnu",
                    "-p",
                    "vrcr-ytdlp",
                ],
                cwd=layout.repo_root,
                env=environment,
                timeout=CARGO_TIMEOUT_SECONDS,
                check=True,
                **({"creationflags": getattr(subprocess, "CREATE_NO_WINDOW", 0)} if os.name == "nt" else {}),
            )
            built = layout.target_dir / "x86_64-pc-windows-gnu" / "release" / "yt-dlp.exe"
            shutil.copy2(built, destination)
            return
    if require_wrapper:
        fail("Cannot package Linux archive without Windows tools/yt-dlp.exe (pass --ytdlp-exe PATH).")
    sys.stderr.write("Warning: tools/yt-dlp.exe not bundled (pass --ytdlp-exe PATH for Proton use).\n")


def build_zip_archive(build_dir: Path, zip_path: Path) -> None:
    resolved_zip = zip_path.resolve()
    executable_entries = {*BINARIES, "vrcresolver-updater.next"}
    entries = sorted(
        path
        for path in build_dir.rglob("*")
        if path.is_file() and path.resolve() != resolved_zip and not path.name.endswith((".manifest.tsv", ".zip"))
    )
    with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        for file_path in entries:
            relative = file_path.relative_to(build_dir).as_posix()
            entry_info = zipfile.ZipInfo(relative)
            entry_info.compress_type = zipfile.ZIP_DEFLATED
            mode = 0o755 if relative in executable_entries else 0o644
            entry_info.external_attr = (stat.S_IFREG | mode) << 16
            archive.writestr(entry_info, file_path.read_bytes())


def stage_distribution(
    layout: BuildLayout,
    full_version: str,
    options: BuildOptions,
    *,
    require_wrapper: bool,
    environment: dict[str, str],
) -> None:
    release_dir = layout.target_dir / "release"
    if layout.build_dir.exists():
        shutil.rmtree(layout.build_dir)
    (layout.build_dir / "tools").mkdir(parents=True, exist_ok=True)
    (layout.build_dir / "data").mkdir(parents=True, exist_ok=True)

    for binary in BINARIES:
        source_binary = release_dir / binary
        if not source_binary.is_file():
            fail(f"{binary} missing after cargo build")
        destination = layout.build_dir / binary
        shutil.copy2(source_binary, destination)
        destination.chmod(0o755)

    staged_updater = layout.build_dir / "vrcresolver-updater.next"
    shutil.copy2(layout.build_dir / "vrcresolver-updater", staged_updater)
    staged_updater.chmod(0o755)

    stage_ytdlp_wrapper(
        layout,
        options,
        require_wrapper=require_wrapper,
        environment=environment,
    )

    (layout.build_dir / "data" / "version.txt").write_text(full_version, encoding="utf-8")
    hashes_src = layout.repo_root / "data" / "wrapper_hashes.txt"
    hashes_dst = layout.build_dir / "data" / "wrapper_hashes.txt"
    if hashes_src.is_file():
        shutil.copy2(hashes_src, hashes_dst)
    else:
        hashes_dst.write_text("", encoding="utf-8")

    write_manifest(layout.build_dir, layout.build_dir / MANIFEST_RELATIVE, MANIFEST_RELATIVE)


def package_release(layout: BuildLayout, full_version: str, artifacts_dir: str) -> None:
    artifact_root = Path(artifacts_dir) if artifacts_dir else layout.build_dir
    if not artifact_root.is_absolute():
        artifact_root = layout.repo_root / artifact_root
    artifact_root.mkdir(parents=True, exist_ok=True)
    manifest_path = artifact_root / f"vrcresolver-linux-x86_64-v{full_version}.manifest.tsv"
    zip_path = artifact_root / f"vrcresolver-linux-x86_64-v{full_version}.zip"
    if zip_path.exists():
        zip_path.unlink()
    manifest_lines = write_manifest(layout.build_dir, manifest_path, "")
    build_zip_archive(layout.build_dir, zip_path)
    sys.stdout.write(f"Manifest: {manifest_path} ({len(manifest_lines)} files)\n")
    sys.stdout.write(f"Release zip: {zip_path}\n")


def parse_args() -> BuildOptions:
    parser = argparse.ArgumentParser(description="Build and package VRCResolver for Linux x86_64.")
    parser.add_argument("--version", default="", help="Release or dev version string.")
    parser.add_argument("--package", action="store_true", help="Create the release zip and manifest.")
    parser.add_argument("--skip-zip", action="store_true", help="Build without zipping.")
    parser.add_argument("--ytdlp-exe", default="", help="Path to the Windows yt-dlp.exe wrapper.")
    parser.add_argument("--artifacts-dir", default="", help="Output directory for release artifacts.")
    parsed = parser.parse_args()
    return BuildOptions(
        version=str(parsed.version),
        package=bool(parsed.package),
        skip_zip=bool(parsed.skip_zip),
        ytdlp_exe=str(parsed.ytdlp_exe),
        artifacts_dir=str(parsed.artifacts_dir),
    )


def main() -> int:
    options = parse_args()
    repo_root = Path(__file__).resolve().parent
    create_package = bool(options.package and not options.skip_zip)
    full_version = resolve_version(repo_root, options.version)
    asm_version = full_version.split("-", 1)[0]
    git_sha = git_output(repo_root, ["rev-parse", "--short=12", "HEAD"]) or "<unknown>"
    git_dirty = "-dirty" if git_output(repo_root, ["status", "--porcelain"]) else ""
    build_time = datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    channel = resolve_channel(full_version, git_dirty)

    sys.stdout.write(f"Building Linux Version: {full_version}\n")
    sys.stdout.write(f"BuildInfo: GitSha={git_sha}{git_dirty} BuildTime={build_time} Channel={channel}\n")

    environment = os.environ.copy()
    environment["VRCR_VERSION"] = asm_version
    environment["VRCR_GIT_SHA"] = f"{git_sha}{git_dirty}"
    environment["VRCR_BUILD_TIME"] = build_time
    environment["VRCR_CHANNEL"] = channel

    cargo_program = find_program("cargo")
    subprocess.run(
        [
            cargo_program,
            "build",
            "--release",
            "--locked",
            "-p",
            "vrcr-watchdog",
            "-p",
            "vrcr-updater",
            "-p",
            "vrcr-uninstaller",
        ],
        cwd=repo_root,
        env=environment,
        timeout=CARGO_TIMEOUT_SECONDS,
        check=True,
        **({"creationflags": getattr(subprocess, "CREATE_NO_WINDOW", 0)} if os.name == "nt" else {}),
    )

    target_dir = Path(environment["CARGO_TARGET_DIR"]) if environment.get("CARGO_TARGET_DIR") else repo_root / "target"
    layout = BuildLayout(
        repo_root=repo_root,
        target_dir=target_dir,
        build_dir=repo_root / "dist-linux",
    )
    stage_distribution(
        layout,
        full_version,
        options,
        require_wrapper=create_package,
        environment=environment,
    )
    if create_package:
        package_release(layout, full_version, options.artifacts_dir)

    sys.stdout.write(f"Linux build complete: v{full_version}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
