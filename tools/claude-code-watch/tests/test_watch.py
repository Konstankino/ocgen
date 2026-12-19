"""The watcher: what it keeps from a changelog, how it ranks it, and that
surface.toml still describes the hooks ocgen registers."""

import contextlib
import io
import json
import re
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import watch  # noqa: E402

CHANGELOG = """\
# Changelog

## 2.1.302

- Added a `Rewound` hook event that fires after `/rewind`
- Added `attachments` to the input of `UserPromptSubmit` hooks
- Changed (breaking) managed `sandbox` settings that hold an invalid value
- Removed the `subagentStatusLine` setting: subagent rows always use the default look
- Changed plugin loading to skip unsafe paths
- Fixed a Stop hook running twice (anthropics/claude-code#117290, thanks @someone)
- Fixed a crash when a skill's frontmatter was empty
- Fixed wide tables breaking apart in plans
- [VSCode] Added a Hooks dialog
- Added mods that register a `session.start` hook
- Added dark mode
- Windows: Changed how fast command hooks start
  under Git Bash

## 2.1.301

- Improved startup time

## 2.1.300

- Added a hook that must not be reported
"""

HOOKS_DOC = """\
| Event | When it fires |
| :- | :- |
{rows}

Some text.

```json
{{
  "hook_event_name": "PreToolUse",
}}
```
"""


def surface(**changes):
    s = watch.load_surface()
    for key, value in changes.items():
        setattr(s, key, value)
    return s


def hooks_doc(events):
    return HOOKS_DOC.format(rows="\n".join(f"| `{e}` | When it does |" for e in events))


class Versions(unittest.TestCase):
    def test_parses_and_orders(self):
        self.assertEqual(watch.parse_version("v2.1.295"), (2, 1, 295))
        self.assertLess(watch.parse_version("2.1.99"), watch.parse_version("2.1.100"))
        with self.assertRaises(ValueError):
            watch.parse_version("2.1")


class Changelog(unittest.TestCase):
    def test_sections_and_wrapped_entries(self):
        releases = watch.parse_changelog(CHANGELOG)
        self.assertEqual([v for v, _ in releases], [(2, 1, 302), (2, 1, 301), (2, 1, 300)])
        self.assertEqual(len(releases[0][1]), 12)
        self.assertTrue(releases[0][1][-1].endswith("start under Git Bash"))


class Classify(unittest.TestCase):
    def setUp(self):
        self.surface = surface(reviewed=(2, 1, 300))
        self.report = watch.build_report(CHANGELOG, self.surface)
        self.by_text = {e.text.split(" (")[0]: e for e in self.report.entries}

    def tier(self, start):
        return next(e.tier for e in self.report.entries if e.text.startswith(start))

    def test_only_newer_releases(self):
        self.assertEqual(self.report.since, (2, 1, 300))
        self.assertEqual(self.report.through, (2, 1, 302))
        self.assertEqual(self.report.releases, 2)
        self.assertFalse(any("must not be reported" in e.text for e in self.report.entries))

    def test_tiers(self):
        self.assertEqual(self.tier("Changed (breaking)"), watch.BREAKING_TIER)
        self.assertEqual(self.tier("Removed the"), watch.BREAKING_TIER)
        self.assertEqual(self.tier("Added `attachments`"), watch.NAMED)
        self.assertEqual(self.tier("Added a `Rewound`"), watch.LEAD)
        self.assertEqual(self.tier("Windows: Changed"), watch.LEAD)
        self.assertEqual(self.tier("Changed plugin loading"), watch.AREA)
        self.assertEqual(self.tier("Fixed a Stop hook"), watch.NAMED_MINOR)
        self.assertEqual(self.tier("Fixed a crash"), watch.MINOR_TIER)

    def test_what_is_left_out(self):
        texts = " ".join(e.text for e in self.report.entries)
        for absent in ("[VSCode]", "mods that register", "dark mode", "wide tables", "startup time"):
            self.assertNotIn(absent, texts)

    def test_names(self):
        e = next(e for e in self.report.entries if e.text.startswith("Added `attachments`"))
        self.assertEqual(e.names, ["UserPromptSubmit"])
        self.assertEqual(e.areas, ["hooks"])

    def test_a_floor_later_than_reviewed_wins(self):
        report = watch.build_report(CHANGELOG, self.surface, floor=(2, 1, 302))
        self.assertEqual(report.entries, [])
        self.assertFalse(report.has_findings)
        report = watch.build_report(CHANGELOG, self.surface, floor=(2, 1, 1))
        self.assertEqual(report.since, (2, 1, 300))

    def test_a_changelog_without_sections_is_an_error(self):
        with self.assertRaises(ValueError):
            watch.build_report("<html>rate limited</html>", self.surface)


