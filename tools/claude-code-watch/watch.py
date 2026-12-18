#!/usr/bin/env python3
"""Report what a new Claude Code release changes in the parts ocgen uses.

`report` reads Claude Code's changelog (and, when given, its hooks reference)
and writes a Markdown report of the entries newer than the reviewed version
that touch anything surface.toml names. `drift` checks surface.toml against
ocgen's own source. `marker` and `defuse` are the workflow's helpers. All of
them read files only: the workflow does the fetching and talks to GitHub.

Standard library only; Python 3.11 or newer (tomllib).
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent.parent
SURFACE = HERE / "surface.toml"

# GitHub refuses an issue body over 65,536 characters.
BODY_LIMIT = 60_000
# Fewer event names than this in the hooks reference means the page changed
# shape, not that Claude Code dropped its hooks.
MIN_DOC_EVENTS = 10

Version = tuple[int, int, int]

HEADING = re.compile(r"^##\s+v?(\d+)\.(\d+)\.(\d+)\s*$")
# "[VSCode] Fixed …", "Windows: Changed …": what the entry is about, then its verb.
PREFIX = re.compile(r"^(\[[^\]]+\]|[A-Z][A-Za-z -]{1,28}:)\s+")
FIRST_WORD = re.compile(r"^\W*([A-Za-z]+)")
MINOR = {"fixed", "improved"}
REMOVALS = {"removed", "deprecated", "renamed"}
# The changelog marks a breaking change "Changed (breaking) …".
BREAKING = re.compile(r"\(breaking\b", re.IGNORECASE)

# The tiers of an entry, most pressing first. The first three open an issue.
BREAKING_TIER, NAMED, LEAD, AREA, NAMED_MINOR, MINOR_TIER = range(6)


def parse_version(text: str) -> Version:
    m = re.fullmatch(r"\s*v?(\d+)\.(\d+)\.(\d+)\s*", text)
    if not m:
        raise ValueError(f"not a version: {text!r}")
    return (int(m[1]), int(m[2]), int(m[3]))


def dotted(v: Version) -> str:
    return ".".join(str(n) for n in v)


def parse_changelog(text: str) -> list[tuple[Version, list[str]]]:
    """Each `## X.Y.Z` section with its entries, in the file's order (newest
    first). An indented line continues the entry above it."""
    releases: list[tuple[Version, list[str]]] = []
    for line in text.splitlines():
        m = HEADING.match(line)
        if m:
            releases.append(((int(m[1]), int(m[2]), int(m[3])), []))
        elif not releases:
            continue
        elif line.startswith(("- ", "* ")):
            releases[-1][1].append(line[2:].strip())
        elif line[:1] in (" ", "\t") and line.strip() and releases[-1][1]:
            releases[-1][1][-1] += " " + line.strip()
    return releases


@dataclass
class Area:
    id: str
    title: str
    patterns: list[re.Pattern[str]]
    lead: bool = False  # an addition or change here is reported up front


@dataclass
class Surface:
    reviewed: Version
    events: list[str]
    unused_events: list[str]
    identifiers: dict[str, list[str]]
    areas: list[Area]
    skip_prefixes: list[str] = field(default_factory=list)
    skip: list[re.Pattern[str]] = field(default_factory=list)
    matchers: list[tuple[str, re.Pattern[str]]] = field(default_factory=list)

    def __post_init__(self) -> None:
        names = list(self.events)
        for group in self.identifiers.values():
            names.extend(group)
        self.matchers = [(n, identifier_pattern(n, n in self.events)) for n in names]


def identifier_pattern(name: str, event: bool) -> re.Pattern[str]:
    """Matches `name` whole. A name that is also an ordinary word counts only
    where the changelog marks it as code: a one-word event (Stop, Notification)
    in backticks or before "hook"/"event", a lowercase word (matcher) in
    backticks."""
    whole = rf"(?<![\w-]){re.escape(name)}(?![\w-])"
    ticked = rf"`{re.escape(name)}`"
    if event and sum(c.isupper() for c in name) < 2:
        return re.compile(rf"{ticked}|{whole}(?=\s+(?:hooks?|events?)\b)")
    if name.isalpha() and name.islower():
        return re.compile(ticked)
    return re.compile(whole)


def load_surface(path: Path = SURFACE) -> Surface:
    with open(path, "rb") as f:
        data = tomllib.load(f)
    hooks = data["hooks"]
    return Surface(
        reviewed=parse_version(data["claude_code"]["reviewed"]),
        events=list(hooks["events"]),
        unused_events=list(hooks["unused_events"]),
        identifiers={k: list(v) for k, v in data.get("identifiers", {}).items()},
        areas=[
            Area(
                a["id"],
                a["title"],
                [re.compile(p, re.IGNORECASE) for p in a["patterns"]],
                bool(a.get("lead", False)),
            )
            for a in data.get("area", [])
        ],
        skip_prefixes=[p.lower() for p in data.get("skip", {}).get("prefixes", [])],
        skip=[re.compile(p, re.IGNORECASE) for p in data.get("skip", {}).get("patterns", [])],
    )


@dataclass
class Entry:
    version: Version
    text: str
    tier: int
    areas: list[str]  # area ids, in surface.toml's order
    names: list[str]  # identifiers of ocgen's surface the entry names

    @property
    def reportable(self) -> bool:
        """Worth opening an issue for."""
        return self.tier <= LEAD


def classify(version: Version, text: str, surface: Surface) -> Entry | None:
    """The entry, if it touches ocgen's surface; None if it doesn't."""
    body = text
    m = PREFIX.match(text)
    if m:
        if m[1].lower() in surface.skip_prefixes:
            return None
        body = text[m.end() :]
    names = [n for n, pattern in surface.matchers if pattern.search(text)]
    if not names and any(p.search(text) for p in surface.skip):
        return None
    areas = [a for a in surface.areas if any(p.search(text) for p in a.patterns)]
    if not names and not areas:
        return None
    m = FIRST_WORD.match(body)
    word = m[1].lower() if m else ""
    if word in REMOVALS or BREAKING.search(text):
        tier = BREAKING_TIER
    elif word in MINOR:
        tier = NAMED_MINOR if names else MINOR_TIER
    elif names:
        tier = NAMED
    else:
        tier = LEAD if any(a.lead for a in areas) else AREA
    return Entry(version, text, tier, [a.id for a in areas], names)


def doc_events(text: str) -> list[str]:
    """Hook event names in the hooks reference: the first column of its events
    table, and every `"hook_event_name": "…"` in its examples."""
    found: list[str] = []
    in_table = False
    for line in text.splitlines():
        if re.match(r"^\|\s*Event\s*\|", line):
            in_table = True
            continue
        if in_table:
            m = re.match(r"^\|\s*`([A-Z][A-Za-z]+)`\s*\|", line)
            if m:
                found.append(m[1])
            elif not line.startswith("|"):
                in_table = False
    found += re.findall(r'"hook_event_name"\s*:\s*"([A-Z][A-Za-z]+)"', text)
    return list(dict.fromkeys(found))


@dataclass
class DocCheck:
    status: str  # "ok", "skipped" (no page given) or "unreadable"
    new: list[str] = field(default_factory=list)  # documented, in neither list
    gone: list[str] = field(default_factory=list)  # used by ocgen, not documented


def check_docs(text: str | None, surface: Surface) -> DocCheck:
    if text is None:
        return DocCheck("skipped")
    documented = doc_events(text)
    if len(documented) < MIN_DOC_EVENTS:
        return DocCheck("unreadable")
    known = set(surface.events) | set(surface.unused_events)
    return DocCheck(
        "ok",
        new=[e for e in documented if e not in known],
        gone=[e for e in surface.events if e not in documented],
    )


# An Anthropic API key and GitHub's tokens, as they are written. The triage's
# note is posted in a public issue, and its session runs with a key in its
# environment: one it quotes by mistake is never posted.
SECRET = re.compile(
    r"\b(?:sk-ant-[A-Za-z0-9_-]{8,}|gh[opusr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})"
)


def defuse(text: str) -> str:
    """The entry as an issue can carry it: no @mention that notifies someone,
    no `#123` or `owner/repo#123` that links this issue from another, and no
    key or token."""
    text = SECRET.sub("[redacted]", text)
    text = re.sub(r"@(?=\w)", "@\u200b", text)
    return re.sub(r"#(?=\d)", "#\u200b", text)


@dataclass
class Report:
    since: Version
    through: Version
    releases: int
    entries: list[Entry]
    docs: DocCheck

    @property
    def reportable(self) -> list[Entry]:
        return [e for e in self.entries if e.reportable]

    @property
    def has_findings(self) -> bool:
        return bool(self.reportable or self.docs.new or self.docs.gone)

    @property
    def title(self) -> str:
        return (
            f"Claude Code {dotted(self.since)} → {dotted(self.through)}: "
            "changes that touch ocgen"
        )


def build_report(
    changelog: str,
    surface: Surface,
    hooks_doc: str | None = None,
    floor: Version | None = None,
) -> Report:
    """`floor` is a baseline from elsewhere (the last closed watch issue): the
    report starts after the later of it and surface.toml's `reviewed`."""
    since = max(surface.reviewed, floor) if floor else surface.reviewed
    releases = parse_changelog(changelog)
    if not releases:
        raise ValueError("no `## X.Y.Z` sections in the changelog")
    newer = [(v, lines) for v, lines in releases if v > since]
    entries = [
        e
        for v, lines in newer
        for line in lines
        if (e := classify(v, line, surface)) is not None
    ]
    through = max((v for v, _ in releases), default=since)
    return Report(since, max(through, since), len(newer), entries, check_docs(hooks_doc, surface))


