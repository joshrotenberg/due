#!/usr/bin/env python3
"""Build the book's reference pages from an all-feature Due executable."""

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

SRC = Path(__file__).resolve().parent / "src"
GENERATED = SRC / "generated"
HIDDEN_SUBCOMMANDS = {("recall",): ("hook",)}


class Due:
    def __init__(self, binary, home):
        self.binary = binary
        self.home = home

    def run(self, *args):
        # Equivalent to env -i with only a scratch HOME and a system PATH.
        return subprocess.run(
            [self.binary, *args],
            cwd=self.home,
            env={"HOME": self.home, "PATH": os.defpath},
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            check=True,
        ).stdout

    def help(self, command):
        if command and command[-1] == "help":
            # Clap's help subcommand uses "help help" instead of "--help".
            return self.run(*command, "help").decode()
        return self.run(*command, "--help").decode()


def subcommands(command, output):
    _, marker, body = output.partition("\nCommands:\n")
    commands = []
    if marker:
        listing = body.split("\n\n", 1)[0]
        commands.extend(re.findall(r"^  ([a-z][a-z0-9-]*)(?: +|$)", listing, re.M))
    return list(dict.fromkeys([*commands, *HIDDEN_SUBCOMMANDS.get(command, ())]))


def help_section(command, output, level):
    title = " ".join(("due", *command))
    return f"{'#' * level} `{title}`\n\n```text\n{output.rstrip()}\n```\n"


def help_sections(due, command, output, level):
    yield help_section(command, output, level)
    for name in subcommands(command, output):
        nested = (*command, name)
        yield from help_sections(due, nested, due.help(nested), level + 1)


def generated_pages(due):
    root_help = due.help(())
    pages = {"help/due.md": help_section((), root_help, 1).encode()}
    for name in subcommands((), root_help):
        command = (name,)
        output = due.help(command)
        if name == "help":
            pages["help/due.md"] += b"\n" + help_section(command, output, 2).encode()
        else:
            sections = help_sections(due, command, output, 1)
            pages[f"help/{name}.md"] = "\n".join(sections).encode()

    catalog = json.loads(due.run("skills", "list", "--all", "--output", "json"))
    for skill in catalog["skills"]:
        name = skill["name"]
        # Keep the published URL for the former singular session guide.
        page = "session" if name == "sessions" else name
        pages[f"guides/{page}.md"] = due.run("skills", "show", name)

    _, marker, values = due.help(("schema",)).partition("Possible values:\n")
    if not marker:
        raise ValueError("due schema --help has no contract list")
    listing = values.split("\n\n", 1)[0]
    for name in re.findall(r"^ +- ([a-z][a-z0-9-]*):", listing, re.M):
        schema = due.run("schema", name)
        json.loads(schema)
        pages[f"schemas/{name}.json"] = schema
        pages[f"schemas/{name}.md"] = (
            f"# `due schema {name}`\n\n"
            f"[Download JSON Schema]({name}.json)\n\n"
            f"```json\n{{{{#include {name}.json}}}}\n```\n"
        ).encode()
    return pages


def check_summary(pages):
    summary = (SRC / "SUMMARY.md").read_text(encoding="utf-8")
    listed = set(re.findall(r"\]\(generated/([^()]+\.md)\)", summary))
    emitted = {name for name in pages if name.endswith(".md")}
    if missing := listed - emitted:
        print("Listed in SUMMARY.md but missing from the binary:")
        for name in sorted(missing):
            print(f"  {name}")
    if unlisted := emitted - listed:
        print("Generated pages missing from SUMMARY.md:")
        for name in sorted(unlisted):
            print(f"  {name}")
    return not (missing or unlisted)


def render_guides():
    """Display the YAML headers as metadata while keeping the source verbatim."""
    if sys.argv[2:3] == ["supports"]:
        return 0 if sys.argv[3:] == ["html"] else 1

    def format_chapters(items):
        for item in items:
            if not isinstance(item, dict) or "Chapter" not in item:
                continue
            chapter = item["Chapter"]
            format_chapters(chapter["sub_items"])
            if not (chapter["source_path"] or "").startswith("generated/guides/"):
                continue
            content = chapter["content"]
            if content.startswith("---\n"):
                metadata, end, body = content[4:].partition("\n---\n")
                if end:
                    chapter["content"] = (
                        "<details>\n<summary>Skill metadata</summary>\n\n"
                        f"```yaml\n{metadata}\n```\n\n</details>\n\n{body}"
                    )

    _, book = json.load(sys.stdin)
    format_chapters(book["items"])
    json.dump(book, sys.stdout)
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="path to due built with --features pilot,rpc")
    args = parser.parse_args()

    with tempfile.TemporaryDirectory(prefix="due-book-") as home:
        pages = generated_pages(Due(args.binary.resolve(strict=True), home))
    if not check_summary(pages):
        return 1

    for name, data in pages.items():
        path = GENERATED / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    for path in GENERATED.glob("*/*"):
        if path.is_file() and path.relative_to(GENERATED).as_posix() not in pages:
            path.unlink()
    print(f"Generated {len(pages)} files in {GENERATED.relative_to(SRC.parent.parent)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(render_guides() if sys.argv[1:2] == ["--render-guides"] else main())
