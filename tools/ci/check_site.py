#!/usr/bin/env python3
"""Claims / links / hygiene gate for the GitHub Pages site (docs/site).

NexusAI OS is pre-production and not certified or cleared (docs/
PRODUCTION_READINESS.md), so the public site must never overclaim.  Rules
(spec 2026-10-31-github-pages-open-source-design.md, anti-goals + WP4):

  a. no affirmative production-ready / certified / HIPAA- or FDA-compliant /
     clinically-validated claims (a preceding "not"/"no"/"never" in the same
     sentence negates them);
  b. medical.html states the narrow protocol surface (read-only, receive-and-ACK,
     C-ECHO);
  c. every page's <footer> names Okyaz Eminaga and GPL-2.0;
  d. no external resource loads (src=, stylesheet href, CSS url()) — anchors
     to other sites are fine;
  e. repo links use REPO_BASE and must exist locally; relative links must exist;
  f. every page declares a viewport (phone-width layout).

Change REPO_BASE here if the repository moves.  ISO 27001 A.5.34 / FDA
labeling-claims discipline.
"""
from __future__ import annotations

import re
import sys
from html.parser import HTMLParser
from pathlib import Path

REPO_BASE = "https://github.com/oeminaga/nexusai-os/blob/main/"
REPO_TREE = "https://github.com/oeminaga/nexusai-os/tree/main/"

CLAIMS = re.compile(
    r"production[- ]ready|\bcertified\b|HIPAA[- ]compliant|HIPAA compliance|compliant with HIPAA"
    r"|FDA[- ](?:approved|cleared|compliant|ready)|(?:cleared|approved) by (?:the )?FDA"
    r"|510\(k\)[- ]cleared|clinically[- ]validated",
    re.IGNORECASE,
)
# A claim is negated only by a negation word IMMEDIATELY before it (optionally
# through a few filler words): "is not yet production-ready", "has not been
# certified".  "not only certified", "with no X, it is certified" do not count
# (final review 2026-10-31).
NEGATION_BEFORE = re.compile(
    r"\b(?:not|never|no|isn't|aren't|hasn't|haven't)\s+(?:(?:yet|been|currently|a|an|be|is|are|fully)\s+)*$",
    re.IGNORECASE,
)
BLOCK_TAGS = {"p", "h1", "h2", "h3", "h4", "h5", "h6", "li", "ul", "ol", "td", "th", "tr", "table", "div",
              "section", "header", "footer", "main", "nav", "br", "pre", "blockquote", "title", "figure"}
CLAIM_ATTRS = ("alt", "title", "aria-label", "aria-description", "placeholder")
# Generator slips that print code instead of a link or value (final polish 2026-10-31).
LEAK = re.compile(r"\" \+ |\{(?:row|tag|card|L|LL)\(")
# Limits the medical page must keep stating.  "receive-and-ACK" left this
# list on 2026-12-12 when the MLLP listener gained ADT/order/result
# processing; the limits that replaced it are named instead.
MEDICAL_REQUIRED = (
    "read-only",
    "C-ECHO",
    "Nothing is forwarded to other systems",
    "never raise an alarm",
    "not a conformance claim",
)


class _Page(HTMLParser):
    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.text: list[str] = []
        self.footer: list[str] = []
        self.hrefs: list[str] = []
        self.loads: list[str] = []
        self.viewport = False
        self._skip = 0
        self._in_footer = 0

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        a = {k: (v or "") for k, v in attrs}
        if tag in BLOCK_TAGS:
            self._emit("\n")
        if tag in ("script", "style"):
            self._skip += 1
        if tag == "meta" and a.get("name", "").lower() in ("description", "keywords", "twitter:description") or (
            tag == "meta" and a.get("property", "").lower().startswith("og:")
        ):
            self._emit("\n" + a.get("content", "") + "\n")
        for key in CLAIM_ATTRS:
            if a.get(key):
                self._emit("\n" + a[key] + "\n")
        if tag == "footer":
            self._in_footer += 1
        if tag == "meta" and a.get("name") == "viewport":
            self.viewport = True
        if tag == "a" and "href" in a:
            self.hrefs.append(a["href"])
        for key in ("src", "srcset", "poster", "data"):
            if key in a:
                self.loads.append(a[key])
        if tag == "link" and "href" in a:
            self.loads.append(a["href"])

    def _emit(self, text: str) -> None:
        self.text.append(text)
        if self._in_footer:
            self.footer.append(text)

    def handle_endtag(self, tag: str) -> None:
        if tag in BLOCK_TAGS:
            self._emit("\n")
        if tag in ("script", "style") and self._skip:
            self._skip -= 1
        if tag == "footer" and self._in_footer:
            self._in_footer -= 1

    def handle_data(self, data: str) -> None:
        if self._skip:
            return
        self._emit(data)