class Identifiers(unittest.TestCase):
    def test_a_one_word_event_needs_to_be_marked(self):
        stop = watch.identifier_pattern("Stop", event=True)
        self.assertTrue(stop.search("Fixed a `Stop` hook"))
        self.assertTrue(stop.search("Fixed a Stop hook running twice"))
        self.assertFalse(stop.search("Stop showing the banner"))
        self.assertTrue(watch.identifier_pattern("PreToolUse", event=True).search("a PreToolUse hook"))

    def test_a_lowercase_word_needs_backticks(self):
        matcher = watch.identifier_pattern("matcher", event=False)
        self.assertTrue(matcher.search("the `matcher` field"))
        self.assertFalse(matcher.search("16,384 matcher characters"))

    def test_names_match_whole(self):
        on_failure = watch.identifier_pattern("onFailure", event=False)
        self.assertTrue(on_failure.search('Added "onFailure": "block"'))
        self.assertFalse(on_failure.search("onFailureMode"))
        worktree = watch.identifier_pattern("--worktree", event=False)
        self.assertTrue(worktree.search("Changed `--worktree` with"))
        self.assertFalse(worktree.search("--worktree-dir"))


class Docs(unittest.TestCase):
    def setUp(self):
        self.surface = surface()
        self.known = self.surface.events + self.surface.unused_events

    def test_events_from_the_table_and_the_examples(self):
        doc = hooks_doc(["SessionStart", "Stop"])
        self.assertEqual(watch.doc_events(doc), ["SessionStart", "Stop", "PreToolUse"])

    def test_no_news(self):
        check = watch.check_docs(hooks_doc(self.known), self.surface)
        self.assertEqual((check.status, check.new, check.gone), ("ok", [], []))

    def test_a_new_event_and_a_dropped_one(self):
        events = [e for e in self.known if e != "TeammateIdle"] + ["Rewound"]
        check = watch.check_docs(hooks_doc(events), self.surface)
        self.assertEqual(check.new, ["Rewound"])
        self.assertEqual(check.gone, ["TeammateIdle"])

    def test_a_page_that_changed_shape_reports_nothing(self):
        check = watch.check_docs("# Hooks\n\nMoved.", self.surface)
        self.assertEqual((check.status, check.new, check.gone), ("unreadable", [], []))
        self.assertEqual(watch.check_docs(None, self.surface).status, "skipped")

    def test_a_new_event_alone_is_a_finding(self):
        s = surface(reviewed=(2, 1, 302))
        report = watch.build_report(CHANGELOG, s, hooks_doc(self.known + ["Rewound"]))
        self.assertEqual(report.entries, [])
        self.assertTrue(report.has_findings)
        self.assertIn("`Rewound`", watch.render(report, s))


class Render(unittest.TestCase):
    def setUp(self):
        self.surface = surface(reviewed=(2, 1, 300))
        self.report = watch.build_report(CHANGELOG, self.surface)
        self.body = watch.render(self.report, self.surface)

    def test_marker_round_trips(self):
        self.assertTrue(self.body.startswith("<!-- claude-code-watch through=2.1.302 -->"))
        self.assertEqual(watch.marker_version(self.body), (2, 1, 302))
        both = self.body + watch.marker((2, 1, 99))
        self.assertEqual(watch.marker_version(both), (2, 1, 302))
        self.assertIsNone(watch.marker_version("no marker"))

    def test_order_and_folds(self):
        order = [
            "## Breaking, removed, deprecated or renamed",
            "## Added or changed, naming something ocgen uses",
            "## Added or changed\n",
            "Added or changed elsewhere in ocgen's areas (1)",
            "Fixes and improvements that name something ocgen uses (1)",
            "1 more fixes and improvements",
            "## When done",
        ]
        at = [self.body.index(h) for h in order]
        self.assertEqual(at, sorted(at))
        self.assertEqual(self.body.count("<details>"), self.body.count("</details>"))
        self.assertNotIn("frontmatter was empty", self.body)
        self.assertIn("frontmatter was empty", watch.render(self.report, self.surface, everything=True))

    def test_nobody_is_mentioned_and_nothing_is_linked(self):
        self.assertNotIn("@someone", self.body)
        self.assertNotIn("claude-code#117290", self.body)
        self.assertIn("@\u200bsomeone", self.body)

    def test_title_and_summary(self):
        self.assertEqual(
            self.report.title, "Claude Code 2.1.300 → 2.1.302: changes that touch ocgen"
        )
        s = watch.summary(self.report)
        self.assertEqual((s["entries"], s["folded"], s["has_findings"]), (5, 3, True))

    def test_nothing_new(self):
        s = surface(reviewed=(2, 1, 302))
        report = watch.build_report(CHANGELOG, s)
        self.assertFalse(report.has_findings)
        self.assertIn("nothing since 2.1.302", watch.render(report, s))

    def test_a_long_report_is_cut_to_an_issue(self):
        lines = "\n".join(f"- Changed plugin loading, case {n}, {'x' * 200}" for n in range(600))
        long = f"## 2.1.400\n\n- Added a `Rewound` hook event\n{lines}\n"
        report = watch.build_report(long, self.surface)
        body = watch.render(report, self.surface)
        self.assertLessEqual(len(body), watch.BODY_LIMIT)
        self.assertIn("Cut to fit an issue", body)
        self.assertIn("`Rewound`", body)
        self.assertEqual(body.count("<details>"), body.count("</details>"))
        self.assertGreater(len(watch.render(report, self.surface, everything=True)), watch.BODY_LIMIT)


