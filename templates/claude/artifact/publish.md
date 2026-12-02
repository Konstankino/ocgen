# Publishing as a private Artifact

What you draft for other people also goes out as a private Claude Artifact: a page that looks the
way the organisation's design system says, with diagrams that draw themselves in. The Markdown file
stays what GitHub gets, and the local editor stays for when nothing may be published. /proposal
follows When not to publish, Check before every publish, Styling, Diagrams and Never; its own steps
fill and republish its page. The other skills follow all of it.

## Contents
- When not to publish
- Check before every publish
- Styling
- Diagrams
- The drafts' page
- First publish
- Before every later write: pull, merge, republish
- Never

## When not to publish
- **No `Artifact` tool** in this session (load it with ToolSearch if it is listed as deferred):
  publish nothing and skip the rest of this file. Say so once, and say that the word `draft` sent
  on its own opens an issue or pull request draft in ocgen's local editor, and the word `brief` a
  brief; for /proposal, give the path of its page.
- **Confidential:** if I called the material confidential or sensitive, ask before the first
  publish and publish nothing until I say yes, since the calls below reach the Artifact service. A
  no holds for the session: the local editor instead.

## Check before every publish
Read what goes out, the page's text and every diagram. Take out keys, tokens, passwords, account IDs
or IP addresses, and any logo or brand styling of a real company. A security finding (a way in, an
exposed secret, a weakness not yet fixed) goes out only after I say so, each time a new one would.

## Styling
The look is the organisation's, never ocgen's and never yours. Before the first publish in a
session, call the `Artifact` tool with `action: "quickstart"` and `intent: "other"`; its page rules
win where they differ from the page template.
- **A design system:** if the quickstart names the organisation's default design system, read it and
  set the page's role tokens from it. They sit between `/* tokens: begin */` and
  `/* tokens: end */`: `--bg`, `--panel`, `--ink`, `--muted`, `--rule`, `--accent`, `--accent-soft`,
  `--ext`, `--warn`, `--code`, `--sans`, `--mono`. Set each in `:root` for light, in both dark blocks
  for dark, and in the print block for paper, with the design system's value for that role; a role
  it has no value for keeps its stand-in. Load its fonts the way it says.
- **No design system:** follow Claude's own defaults for an Artifact page, as the quickstart gives
  them, and set the tokens from them the same way; where they give no value, the stand-ins stay.
  The stand-ins are the reader's own system colours and fonts, so the page still has no look of
  its own.

Change nothing outside the token block: the rest is structure and the diagram classes. Bring
nothing of your own: never a colour, a typeface, a logo or a brand that the design system doesn't
give.

## Diagrams
Diagrams go only in the Artifact. The Markdown stays text, because GitHub can't play them. Draw one
only when it shows a flow, a structure or an order that the text would need a paragraph to tell, by
`${CLAUDE_SKILL_DIR}/diagrams.md`, and only after the text is settled. A draft's diagrams go in
`<base>/<name>/diagrams/` (the base is below); /proposal keeps its own `diagrams/`. Put each in the
page in a `<figure>`: its caption is the question it answers, the SVG goes in `<div class="diagram">`
as it is, and its legend lists only the marks it uses.

## The drafts' page
The base folder is `.claude/intent/drafts/.artifact/` for an issue or pull request draft and
`.claude/briefs/.artifact/` for a brief; `<name>` is the draft's or brief's file name without `.md`.
Both folders are git-ignored with their parent, and no list or check of ocgen reads them.

Copy `${CLAUDE_SKILL_DIR}/draft.html` to `<base>/<name>.html` and fill it:
- the `<title>`: a name of 2 to 4 words for what the draft is about, never "Draft: …";
- the kicker: `Issue draft`, `Pull request draft` or `Brief`;
- the state, `<script type="application/json" id="draft-state">`: `{"markdown": …, "breaks": …}`,
  the draft's whole Markdown except its `<!-- Artifact: <url> -->` line, as JSON, with each `<`
  written as `<`; `breaks` is `true` for an issue or pull request draft, as GitHub shows it, and
  `false` for a brief;
- the diagrams section: its figures, or remove the section when there are none.

Change nothing else in the page: its script renders the Markdown, lets people edit it, and saves the
page again when they do.

## First publish
1. Run the check above, then publish `<base>/<name>.html` with no `url`, with
   `capabilities: {artifact: {}}`, `icon: "document"` and a one-sentence `description`: what the
   draft asks for. People who can edit the Artifact then edit the draft in place, and the page saves
   itself as a new version. Where the capability is off (the organisation doesn't offer it, or a
   viewer can't edit), the page is read-only by itself: say so the first time, and that edits then
   go through the Markdown file or the local editor.
2. Write the link into the draft as `<!-- Artifact: <url> -->`, as its last line: GitHub doesn't
   show an HTML comment, and the first lines stay for the draft's `<!-- Issue: … -->` and
   `<!-- Status: … -->` lines.
3. Copy the Markdown you published (without that line) to `<base>/<name>.md`, such as
   `.claude/intent/drafts/.artifact/<name>.md`: the merge base.

## Before every later write: pull, merge, republish
Before you change the draft's Markdown again, and before you give me a `gh` command that files it:
1. Read the Artifact with `action: "read"` and the `url` from its `<!-- Artifact: <url> -->` line.
   Take the Markdown from its `draft-state`.
2. Unchanged from the base: go on. Otherwise, merge three-way, line by line, the base, the
   Artifact's Markdown and the file's (each without the `<!-- Artifact: … -->` line): a change on one
   side only is taken; the same change on both sides is taken once; different changes to the same
   line are a conflict: show me both and ask me which to keep, and wait.
3. Write the merged text into the file with Write or Edit, never a shell command, so ocgen's checks
   run on it (approvers, tone, wrapped lines), and fix what they flag.
4. Make your own change, fill the page's state again, and publish it with the same `url`, leaving
   `capabilities` out so the page keeps them. Then copy what you published to the base.

A refused publish hands you the live version: that is a pull, so merge it the same way and publish
again. Never pass `force`.

## Never
Never share, pin or delete the Artifact, and never send its link anywhere: it is private, and I
share it. Never put the Artifact's text on GitHub yourself: the `gh` commands stay mine.