def _is_external(url: str) -> bool:
    return bool(re.match(r"(?:https?:)?//", url.strip(), re.IGNORECASE))


def _normalize(text: str) -> str:
    text = re.sub("[\u2010-\u2015\u2212\u00ad]", "-", text).replace("\u00a0", " ")
    return re.sub(r"[ \t\r\f]+", " ", text)


def _claim_errors(name: str, text: str) -> list[str]:
    errs = []
    for m in CLAIMS.finditer(text):
        sentence_start = max(text.rfind(c, 0, m.start()) for c in ".!?:;\n") + 1
        if NEGATION_BEFORE.search(text[sentence_start : m.start()]):
            continue
        errs.append(f"{name}: affirmative claim not allowed: '{m.group(0)}'")
    return errs


def check(site: Path, repo: Path) -> list[str]:
    errs: list[str] = []
    site_root = site.resolve()
    for html in sorted(site.rglob("*.html")):
        name = html.relative_to(site).as_posix()
        p = _Page()
        p.feed(html.read_text(encoding="utf-8"))
        text = _normalize("".join(p.text))
        errs += _claim_errors(name, text)
        if LEAK.search(text):
            errs.append(f"{name}: template code leaked into page text")
        if name == "medical.html":
            flat = re.sub(r"\s+", " ", text)
            errs += [f"{name}: must state protocol limit '{s}'" for s in MEDICAL_REQUIRED if s not in flat]
        footer = _normalize("".join(p.footer))
        if "Okyaz Eminaga" not in footer or "GPL-2.0" not in footer:
            errs.append(f"{name}: footer must name Okyaz Eminaga and GPL-2.0")
        if not p.viewport:
            errs.append(f"{name}: missing viewport meta")
        errs += [f"{name}: external resource load: {u}" for u in p.loads if _is_external(u)]
        for u in p.loads:
            if _is_external(u) or u.startswith("data:") or not u.strip():
                continue
            rel = u.split("#")[0].split("?")[0]
            if rel and not (html.parent / rel).exists():
                errs.append(f"{name}: local resource missing: {rel}")
        for href in p.hrefs:
            if href.startswith((REPO_BASE, REPO_TREE)):
                is_tree = href.startswith(REPO_TREE)
                base = REPO_TREE if is_tree else REPO_BASE
                rel = href[len(base) :].split("#")[0].split("?")[0].rstrip("/")
                if rel and not (repo / rel).exists():
                    errs.append(f"{name}: repo link target missing: {rel}")
                elif rel and (repo / rel).is_dir() != is_tree:
                    want = "tree" if (repo / rel).is_dir() else "blob"
                    errs.append(f"{name}: repo link uses the wrong form, want /{want}/main/: {rel}")
            elif _is_external(href) or href.startswith(("#", "mailto:")):
                continue
            else:
                rel = href.split("#")[0].split("?")[0]
                if not rel:
                    continue
                target = (html.parent / rel).resolve()
                if site_root not in (target, *target.parents):
                    errs.append(f"{name}: relative link escapes the site (404 on Pages): {rel}")
                elif not target.exists():
                    errs.append(f"{name}: relative link target missing: {rel}")
    for css in sorted(site.glob("*.css")):
        for url in re.findall(r"url\(\s*['\"]?([^)'\"]+)", css.read_text(encoding="utf-8")):
            if _is_external(url):
                errs.append(f"{css.name}: external resource load: {url}")
    return errs


def main() -> int:
    repo = Path(__file__).resolve().parents[2]
    errs = check(repo / "docs" / "site", repo)
    for e in errs:
        print(e, file=sys.stderr)
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main())
