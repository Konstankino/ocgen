//! Drafts as private Claude Artifacts. /intent, /review-intent, /deliver,
//! /brief and /proposal publish what they draft as a private Artifact, styled by
//! the organisation's design system rather than by ocgen. The pages hold only
//! structure, semantic classes and role tokens whose stand-in values are the
//! reader's own system colours. Diagrams draw themselves in, never under reduced
//! motion or in print. The drafts' page can be edited in place, and the skill
//! pulls those edits into its Markdown before every write. The `.md` file stays
//! what is filed on GitHub, and the local editor stays as the fallback.

use std::fs;
use std::path::Path;

use ocgen::agent;
use ocgen::claude::{Output, Skill};
use ocgen::manifest::Manifest;
use ocgen::notes::{brief, draft};
use ocgen::render::Project;
use ocgen::target::Target;
use regex::Regex;
use tempfile::tempdir;

/// The skills that publish a draft people can edit in the Artifact.
const DRAFT_SKILLS: [&str; 4] = ["intent", "review-intent", "deliver", "brief"];
/// Every skill that publishes an Artifact.
const ALL_SKILLS: [&str; 5] = ["intent", "review-intent", "deliver", "brief", "proposal"];
/// The shared files, as shipped beside each skill's SKILL.md.
const PUBLISH: &str = "publish.md";
const DIAGRAMS: &str = "diagrams.md";
const DRAFT_PAGE: &str = "draft.html";
const PROPOSAL_PAGE: &str = "page.html";
/// The classes the diagram recipes draw with, each styled by both pages.
const CLASSES: [&str; 15] = [
    ".box", ".new", ".ext", ".group", ".line", ".reply", ".dev", ".head", ".label", ".title",
    ".sub", ".step", ".check", ".note", ".life",
];

fn claude(name: &str) -> Project {
    let m = Manifest::load().expect("manifest loads");
    let mut p = Project::from_manifest(&m, "English");
    p.target = Target::ClaudeCode;
    p.project_name = name.into();
    p.agents = agent::claude_default_pipeline("English").unwrap();
    p
}

fn read(dir: &Path, rel: &str) -> String {
    fs::read_to_string(dir.join(rel)).unwrap_or_else(|_| panic!("missing {rel}"))
}

fn scaffolded(p: &Project) -> tempfile::TempDir {
    let dir = tempdir().unwrap();
    p.scaffold(dir.path(), false).unwrap();
    dir
}

fn skill_file(skill: &str, file: &str) -> String {
    format!(".claude/skills/{skill}/{file}")
}

/// The text with its line breaks gone, so a phrase can be found however it wraps.
fn flat(md: &str) -> String {
    md.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn has_cyrillic(s: &str) -> bool {
    s.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c))
}

/// The text between two marker comments, markers excluded.
fn between<'a>(text: &'a str, begin: &str, end: &str) -> &'a str {
    let start = text
        .find(begin)
        .unwrap_or_else(|| panic!("{begin:?} missing"))
        + begin.len();
    let stop = text[start..]
        .find(end)
        .unwrap_or_else(|| panic!("{end:?} missing"));
    &text[start..start + stop]
}

