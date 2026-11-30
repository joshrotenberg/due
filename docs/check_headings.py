#!/usr/bin/env python3
"""Check that the old CLI headings remain in the book's source chapters."""

import argparse
import re
import subprocess
from pathlib import Path

DOCS = Path(__file__).resolve().parent
# The last main commit before the split. The file no longer exists at HEAD
# after the book is merged.
BASELINE = "c33f9cca49d50efb56b7872231379c291ef494b6"


def headings(markdown):
    fence = ""
    for line in markdown.splitlines():
        if fence:
            if re.fullmatch(r" {0,3}" + fence[0] + r"{" + str(len(fence)) + r",}\s*", line):
                fence = ""
        elif match := re.match(r"^ {0,3}(`{3,}|~{3,})", line):
            fence = match[1]
        elif match := re.fullmatch(r"#{2,3}[ \t]+\S.*", line):
            yield match[0].rstrip()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ref", default=BASELINE, help="Git ref containing the old docs/cli.md")
    args = parser.parse_args()
    old = subprocess.check_output(
        ["git", "show", f"{args.ref}:docs/cli.md"],
        cwd=DOCS.parent,
        encoding="utf-8",
    )
    source = DOCS / "src"
    summary = (source / "SUMMARY.md").read_text(encoding="utf-8")
    chapters = re.findall(r"\]\(([^()]+\.md)\)", summary)
    found = {
        heading
        for chapter in chapters
        if not chapter.startswith("generated/")
        for heading in headings((source / chapter).read_text(encoding="utf-8"))
    }
    expected = set(headings(old))
    if missing := expected - found:
        print("Missing CLI headings:")
        print("\n".join(sorted(missing)))
        return 1
    print(f"All {len(expected)} CLI headings are in the book")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
