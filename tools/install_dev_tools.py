#!/usr/bin/env python3
"""Install NexusAI development tools for VS Code, Antigravity, Claude Code, Codex, and Kimi."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys

from check_dev_requirements import (
    antigravity_executable,
    check_requirements,
    code_executable,
    native_command,
    report,
)

ROOT = Path(__file__).resolve().parents[1]
SKILLS_ROOT = ROOT / ".agents" / "skills"
# The skills for developing on NexusAI OS.  The other directories next to them
# (site, security, SonarQube) are for maintaining this repository.
SKILL_NAMES = (
    "nexusai-os-dev",
    "nexusai-ai",
    "nexusai-app",
    "nexusai-driver",
    "nexusai-fleet",
    "nexusai-medical",
    "nexusai-model-dev",
    "nexusai-models",
    "nexusai-rattle",
    "nexusai-vision-gui",
    "nexusai-workflow",
    "nxss-sensor",
)
EXTENSION_ROOT = ROOT / "tools" / "vscode-nexusai"
KIMI_PLUGIN = ROOT / "integrations" / "kimi-code" / "nexusai-os"
EXTENSION_ID = "nexusai.nexusai-os-dev"
COPY_MARKER = ".nexusai-dev-source.json"


def package_manifest() -> dict:
    return json.loads((EXTENSION_ROOT / "package.json").read_text(encoding="utf-8"))


def packaged_extension() -> Path:
    version = package_manifest()["version"]
    return EXTENSION_ROOT / f"nexusai-os-dev-{version}.vsix"


def run(command: list[str], *, cwd: Path | None = None) -> None:
    print(f"[run] {shlex.join(str(part) for part in command)}")
    subprocess.run(native_command(command), cwd=cwd, check=True)


def ensure_extension(requested: Path | None, dry_run: bool) -> Path | None:
    if requested:
        package = requested.expanduser().resolve()
        if not package.is_file():
            raise RuntimeError(f"VS Code extension package does not exist: {package}")
        return package
    package = packaged_extension()
    if package.is_file():
        return package
    if dry_run:
        print(f"[dry-run] build the missing VS Code package with npm in {EXTENSION_ROOT}")
        return None
    npm = shutil.which("npm")
    if not npm:
        raise RuntimeError("The VSIX is missing and npm is unavailable to build it.")
    run([npm, "ci"], cwd=EXTENSION_ROOT)
    run([npm, "run", "package"], cwd=EXTENSION_ROOT)
    if not package.is_file():
        raise RuntimeError(f"VS Code packaging did not produce {package}")
    return package


def owned_copy(source_directory: Path, destination: Path) -> bool:
    marker = destination / COPY_MARKER
    if not marker.is_file():
        return False
    try:
        source = json.loads(marker.read_text(encoding="utf-8"))["source"]
    except (OSError, KeyError, ValueError):
        return False
    return Path(source).resolve() == source_directory.resolve()


def copy_skill(source: Path, destination: Path) -> None:
    shutil.copytree(source, destination)
    (destination / COPY_MARKER).write_text(
        json.dumps({"source": str(source.resolve())}, indent=2) + "\n",
        encoding="utf-8",
    )


def install_skill(label: str, source: Path, destination: Path, *, dry_run: bool, copy: bool) -> None:
    if destination.is_symlink():
        if destination.resolve() == source.resolve():
            print(f"[current] {label}: {destination}")
            return
        raise RuntimeError(
            f"{label} already has a different linked skill at {destination}; "
            "move it aside before installing this one."
        )
    previous_copy = destination.is_dir() and owned_copy(source, destination)
    if destination.exists() and not previous_copy:
        raise RuntimeError(
            f"{label} already has an unrelated skill at {destination}; "
            "move it aside before installing this one."
        )
    if dry_run:
        action = "update" if previous_copy else "copy" if copy else "link"
        print(f"[dry-run] {action} {label} skill at {destination}")
        return
    destination.parent.mkdir(parents=True, exist_ok=True)
    if previous_copy:
        shutil.rmtree(destination)
    if copy or previous_copy:
        copy_skill(source, destination)
        print(f"[installed] {label}: copied {source.name} to {destination}")
        return
    try:
        destination.symlink_to(source, target_is_directory=True)
        print(f"[installed] {label}: linked {source.name} to {destination}")
    except OSError as error:
        if destination.exists() or destination.is_symlink():
            raise
        print(f"[info] {label}: directory link unavailable ({error}); copying instead")
        copy_skill(source, destination)
        print(f"[installed] {label}: copied {source.name} to {destination}")


def uninstall_skill(label: str, source: Path, destination: Path, *, dry_run: bool) -> None:
    if destination.is_symlink() and destination.resolve() == source.resolve():
        if dry_run:
            print(f"[dry-run] unlink {label} skill at {destination}")
        else:
            destination.unlink()
            print(f"[removed] {label}: {destination}")
        return
    if destination.is_dir() and owned_copy(source, destination):
        if dry_run:
            print(f"[dry-run] remove owned {label} skill copy at {destination}")
        else:
            shutil.rmtree(destination)
            print(f"[removed] {label}: {destination}")
        return
    if destination.exists() or destination.is_symlink():
        print(f"[keep] {label}: unrelated existing skill at {destination}")
    else:
        print(f"[current] {label}: not installed")


def install_editor(
    label: str,
    code: str | None,
    data_directory: str,
    *,
    extension: Path | None,
    dry_run: bool,
    uninstall: bool,
    isolated_home: Path | None,
) -> None:
    if not code:
        print(f"[skip] {label}: command-line launcher not found; skills are still installed")
        return
    prefix = [code]
    if isolated_home:
        prefix.extend(
            [
                "--extensions-dir",
                str(isolated_home / data_directory / "extensions"),
                "--user-data-dir",
                str(isolated_home / data_directory / "user"),
            ]
        )
    if uninstall:
        command = [*prefix, "--uninstall-extension", EXTENSION_ID]
        if dry_run:
            print(f"[dry-run] {shlex.join(command)}")
        else:
            run(command)
        return
    package = ensure_extension(extension, dry_run)
    command = [*prefix, "--install-extension"]
    if package:
        command.append(str(package))
    else:
        command.append(str(packaged_extension()))
    command.append("--force")
    if dry_run:
        print(f"[dry-run] {shlex.join(command)}")
    else:
        run(command)


def parser() -> argparse.ArgumentParser:
    result = argparse.ArgumentParser(description=__doc__)
    result.add_argument("--home", type=Path, help="alternate home directory (for isolated testing)")
    result.add_argument("--extension", type=Path, help="use a specific VSIX instead of the packaged version")
    result.add_argument("--skip-vscode", action="store_true", help="install only the assistant skills, no editor extension")
    result.add_argument("--copy", action="store_true", help="copy skills instead of linking them to this checkout")
    result.add_argument("--dry-run", action="store_true", help="print actions without changing files or editor state")
    result.add_argument("--uninstall", action="store_true", help="remove only tools owned by this installer")
    result.add_argument("--check", action="store_true", help="check requirements and exit without installing")
    result.add_argument(
        "--skip-requirements",
        action="store_true",
        help="install without the development preflight (not recommended)",
    )
    return result


def main(argv: list[str] | None = None) -> int:
    args = parser().parse_args(argv)
    if args.check and (args.uninstall or args.skip_requirements):
        print("error: --check cannot be combined with --uninstall or --skip-requirements", file=sys.stderr)
        return 2
    for name in SKILL_NAMES:
        if not (SKILLS_ROOT / name / "SKILL.md").is_file():
            print(f"error: shared skill is missing: {SKILLS_ROOT / name}", file=sys.stderr)
            return 1
    if not args.uninstall and not args.skip_requirements:
        checks = check_requirements(
            ROOT,
            needs_npm=not args.skip_vscode and not args.extension and not packaged_extension().is_file(),
            include_vscode=not args.skip_vscode,
            require_make=False,
        )
        report(checks)
        missing = [check for check in checks if check.required and not check.ok]
        if missing:
            print(
                f"error: {len(missing)} required prerequisite(s) are missing; "
                "no editor or assistant files were changed. Fix the listed items and rerun.",
                file=sys.stderr,
            )
            return 1
    if args.check:
        print("All required NexusAI development prerequisites are available.")
        return 0
    home = (args.home or Path.home()).expanduser().resolve()
    kimi_home = (
        home / ".kimi-code"
        if args.home or not os.environ.get("KIMI_CODE_HOME")
        else Path(os.environ["KIMI_CODE_HOME"]).expanduser().resolve()
    )
    hosts = (
        ("Claude Code", home / ".claude" / "skills"),
        ("Codex", home / ".agents" / "skills"),
        ("Kimi Code", kimi_home / "skills"),
        # Read by the Antigravity app, CLI and IDE; the IDE does not read ~/.agents/skills.
        ("Antigravity", home / ".gemini" / "config" / "skills"),
    )
    installs = [
        (label, SKILLS_ROOT / name, directory / name)
        for label, directory in hosts
        for name in SKILL_NAMES
    ]
    errors: list[str] = []
    for label, source, destination in installs:
        try:
            if args.uninstall:
                uninstall_skill(label, source, destination, dry_run=args.dry_run)
            else:
                install_skill(label, source, destination, dry_run=args.dry_run, copy=args.copy)
        except (OSError, RuntimeError) as error:
            errors.append(str(error))
    editors = () if args.skip_vscode else (
        ("VS Code", code_executable(), ".vscode"),
        ("Antigravity IDE", antigravity_executable(), ".antigravity-ide"),
    )
    for label, launcher, data_directory in editors:
        try:
            install_editor(
                label,
                launcher,
                data_directory,
                extension=args.extension,
                dry_run=args.dry_run,
                uninstall=args.uninstall,
                isolated_home=home if args.home else None,
            )
        except (OSError, RuntimeError, subprocess.CalledProcessError) as error:
            errors.append(f"{label}: {error}")
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    if errors:
        print("Installation finished with errors; unrelated existing skills were not changed.", file=sys.stderr)
        return 1
    action = "Uninstall" if args.uninstall else "Install"
    print(f"{action} plan complete." if args.dry_run else f"{action} complete.")
    if not args.uninstall:
        print("Kimi optional commands: /plugins install " + str(KIMI_PLUGIN))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
