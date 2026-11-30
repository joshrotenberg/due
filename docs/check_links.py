#!/usr/bin/env python3
"""Check local URLs and anchors in the built mdbook without fetching URLs."""

import argparse
import tomllib
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urlsplit

DOCS = Path(__file__).resolve().parent


class Page(HTMLParser):
    def __init__(self, text):
        super().__init__()
        self.anchors = set()
        self.links = []
        self.feed(text)
        self.close()

    def handle_starttag(self, tag, attrs):
        for key, value in attrs:
            if value is None:
                continue
            if key == "id" or (tag == "a" and key == "name"):
                self.anchors.add(value)
            if key in {"href", "src"}:
                self.links.append(value)


def check(book, site_url):
    pages = {
        path: Page(path.read_text(encoding="utf-8"))
        for path in sorted(book.rglob("*.html"))
    }
    problems = []
    for source, page in pages.items():
        for link in page.links:
            url = urlsplit(link)
            if url.scheme or url.netloc:
                continue
            path = unquote(url.path)
            if path.startswith("/"):
                if not path.startswith(site_url):
                    problems.append(f"{source.relative_to(book)}: link outside site {link}")
                    continue
                target = book / path.removeprefix(site_url)
            else:
                target = source.parent / path if path else source
            target = target.resolve()
            if target.is_dir():
                target /= "index.html"
            if not target.is_relative_to(book) or not target.is_file():
                problems.append(f"{source.relative_to(book)}: missing target {link}")
            elif url.fragment and target in pages:
                if unquote(url.fragment) not in pages[target].anchors:
                    problems.append(f"{source.relative_to(book)}: missing anchor {link}")
    return len(pages), problems


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("book", nargs="?", default=DOCS / "book", type=Path)
    book = parser.parse_args().book.resolve()
    if not (book / "index.html").is_file():
        parser.error(f"{book} is not a built book; run mdbook build docs first")
    config = tomllib.loads((DOCS / "book.toml").read_text(encoding="utf-8"))
    count, problems = check(book, config["output"]["html"]["site-url"])
    if problems:
        print("\n".join(problems))
        return 1
    print(f"Links OK in {count} HTML files")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