class Cli(unittest.TestCase):
    def test_report_writes_both_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            (tmp / "CHANGELOG.md").write_text(CHANGELOG, encoding="utf-8")
            (tmp / "hooks.md").write_text("", encoding="utf-8")
            # The committed file with an old baseline: its own moves on.
            committed = watch.SURFACE.read_text(encoding="utf-8")
            old = re.sub(r'(?m)^reviewed = "[^"]+"', 'reviewed = "2.1.300"', committed)
            self.assertNotEqual(old, committed)
            (tmp / "surface.toml").write_text(old, encoding="utf-8")
            code = watch.main(
                [
                    "report",
                    "--surface", str(tmp / "surface.toml"),
                    "--changelog", str(tmp / "CHANGELOG.md"),
                    "--hooks-doc", str(tmp / "hooks.md"),
                    "--floor", "2.1.301",
                    "--out", str(tmp / "report.md"),
                    "--json", str(tmp / "report.json"),
                ]
            )
            self.assertEqual(code, 0)
            summary = json.loads((tmp / "report.json").read_text(encoding="utf-8"))
            self.assertEqual((summary["since"], summary["docs"]), ("2.1.301", "skipped"))
            self.assertEqual(watch.marker_version((tmp / "report.md").read_text(encoding="utf-8")), (2, 1, 302))

    def test_marker_prints_the_newest_or_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            bodies = Path(tmp) / "closed.txt"
            bodies.write_text(watch.marker((2, 1, 310)) + "\n" + watch.marker((2, 1, 299)), encoding="utf-8")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                watch.main(["marker", str(bodies)])
            self.assertEqual(out.getvalue(), "2.1.310\n")
            bodies.write_text("", encoding="utf-8")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                watch.main(["marker", str(bodies)])
            self.assertEqual(out.getvalue(), "\n")


class SurfaceFile(unittest.TestCase):
    """surface.toml as committed, against ocgen's source."""

    def test_no_drift(self):
        self.assertEqual(watch.drift(watch.load_surface()), [])

    def test_drift_is_noticed(self):
        s = surface()
        s.events = s.events + ["PreCompact"]
        problems = watch.drift(s)
        self.assertEqual(len(problems), 2, problems)
        self.assertIn("in both", problems[0])
        self.assertIn("registers no hook for: PreCompact", problems[1])

    def test_every_area_and_name_is_usable(self):
        s = watch.load_surface()
        self.assertTrue(any(a.lead for a in s.areas))
        self.assertEqual(len({a.id for a in s.areas}), len(s.areas))
        names = [n for group in s.identifiers.values() for n in group]
        self.assertEqual(len(set(names)), len(names), "an identifier is listed twice")


if __name__ == "__main__":
    unittest.main()


class Secrets(unittest.TestCase):
    """What the triage writes is posted in a public issue: a key it read never is."""

    def test_keys_and_tokens_are_redacted(self):
        key = "sk-ant-api03-" + "a1B2_c3-" * 6
        pat = "github_pat_11ABCDEFG0" + "b" * 60
        text = f"key {key}, token ghp_{'c' * 36}, fine-grained {pat}."
        out = watch.defuse(text)
        for secret in (key, "ghp_" + "c" * 36, pat):
            self.assertNotIn(secret, out)
        self.assertEqual(out.count("[redacted]"), 3, out)
        self.assertTrue(out.startswith("key [redacted], token [redacted]"), out)

    def test_ordinary_words_stay(self):
        text = "The sk-ant prefix and ghp_ tokens are named, not quoted."
        self.assertEqual(watch.defuse(text), text)


class Workflow(unittest.TestCase):
    """The triage job as the workflow runs it."""

    text = (watch.REPO_ROOT / ".github" / "workflows" / "claude-code-watch.yml").read_text(
        encoding="utf-8"
    )

    def triage(self) -> str:
        start = self.text.index("  triage:")
        return self.text[start : self.text.index("  comment:", start)]

    def test_it_reads_only_the_checkout(self):
        job = self.triage()
        self.assertIn('--tools "Read,Glob,Grep"', job)
        self.assertIn('"blockReadsOutsideWorkingDirectories":true', job)

    def test_it_triages_the_report_the_issue_holds(self):
        job = self.triage()
        self.assertNotIn("CHANGELOG_URL", job, "fetched again, the report could differ from the issue's")
        self.assertIn("needs.watch.outputs.report", job)

    def test_the_comment_credits_no_one(self):
        comment = self.text[self.text.index("  comment:") :]
        self.assertNotIn("Written by", comment)
        self.assertNotIn("Claude", comment)
