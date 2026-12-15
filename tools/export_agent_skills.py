#!/usr/bin/env python3

from __future__ import annotations

import argparse
import hashlib
import pathlib
import re
import shutil


MAX_GUEST_COMPONENT = 32
MAX_BASENAME = 27


def parse_frontmatter(text: str) -> tuple[str | None, str | None]:
    if not text.startswith("---\n"):
        return None, None

    lines = text.splitlines()
    end_index = None
    for index in range(1, len(lines)):
        if lines[index].strip() == "---":
            end_index = index
            break
    if end_index is None:
        return None, None

    name = None
    description = None
    for raw_line in lines[1:end_index]:
        if ":" not in raw_line:
            continue
        key, value = raw_line.split(":", 1)
        key = key.strip()
        value = value.strip()
        if key == "name" and value:
            name = value
        elif key == "description" and value:
            description = value
    return name, description


def normalize_summary(text: str) -> str:
    return " ".join(text.replace("|", "/").split())


def slugify(text: str) -> str:
    lowered = text.strip().lower()
    lowered = re.sub(r"[^a-z0-9]+", "-", lowered)
    lowered = lowered.strip("-")
    return lowered or "skill"


def guest_filename(skill_name: str, used: set[str]) -> str:
    slug = slugify(skill_name)
    digest = hashlib.sha1(skill_name.encode("utf-8")).hexdigest()[:8]

    candidate_base = slug
    if len(candidate_base) > MAX_BASENAME:
        candidate_base = f"{slug[:18]}-{digest}"
    candidate = f"{candidate_base}.md"

    if len(candidate) > MAX_GUEST_COMPONENT or candidate in used:
        candidate_base = f"{slug[:12]}-{digest}"
        candidate = f"{candidate_base}.md"

    if len(candidate) > MAX_GUEST_COMPONENT:
        raise ValueError(f"guest file name too long after normalization: {candidate}")

    used.add(candidate)
    return candidate


def export_skills(source: pathlib.Path, output: pathlib.Path) -> int:
    skill_files = sorted(source.glob("*/SKILL.md"))
    if output.exists():
        shutil.rmtree(output)
    output.mkdir(parents=True, exist_ok=True)

    used_names: set[str] = set()
    catalog_lines: list[str] = []

    for skill_file in skill_files:
        text = skill_file.read_text(encoding="utf-8")
        frontmatter_name, frontmatter_description = parse_frontmatter(text)
        skill_name = frontmatter_name or skill_file.parent.name
        description = frontmatter_description or f"Imported skill doc for {skill_name}."
        file_name = guest_filename(skill_name, used_names)

        (output / file_name).write_text(text, encoding="utf-8")
        catalog_lines.append(
            f"{skill_name}|{file_name}|{normalize_summary(description)}"
        )

    (output / "catalog.txt").write_text(
        "\n".join(catalog_lines) + ("\n" if catalog_lines else ""),
        encoding="utf-8",
    )
    return len(catalog_lines)


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Export repo .agents skill docs into a guest-safe staged catalog"
    )
    parser.add_argument("--source", required=True, type=pathlib.Path)
    parser.add_argument("--output", required=True, type=pathlib.Path)
    args = parser.parse_args()

    count = export_skills(args.source.resolve(), args.output.resolve())
    print(f"skills_exported={count}")


if __name__ == "__main__":
    main()