def marker(through: Version) -> str:
    return f"<!-- claude-code-watch through={dotted(through)} -->"


def marker_version(text: str) -> Version | None:
    """The newest version a watch issue's body says it covers."""
    found = re.findall(r"<!-- claude-code-watch through=(\d+\.\d+\.\d+) -->", text)
    return max(map(parse_version, found)) if found else None


def entry_line(e: Entry) -> str:
    names = ", ".join(f"`{n}`" for n in e.names)
    tail = f" — names {names}" if names else ""
    return f"- **{dotted(e.version)}** {defuse(e.text)}{tail}"


def render(report: Report, surface: Surface, everything: bool = False) -> str:
    out = [marker(report.through), ""]
    if not report.has_findings:
        out.append(
            f"Claude Code is at {dotted(report.through)}; nothing since "
            f"{dotted(report.since)} touches what ocgen uses."
        )
        return "\n".join(out) + "\n"

    reportable = report.reportable
    out += [
        f"Claude Code went from **{dotted(report.since)}**, the last version ocgen was "
        f"checked against, to **{dotted(report.through)}** ({report.releases} releases). "
        f"{len(reportable)} changelog entries touch what ocgen generates or reads.",
        "",
        "Opened by `.github/workflows/claude-code-watch.yml` from Claude Code's "
        "[changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md) "
        "and [hooks reference](https://code.claude.com/docs/en/hooks). The entries are "
        "Anthropic's words, matched by `tools/claude-code-watch/surface.toml`: read "
        "them as a reading list, not as a list of defects.",
        "",
    ]

    docs = report.docs
    if docs.new or docs.gone:
        out.append("## Hook events")
        out.append("")
        if docs.gone:
            names = ", ".join(f"`{e}`" for e in docs.gone)
            out.append(f"- **ocgen registers a hook for, and the reference no longer lists:** {names}")
        if docs.new:
            names = ", ".join(f"`{e}`" for e in docs.new)
            out.append(f"- New in the reference, in neither list of `surface.toml`: {names}")
        out.append("")
    elif docs.status == "unreadable":
        out += ["> The hooks reference could not be read for event names: its layout may have changed (`doc_events` in `watch.py`).", ""]

    def section(title: str, entries: list[Entry]) -> None:
        if not entries:
            return
        out.append(f"### {title}")
        out.append("")
        out.extend(entry_line(e) for e in entries)
        out.append("")

    def by_area(entries: list[Entry]) -> None:
        seen: set[int] = set()
        for area in surface.areas:
            mine = [e for e in entries if area.id in e.areas and id(e) not in seen]
            seen.update(id(e) for e in mine)
            section(area.title, mine)
        section("Named in passing", [e for e in entries if id(e) not in seen])

    def tier(n: int) -> list[Entry]:
        return [e for e in report.entries if e.tier == n]

    def fold(summary: str, write) -> None:
        out.extend(["<details>", f"<summary>{summary}</summary>", ""])
        write()
        out.extend(["</details>", ""])

    if tier(BREAKING_TIER):
        out += ["## Breaking, removed, deprecated or renamed", ""]
        out.extend(entry_line(e) for e in tier(BREAKING_TIER))
        out.append("")
    if tier(NAMED):
        out += ["## Added or changed, naming something ocgen uses", ""]
        out.extend(entry_line(e) for e in tier(NAMED))
        out.append("")
    if tier(LEAD):
        out += ["## Added or changed", ""]
        by_area(tier(LEAD))
    if tier(AREA):
        fold(
            f"Added or changed elsewhere in ocgen's areas ({len(tier(AREA))})",
            lambda: by_area(tier(AREA)),
        )
    if tier(NAMED_MINOR):
        fold(
            f"Fixes and improvements that name something ocgen uses ({len(tier(NAMED_MINOR))})",
            lambda: out.extend([*(entry_line(e) for e in tier(NAMED_MINOR)), ""]),
        )
    if tier(MINOR_TIER) and everything:
        fold(
            f"Other fixes and improvements in the same areas ({len(tier(MINOR_TIER))})",
            lambda: by_area(tier(MINOR_TIER)),
        )
    elif tier(MINOR_TIER):
        out += [
            f"{len(tier(MINOR_TIER))} more fixes and improvements in the same areas are "
            "left out: `watch.py report --all` lists them.",
            "",
        ]

    out += [
        "## When done",
        "",
        "- [ ] Each entry above is handled in ocgen, or needs nothing",
        "- [ ] New hook events are in `events` or `unused_events` in `tools/claude-code-watch/surface.toml`",
        f"- [ ] `reviewed` in `surface.toml` is `{dotted(report.through)}`",
        "",
        "Closing this issue also moves the baseline: the next report starts after "
        f"{dotted(report.through)}.",
    ]
    body = "\n".join(out) + "\n"
    if len(body) > BODY_LIMIT and not everything:
        note = (
            "\n\n> Cut to fit an issue. The whole report: "
            "`python3 tools/claude-code-watch/watch.py report --all --changelog CHANGELOG.md`\n"
        )
        cut = body.rfind("\n", 0, BODY_LIMIT - len(note))
        body = body[:cut]
        if body.count("<details>") > body.count("</details>"):
            body += "\n\n</details>"
        body += note
    return body


