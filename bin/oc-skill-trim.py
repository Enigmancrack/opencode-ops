#!/usr/bin/env python3
"""oc-skill-trim — cap skill descriptions in the OpenCode / Claude skill catalog.

Every enabled skill's ``name + description`` is injected into the system prompt
on *every* request. Long descriptions are pure floor cost. This script rewrites
the ``description:`` field in ``SKILL.md`` frontmatter when it exceeds the limit,
cutting at a word boundary and appending an ellipsis.

Idempotent: safe to run after an update rewrites skill bodies.

Usage:
    oc-skill-trim [--max-chars N] [--dry-run] [--list] [--roots DIR[,DIR]]

Default roots:
    ~/.config/opencode/skills
    ~/.claude/skills
"""

import argparse
import json
import sys
from pathlib import Path


def split_frontmatter(text: str) -> tuple[str, str] | None:
    if not text.startswith("---"):
        return None
    end = text.find("\n---", 3)
    if end < 0:
        return None
    return text[:end], text[end:]


def trim_description(desc: str, limit: int) -> str:
    if len(desc) <= limit:
        return desc
    cut = desc[: limit - 1]
    space = cut.rfind(" ")
    if space > limit // 2:
        cut = cut[:space]
    return cut.rstrip(" ,;:-") + "…"


def rewrite(path: Path, limit: int) -> tuple[str, str] | None:
    """Return (old, new) when the file changed, else None."""
    text = path.read_text(encoding="utf-8")
    parts = split_frontmatter(text)
    if parts is None:
        return None
    head, rest = parts
    lines = head.split("\n")
    out: list[str] = []
    i = 0
    changed = False
    while i < len(lines):
        line = lines[i]
        if line.startswith("description:"):
            raw = line[len("description:") :].strip()
            if raw[:1] in (">", "|", '"', "'"):
                out.append(line)  # block or quoted scalar: leave it alone
                i += 1
                continue
            new = trim_description(raw, limit)
            if new != raw:
                out.append("description: " + json.dumps(new, ensure_ascii=False))
                changed = True
            else:
                out.append(line)
            i += 1
            # drop folded continuation lines
            while i < len(lines) and lines[i].startswith((" ", "\t")):
                i += 1
            continue
        out.append(line)
        i += 1
    if not changed:
        return None
    new_text = "\n".join(out) + rest
    return text, new_text


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--max-chars", type=int, default=110)
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--list", action="store_true")
    ap.add_argument("--roots", default="")
    args = ap.parse_args()

    if args.roots:
        roots = [Path(p).expanduser() for p in args.roots.split(",") if p]
    else:
        home = Path.home()
        roots = [home / ".config/opencode/skills", home / ".claude/skills"]

    files = sorted(p for root in roots if root.is_dir() for p in root.glob("*/SKILL.md"))
    changed = 0
    for path in files:
        result = rewrite(path, args.max_chars)
        if result is None:
            continue
        _old, new = result
        changed += 1
        if args.list:
            print(f"trim {path.parent.name}")
        if not args.dry_run:
            path.write_text(new, encoding="utf-8")

    verb = "would trim" if args.dry_run else "trimmed"
    print(f"{verb}: {changed} of {len(files)} skills (limit {args.max_chars} chars)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