/// A page's CSS: every `<style>` block, joined.
fn css(page: &str) -> String {
    let re = Regex::new(r"(?s)<style>(.*?)</style>").unwrap();
    re.captures_iter(page)
        .map(|c| c[1].to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// What ships where

/// Each of the five skills ships the shared publishing guide and the diagram
/// recipes beside its SKILL.md, reads them from there, and each copy is the
/// same file.
#[test]
fn every_skill_ships_the_same_publishing_guide_and_recipes() {
    let dir = scaffolded(&claude("pr"));
    let first_publish = read(dir.path(), &skill_file("proposal", PUBLISH));
    let first_recipes = read(dir.path(), &skill_file("proposal", DIAGRAMS));
    for skill in ALL_SKILLS {
        let md = read(dir.path(), &skill_file(skill, "SKILL.md"));
        for file in [PUBLISH, DIAGRAMS] {
            assert!(
                md.contains(&format!("${{CLAUDE_SKILL_DIR}}/{file}")),
                "/{skill} never reads {file}"
            );
        }
        assert_eq!(
            read(dir.path(), &skill_file(skill, PUBLISH)),
            first_publish,
            "/{skill}'s publish.md differs"
        );
        assert_eq!(
            read(dir.path(), &skill_file(skill, DIAGRAMS)),
            first_recipes,
            "/{skill}'s diagrams.md differs"
        );
    }
}

/// The draft skills fill the editable drafts' page; /proposal keeps its own
/// static page and gets no drafts' page.
#[test]
fn draft_skills_ship_the_drafts_page_and_proposal_its_own() {
    let dir = scaffolded(&claude("pr"));
    for skill in DRAFT_SKILLS {
        let md = read(dir.path(), &skill_file(skill, "SKILL.md"));
        assert!(
            md.contains("${CLAUDE_SKILL_DIR}/draft.html"),
            "/{skill} never fills draft.html"
        );
        assert!(dir.path().join(skill_file(skill, DRAFT_PAGE)).is_file());
        assert!(!dir.path().join(skill_file(skill, PROPOSAL_PAGE)).exists());
    }
    assert!(dir
        .path()
        .join(skill_file("proposal", PROPOSAL_PAGE))
        .is_file());
    assert!(!dir.path().join(skill_file("proposal", DRAFT_PAGE)).exists());
}

/// Turning a skill off removes its shared files with it.
#[test]
fn turning_the_skills_off_removes_their_files() {
    let dir = tempdir().unwrap();
    let mut p = claude("pr");
    p.scaffold(dir.path(), false).unwrap();
    for skill in ["intent", "review-intent"] {
        assert!(dir.path().join(skill_file(skill, PUBLISH)).is_file());
    }
    p.claude.workflow.intent = false;
    p.scaffold(dir.path(), true).unwrap();
    for skill in ["intent", "review-intent"] {
        for file in [PUBLISH, DIAGRAMS, DRAFT_PAGE] {
            assert!(
                !dir.path().join(skill_file(skill, file)).exists(),
                "{skill}/{file} left behind"
            );
        }
    }
}

/// A user's own skill with one of these names keeps its folder free of the
/// generated skill's files.
#[test]
fn a_user_skill_with_the_same_name_gets_none_of_the_files() {
    let mut checked = 0;
    for name in DRAFT_SKILLS {
        let mut p = claude("pr");
        p.skills.push(Skill {
            name: name.into(),
            description: format!("My own {name} — use when I ask for my kind of {name}"),
            body: "Do it my way.".into(),
            ..Default::default()
        });
        let dir = scaffolded(&p);
        if !dir.path().join(skill_file(name, "SKILL.md")).is_file() {
            // A reserved name the project refuses outright: nothing to shadow.
            continue;
        }
        let md = read(dir.path(), &skill_file(name, "SKILL.md"));
        assert!(md.contains("Do it my way."), "{md}");
        for file in [PUBLISH, DIAGRAMS, DRAFT_PAGE] {
            assert!(
                !dir.path().join(skill_file(name, file)).exists(),
                "{name}/{file} written into the user's skill"
            );
        }
        checked += 1;
    }
    assert!(checked > 0, "no user skill was kept");
}

/// The plugin carries the shared files with each skill.
#[test]
fn the_plugin_carries_the_shared_files() {
    let mut p = claude("pr");
    p.claude.output = Output {
        project: true,
        plugin: true,
    };
    p.claude.plugin.repo_owner = "me".into();
    p.claude.plugin.repo_name = "pr".into();
    let dir = scaffolded(&p);
    for skill in ALL_SKILLS {
        for file in [PUBLISH, DIAGRAMS] {
            assert!(
                dir.path()
                    .join(format!("plugin/pr/skills/{skill}/{file}"))
                    .is_file(),
                "plugin lacks {skill}/{file}"
            );
        }
    }
    for skill in DRAFT_SKILLS {
        assert!(dir
            .path()
            .join(format!("plugin/pr/skills/{skill}/{DRAFT_PAGE}"))
            .is_file());
    }
}

// ---------------------------------------------------------------------------
// Styling: the organisation's, never ocgen's

/// Neither page names a colour or a typeface of its own: the role tokens'
/// stand-ins are system colours and generic families, which follow the reader's
/// OS until the skill fills them from the organisation's design system.
#[test]
fn the_pages_hard_code_no_colour_and_no_typeface() {
    let dir = scaffolded(&claude("pr"));
    let colour =
        Regex::new(r"(?i)#[0-9a-f]{3,8}\b|\b(rgba?|hsla?|hwb|lab|lch|oklab|oklch|color)\(")
            .unwrap();
    let named =
        Regex::new(r"(?i):\s*(white|black|red|green|blue|gray|grey|silver|navy|teal|orange)\b")
            .unwrap();
    let generic = [
        "system-ui",
        "ui-sans-serif",
        "ui-serif",
        "ui-monospace",
        "sans-serif",
        "serif",
        "monospace",
        "inherit",
    ];
    for (skill, page) in [("intent", DRAFT_PAGE), ("proposal", PROPOSAL_PAGE)] {
        let text = read(dir.path(), &skill_file(skill, page));
        let style = css(&text);
        assert!(!style.is_empty(), "{page} has no CSS");
        if let Some(m) = colour.find(&style) {
            panic!("{page} hard-codes a colour: {:?}", m.as_str());
        }
        if let Some(m) = named.find(&style) {
            panic!("{page} names a colour: {:?}", m.as_str());
        }
        for family in [
            "Segoe",
            "Roboto",
            "Helvetica",
            "Arial",
            "Menlo",
            "Consolas",
            "SFMono",
            "-apple-system",
            "Inter",
        ] {
            assert!(
                !style.contains(family),
                "{page} names the typeface {family}"
            );
        }
        // The two font tokens are generic families only.
        for token in ["--sans:", "--mono:"] {
            let value = between(&style, token, ";");
            for part in value.split(',') {
                let part = part.trim().trim_matches('"');
                assert!(generic.contains(&part), "{page} {token} {part:?}");
            }
        }
    }
}

/// Both pages share one token block and one diagram block, marked so the skill
/// knows exactly what the design system replaces, and every `var(--…)` a page
/// uses is a token defined there.
#[test]
fn both_pages_share_the_token_and_diagram_blocks() {
    let dir = scaffolded(&claude("pr"));
    let draft_page = read(dir.path(), &skill_file("intent", DRAFT_PAGE));
    let proposal_page = read(dir.path(), &skill_file("proposal", PROPOSAL_PAGE));
    for (begin, end) in [
        ("/* tokens: begin */", "/* tokens: end */"),
        ("/* diagrams: begin */", "/* diagrams: end */"),
    ] {
        assert_eq!(
            between(&draft_page, begin, end),
            between(&proposal_page, begin, end),
            "the {begin} blocks differ"
        );
    }
    let tokens = between(&proposal_page, "/* tokens: begin */", "/* tokens: end */");
    let defined = Regex::new(r"(--[a-z-]+)\s*:").unwrap();
    let defined: Vec<String> = defined
        .captures_iter(tokens)
        .map(|c| c[1].to_string())
        .collect();
    let used = Regex::new(r"var\((--[a-z-]+)").unwrap();
    for page in [&draft_page, &proposal_page] {
        for c in used.captures_iter(&css(page)) {
            assert!(
                defined.contains(&c[1].to_string()),
                "{} is used but not a token",
                &c[1]
            );
        }
    }
    // The three theme guards an Artifact page needs, inside the token block.
    for must in [
        "@media (prefers-color-scheme: dark)",
        ":root:not([data-theme=\"light\"])",
        ":root[data-theme=\"dark\"]",
        "color-scheme",
    ] {
        assert!(tokens.contains(must), "token block lacks {must:?}");
    }
    // Every class a recipe draws with is styled in the diagram block.
    let diagram_css = between(
        &proposal_page,
        "/* diagrams: begin */",
        "/* diagrams: end */",
    );
    for class in CLASSES {
        assert!(
            diagram_css.contains(&format!("svg {class}")),
            "diagram block lacks {class}"
        );
    }
}

/// The guide sends styling to the organisation's design system, then to
/// Claude's own defaults, and never to a look of the skill's own.
#[test]
fn the_guide_takes_the_styling_from_the_design_system() {
    let dir = scaffolded(&claude("pr"));
    let guide = flat(&read(dir.path(), &skill_file("intent", PUBLISH)));
    for phrase in [
        "`action: \"quickstart\"`",
        "`intent: \"other\"`",
        "design system",
        "`/* tokens: begin */`",
        "Claude's own defaults",
        "never a colour, a typeface, a logo or a brand",
    ] {
        assert!(guide.contains(phrase), "publish.md lacks {phrase:?}");
    }
}

// ---------------------------------------------------------------------------
// Animation

/// Diagrams draw themselves in, in reading order. Never under reduced motion,
/// and print shows the finished picture.
#[test]
fn diagrams_animate_in_order_but_not_under_reduced_motion_or_in_print() {
    let dir = scaffolded(&claude("pr"));
    for (skill, page) in [("intent", DRAFT_PAGE), ("proposal", PROPOSAL_PAGE)] {
        let style = css(&read(dir.path(), &skill_file(skill, page)));
        assert!(style.contains("@keyframes"), "{page}");
        for k in 1..=10 {
            assert!(
                style.contains(&format!("svg .at-{k} ")),
                "{page} lacks .at-{k}"
            );
        }
        let reduced = between(&style, "@media (prefers-reduced-motion: reduce)", "}\n}");
        assert!(reduced.contains("animation: none"), "{page}: {reduced}");
        // The tokens and the page each have a print block; one of them stops it.
        let prints: Vec<&str> = style
            .match_indices("@media print")
            .map(|(at, _)| between(&style[at..], "@media print", "}\n}"))
            .collect();
        assert!(
            prints.iter().any(|p| p.contains("animation: none")),
            "{page}: {prints:?}"
        );
        // A diagram can be held still until it is seen.
        assert!(style.contains(".diagram.waiting"), "{page}");
    }
    // The drafts' page holds each diagram until it scrolls into view, and lets
    // it play at once without the observer.
    let page = read(dir.path(), &skill_file("intent", DRAFT_PAGE));
    for must in [
        "IntersectionObserver",
        "classList.add(\"waiting\")",
        "classList.remove(\"waiting\")",
    ] {
        assert!(page.contains(must), "draft.html lacks {must:?}");
    }
}

/// The recipes tell where each mark comes in, and a dashed line never takes
/// `pathLength="1"`: it would scale its dashes away.
#[test]
fn the_recipes_order_the_marks_and_keep_dashes_dashed() {
    let dir = scaffolded(&claude("pr"));
    let recipes = read(dir.path(), &skill_file("proposal", DIAGRAMS));
    let text = flat(&recipes);
    for phrase in ["`at-<k>`", "`pathLength=\"1\"`", "prefers-reduced-motion"] {
        assert!(text.contains(phrase), "diagrams.md lacks {phrase:?}");
    }
    let element = Regex::new(r#"<(?:line|path)\b[^>]*>"#).unwrap();
    let mut drawn = 0;
    for m in element.find_iter(&recipes) {
        let tag = m.as_str();
        if tag.contains("pathLength=\"1\"") {
            drawn += 1;
            for dashed in ["reply", "dev", "life", "group"] {
                assert!(
                    !Regex::new(&format!(r#"class="[^"]*\b{dashed}\b"#))
                        .unwrap()
                        .is_match(tag),
                    "a {dashed} line takes pathLength: {tag}"
                );
            }
        }
    }
    assert!(drawn > 0, "no example line draws in");
    assert!(
        recipes.contains("class=\"box new at-"),
        "no example box has an order"
    );
}

// ---------------------------------------------------------------------------
// The drafts' page

/// The drafts' page is a page the Artifact tool wraps (no skeleton before its
/// script), keeps the draft's Markdown as JSON, saves itself through the
/// `artifact` capability in the tool's own skeleton, and falls back to reading
/// only.
#[test]
fn the_drafts_page_edits_in_place_or_reads_only() {
    let dir = scaffolded(&claude("pr"));
    let page = read(dir.path(), &skill_file("intent", DRAFT_PAGE));
    assert!(page.starts_with("<title>"), "{page}");
    let before_script = &page[..page.find("<script").expect("a script")];
    for never in ["<!doctype", "<html", "<head>", "<body"] {
        assert!(
            !before_script.to_lowercase().contains(never),
            "{never:?} before the script"
        );
    }
    for must in [
        "<meta name=\"claude:viewport-fit-sides\" content=\"cover\">",
        "<script type=\"application/json\" id=\"draft-state\">",
        "claude.use(\"artifact\")",
        "<!doctype html><html><head><meta charset=utf8><meta name=viewport content=\"width=device-width,initial-scale=1,viewport-fit=cover\"><style>",
        "not_writer",
        "not_granted",
        "conflict",
        "DOMPurify.sanitize(",
        "\\u003c",
        "prefers-reduced-motion",
    ] {
        assert!(page.contains(must), "draft.html lacks {must:?}");
    }
    // `window.claude` carries only `use`.
    for never in [
        "claude.artifact",
        "claude.self",
        "claude.db",
        "use(\"self\")",
    ] {
        assert!(!page.contains(never), "draft.html reads {never:?}");
    }
    // Scripts come from cdnjs only, each at an exact version.
    let src = Regex::new(r#"<script[^>]*\bsrc="([^"]+)""#).unwrap();
    let pinned =
        Regex::new(r"^https://cdnjs\.cloudflare\.com/ajax/libs/[A-Za-z.-]+/\d+\.\d+\.\d+/")
            .unwrap();
    let mut libs = Vec::new();
    for c in src.captures_iter(&page) {
        assert!(
            pinned.is_match(&c[1]),
            "unpinned or off-cdnjs script: {}",
            &c[1]
        );
        libs.push(c[1].to_string());
    }
    assert!(libs.iter().any(|l| l.contains("/marked/")), "{libs:?}");
    assert!(libs.iter().any(|l| l.contains("/dompurify/")), "{libs:?}");
    // No stylesheet or font from anywhere.
    for never in ["<link", "@import"] {
        assert!(!page.contains(never), "{never:?} in draft.html");
    }
}

/// The proposal page stays self-contained and static: no script, nothing
/// fetched, so it is not edited in place.
#[test]
fn the_proposal_page_stays_static() {
    let dir = scaffolded(&claude("pr"));
    let page = read(dir.path(), &skill_file("proposal", PROPOSAL_PAGE));
    for never in ["<script", "<link", "@import", "http"] {
        assert!(!page.contains(never), "{never:?} in page.html");
    }
    let md = flat(&read(dir.path(), &skill_file("proposal", "SKILL.md")));
    assert!(md.contains("not edited in place"), "{md}");
}

// ---------------------------------------------------------------------------
// The publishing guide

/// When not to publish, what to check first, how to keep the Markdown and the
/// Artifact in step, and what never to do with the Artifact.
#[test]
fn the_guide_covers_fallback_checks_sync_and_limits() {
    let dir = scaffolded(&claude("pr"));
    let raw = read(dir.path(), &skill_file("intent", PUBLISH));
    let guide = flat(&raw);
    assert!(raw.contains("## Contents"), "{raw}");
    for phrase in [
        // Fallback: the local editor, and nothing published.
        "No `Artifact` tool",
        "confidential",
        "the word `draft`",
        "the word `brief`",
        // The check before every publish.
        "keys, tokens, passwords, account IDs or IP addresses",
        "security finding",
        // Editable in place, else read-only.
        "`capabilities: {artifact: {}}`",
        "read-only",
        // The link, kept in the draft.
        "`<!-- Artifact: <url> -->`",
        // Sync: the base, the read, the merge, the conflict, the write, the republish.
        ".artifact/<name>.md",
        "`action: \"read\"`",
        "three-way",
        "ask me",
        "Write or Edit",
        "same `url`",
        // Diagrams only in the Artifact.
        "only in the Artifact",
        // Limits.
        "Never share, pin or delete",
    ] {
        assert!(guide.contains(phrase), "publish.md lacks {phrase:?}");
    }
    assert!(!has_cyrillic(&raw), "the guide is English");
}

/// /intent, /review-intent and /deliver publish after their first write and
/// pull before every later write and before handing over a `gh` command.
#[test]
fn draft_skills_pull_before_every_write_and_every_gh_command() {
    let dir = scaffolded(&claude("pr"));
    for skill in ["intent", "review-intent", "deliver"] {
        let md = flat(&read(dir.path(), &skill_file(skill, "SKILL.md")));
        for phrase in [
            "publish it as a private Artifact",
            "pull the Artifact's edits in first",
            "before you give me a `gh` command",
        ] {
            assert!(md.contains(phrase), "/{skill} lacks {phrase:?}");
        }
    }
}

/// /brief is rewritten after every answer, so it publishes only once the brief
/// is ready or when asked to share it.
#[test]
fn brief_publishes_only_when_ready_or_asked() {
    let dir = scaffolded(&claude("pr"));
    let md = flat(&read(dir.path(), &skill_file("brief", "SKILL.md")));
    assert!(
        md.contains("only once its `Status:` is `ready`, or when I ask to share it"),
        "{md}"
    );
}

/// The skill texts and the shared files stay English whatever the answers'
/// language.
#[test]
fn the_shared_files_are_english_whatever_the_language() {
    let english = scaffolded(&claude("pr"));
    let mut p = claude("pr");
    p.response_language = "Ukrainian".into();
    let ukrainian = scaffolded(&p);
    for skill in ALL_SKILLS {
        for file in [PUBLISH, DIAGRAMS] {
            let rel = skill_file(skill, file);
            let text = read(english.path(), &rel);
            assert_eq!(text, read(ukrainian.path(), &rel), "{rel}");
            assert!(!has_cyrillic(&text), "{rel}");
        }
    }
    let page = read(english.path(), &skill_file("intent", DRAFT_PAGE));
    assert!(!has_cyrillic(&page), "draft.html");
}

// ---------------------------------------------------------------------------
// The base kept for the merge stays out of the drafts' and briefs' lists

/// `.artifact/<name>.md` beside the drafts and briefs is no draft and no brief:
/// no list shows it, no hook takes it for one, and nothing names it as a file
/// it can't open.
#[test]
fn the_merge_base_is_no_draft_and_no_brief() {
    let dir = tempdir().unwrap();
    for folder in [draft::DIR, brief::DIR] {
        let base = dir.path().join(folder).join(".artifact");
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("issue-x.md"), "# x\n").unwrap();
    }
    let drafts = dir.path().join(draft::DIR);
    let briefs = dir.path().join(brief::DIR);
    assert!(draft::drafts(&drafts).is_empty());
    assert!(draft::skipped(&drafts).is_empty());
    assert!(brief::briefs(&briefs).is_empty());
    assert!(brief::skipped(&briefs).is_empty());
    assert_eq!(
        draft::draft_target(".claude/intent/drafts/.artifact/issue-x.md"),
        None
    );
    assert_eq!(
        brief::brief_target(".claude/briefs/.artifact/issue-x.md"),
        None
    );
}