def summary(report: Report) -> dict[str, object]:
    return {
        "since": dotted(report.since),
        "through": dotted(report.through),
        "releases": report.releases,
        "has_findings": report.has_findings,
        "entries": len(report.reportable),
        "folded": len(report.entries) - len(report.reportable),
        "new_events": report.docs.new,
        "gone_events": report.docs.gone,
        "docs": report.docs.status,
        "title": report.title,
    }


def registered_events(render_rs: str, names: list[str]) -> list[str]:
    """Which of `names` src/render.rs names as a string literal."""
    return [n for n in names if re.search(rf'"{re.escape(n)}"', render_rs)]


def drift(surface: Surface, root: Path = REPO_ROOT) -> list[str]:
    """What surface.toml says about hook events that ocgen's source doesn't."""
    problems = []
    both = sorted(set(surface.events) & set(surface.unused_events))
    if both:
        problems.append(f"in both `events` and `unused_events`: {', '.join(both)}")
    render_rs = (root / "src" / "render.rs").read_text(encoding="utf-8")
    found = registered_events(render_rs, surface.events + surface.unused_events)
    missing = [e for e in surface.events if e not in found]
    if missing:
        problems.append(
            f"in `events`, but src/render.rs registers no hook for: {', '.join(missing)}"
        )
    extra = [e for e in surface.unused_events if e in found]
    if extra:
        problems.append(
            f"in `unused_events`, but src/render.rs names: {', '.join(extra)}"
        )
    return problems


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="cmd", required=True)

    rep = sub.add_parser("report", help="write the report for releases after the baseline")
    rep.add_argument("--changelog", required=True, type=Path, help="Claude Code's CHANGELOG.md")
    rep.add_argument("--hooks-doc", type=Path, help="the hooks reference, as Markdown")
    rep.add_argument("--surface", type=Path, default=SURFACE)
    rep.add_argument("--floor", help="a later baseline than surface.toml's (X.Y.Z)")
    rep.add_argument("--all", action="store_true", help="list the minor fixes too, and don't cut to an issue's size")
    rep.add_argument("--out", type=Path, help="where to write the Markdown (default: stdout)")
    rep.add_argument("--json", type=Path, help="where to write the summary as JSON")

    dr = sub.add_parser("drift", help="check surface.toml against ocgen's source")
    dr.add_argument("--surface", type=Path, default=SURFACE)
    dr.add_argument("--root", type=Path, default=REPO_ROOT)

    mk = sub.add_parser("marker", help="print the newest version the given issue bodies cover")
    mk.add_argument("file", type=Path, help="issue bodies, concatenated")

    sub.add_parser("defuse", help="copy stdin to stdout with @mentions and #references made inert")

    args = parser.parse_args(argv)

    if args.cmd == "defuse":
        sys.stdout.write(defuse(sys.stdin.read()))
        return 0
    if args.cmd == "marker":
        v = marker_version(args.file.read_text(encoding="utf-8"))
        print(dotted(v) if v else "")
        return 0

    surface = load_surface(args.surface)
    if args.cmd == "drift":
        problems = drift(surface, args.root)
        for p in problems:
            print(f"surface.toml: {p}", file=sys.stderr)
        return 1 if problems else 0

    hooks_doc = None
    if args.hooks_doc and args.hooks_doc.is_file() and args.hooks_doc.stat().st_size:
        hooks_doc = args.hooks_doc.read_text(encoding="utf-8")
    report = build_report(
        args.changelog.read_text(encoding="utf-8"),
        surface,
        hooks_doc,
        parse_version(args.floor) if args.floor else None,
    )
    body = render(report, surface, everything=args.all)
    if args.out:
        args.out.write_text(body, encoding="utf-8")
    else:
        sys.stdout.write(body)
    if args.json:
        args.json.write_text(json.dumps(summary(report), indent=2) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
