# claude-code-watch

Tells ocgen's maintainers when a Claude Code release touches something ocgen generates or reads.

Claude Code ships almost daily, and a release's changelog runs to a hundred entries. ocgen depends on a slice of it: seventeen hook events and what they send, the keys of `settings.json`, the frontmatter of agents and skills, the review standard and workflow it writes, a few commands and environment variables. `surface.toml` names that slice. The watcher reads each new release against it and keeps one issue, labelled `claude-code-watch`, with what is worth reading.

It is a reading list, not a verdict: it matches words, and only a person (or the optional triage, below) can say whether ocgen has to change. Nothing in the Cargo build uses it.

Needs Python 3.11 or newer (standard library only).

## What runs

`.github/workflows/claude-code-watch.yml`, once a day and by hand from the Actions tab:

1. `check` runs the tests and `watch.py drift`. It also runs on a pull request that touches this folder, the workflow or `src/render.rs`.
2. `watch` downloads Claude Code's `CHANGELOG.md` and hooks reference, writes the report, and opens the issue, or rewrites the open one when the report changed. A run with nothing new changes nothing. A run by hand with `dry_run` only writes the report to the run's summary.
3. `triage` and `comment` are off by default: see [Triage](#triage).

## What the report holds

It covers the releases after the baseline, which is the later of `reviewed` in `surface.toml` and the newest version a closed watch issue covered. In this order:

1. **Hook events**: an event in the hooks reference that is in neither `events` nor `unused_events`, and an event ocgen registers that the reference no longer lists.
2. **Breaking, removed, deprecated or renamed**, in any of ocgen's areas.
3. **Added or changed, naming something ocgen uses**: an event, a key, a variable or a command from `[identifiers]`.
4. **Added or changed** in an area marked `lead` (hooks).
5. Folded: additions and changes in the other areas, then fixes that name something ocgen uses.

Other fixes in those areas are counted and left out. An issue opens when 1 to 4 hold anything.

Entries about products ocgen doesn't generate for (the VS Code extension, cloud sessions, the self-hosted runner, mods) are skipped: `[skip]` in `surface.toml`.

The entries are quoted from the changelog with their `@mentions` and `#references` made inert, so the issue notifies nobody and links itself from no other repository.

## Handling a watch issue

1. Read the entries; change ocgen where one requires it.
2. Put each new hook event in `events` (ocgen now registers it) or `unused_events` (seen, not used). `watch.py drift` fails if `events` and `src/render.rs` disagree.
3. Set `reviewed` in `surface.toml` to the version the issue covers, and close the issue.

Closing the issue is enough to move the baseline; `reviewed` keeps it in the repository, where a fork or a deleted issue can't lose it.

While the issue is open it is rewritten as releases arrive, with a comment each time it covers a newer version; ticked boxes are cleared then.

## Keeping surface.toml true

When ocgen starts or stops using something of Claude Code's (a hook event, a settings key, a frontmatter field), change `surface.toml` in the same pull request. The hook events are checked against `src/render.rs`; the rest is not, and is only as good as its last edit.

To report more or less: mark an area `lead = true` to bring its additions and changes above the fold, add a name to `[identifiers]`, or add a product to `[skip]`.

## Running it yourself

```sh
python3 -m unittest discover -s tools/claude-code-watch/tests
python3 tools/claude-code-watch/watch.py drift

curl -fsSLO https://raw.githubusercontent.com/anthropics/claude-code/main/CHANGELOG.md
curl -fsSL -o hooks.md https://code.claude.com/docs/en/hooks.md
python3 tools/claude-code-watch/watch.py report --changelog CHANGELOG.md --hooks-doc hooks.md
```

`--floor 2.1.340` starts after a later version than `reviewed`; `--all` lists the minor fixes too and doesn't cut the report to an issue's size.

## Triage

With the repository variable `CLAUDE_CODE_WATCH_TRIAGE` set to `true` and the secret `ANTHROPIC_API_KEY` (or `CLAUDE_CODE_OAUTH_TOKEN`, from `claude setup-token`), each new or rewritten report is also given to Claude Code, which reads ocgen's source and comments on the issue: which entries need a change and where, what is worth adopting, what it could not decide. `triage-prompt.md` is its brief. `CLAUDE_CODE_WATCH_MODEL` picks the model; a run stops at $3 or 60 turns.

The report quotes another project's text, so the session that reads it is kept from acting on it: it has the Read, Glob and Grep tools and no others, its job has a read-only token, and a separate job posts what it wrote. Its reads stay in the checkout (`permissions.blockReadsOutsideWorkingDirectories`): the key is in its environment, and what it writes goes into a public issue, where a key or GitHub token it quotes all the same is redacted (`defuse`). It triages the report the issue holds, passed on from the `watch` job, not one built again after the changelog may have moved. The newest Claude Code is installed for each run, unpinned.
