//! The generated project's hooks, implemented in Rust (`ocgen hook <name>`).
//!
//! These mirror the POSIX `sh` scripts in `templates/claude/hooks/` exactly — same
//! inputs, messages, exit codes and loop-guard state files — so a project works the
//! same whether a machine runs the binary or falls back to the scripts, and the two
//! can even share one `.claude/loop-guard/` state. Rust adds real JSON parsing and
//! runs anywhere ocgen runs (including native Windows). Parity is enforced by tests
//! that run both implementations against the same fixtures.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::Value;

/// Bump whenever hook behavior or the command-line contract changes. A generated
/// hook command uses the binary only when `ocgen hook --check` prints exactly the
/// protocol the project was generated with; any other ocgen (older or newer)
/// falls back to the project's own scripts. Those are written from the scripts
/// embedded in the ocgen that generated the project (hook scripts can't be
/// overridden from the template dir), so they implement the same protocol —
/// unless someone edits the project's copies by hand.
pub const PROTOCOL: &str = "ocgen-hooks 32";

/// How long Claude Code lets a gate that runs the project check (SubagentStop,
/// TaskCompleted) take, in seconds: its hook `timeout`. Claude Code treats a
/// hook it times out as a non-blocking error — the gate would let the change
/// through — so the check's own budget ends a minute sooner
/// ([`CHECK_TIMEOUT_MAX`]), and an overrun blocks as a failed check.
pub const CHECK_GATE_TIMEOUT: u64 = 3600;

/// The most `OCGEN_CHECK_TIMEOUT` can give the check, in seconds.
pub const CHECK_TIMEOUT_MAX: u64 = CHECK_GATE_TIMEOUT - 60;

/// Every hook `ocgen hook <name>` accepts (matching the script names minus `.sh`;
/// `check-broker`, an unregistered prototype, has no script: see `src/broker.rs`).
pub const NAMES: [&str; 25] = [
    "subagent-confidence-gate",
    "team-task-completed",
    "team-task-created",
    "team-teammate-idle",
    "team-approval-gate",
    "workstreams-merge-gate",
    "notify",
    "format",
    "config-audit",
    "https-only-fetch",
    "inquire-notes",
    "drop-noop-cd",
    "intent-draft",
    "intent-approvers",
    "recap-github",
    "github-read",
    "aws-read",
    "session-end",
    "shell-sandbox",
    "worktree-notes",
    "worker-commit",
    "escalations-report",
    "agent-model",
    "worktree-config",
    "check-broker",
];

/// Recorded approvals one write of an intent file or draft has checked against
/// their GitHub comments, so the hook stays within its timeout.
pub const SIGN_OFF_CHECKS: usize = 5;

/// The `intent-approvers` hook's `timeout` in Claude Code, in seconds: room for
/// [`SIGN_OFF_CHECKS`] reads of 8 seconds each.
pub const INTENT_APPROVERS_TIMEOUT: u64 = 90;

/// The safety gates: a gate that can't start, crashes, times out or exits with
/// anything but 0 or 2 blocks what it guards (`onFailure: "block"`, Claude Code
/// 2.1.295+) instead of letting it through. Claude Code ignores the field on
/// Stop, SubagentStop, TaskCompleted and TeammateIdle, so the gates there
/// aren't listed; nor are hooks whose failure must not cost the user a prompt
/// or a tool call (the words, the formatter, the no-op `cd`).
pub const FAIL_CLOSED: [&str; 6] = [
    "team-approval-gate",
    "workstreams-merge-gate",
    "https-only-fetch",
    "shell-sandbox",
    "config-audit",
    "team-task-created",
];

/// A Bash command that starts with one `cd <target>` and goes on after `&&` or
/// `;` (shared with `drop-noop-cd.sh`, which runs it through jq). The target is
/// one plain word or a simple quoted string — nothing the shell would expand.
pub const NOOP_CD_RE: &str = r#"\A[ \t\r\n]*cd[ \t]+(?:"(?<dq>[^"$`\r\n]*)"|'(?<sq>[^'\r\n]*)'|(?<bare>[^ \t\r\n"'$`\\;&|<>()*?\[\]~{}#][^ \t\r\n"'$`\\;&|<>()*?\[\]{}#]*))[ \t]*(?:&&|;)[ \t\r\n]*(?<rest>[^ \t\r\n;&|][\s\S]*)\z"#;

/// What a hook tells Claude Code: exit code plus stdout/stderr.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    fn allow() -> Self {
        Self::default()
    }
    fn block(stderr: String) -> Self {
        Self {
            code: 2,
            stdout: String::new(),
            stderr,
        }
    }
}

/// `file` relative to `root`, with forward slashes — as given, else both
/// resolved (a linked or short-named path, a Windows verbatim one).
/// How Claude writes a document's other language version.
const VERSION_RULES: &str =
    "Write each one with the Write or Edit tool (never Bash, and never the \
     .html: ocgen renders the page), translated with the same structure: code, paths, \
     identifiers, `file:line` references and @mentions stay as they are, and a ledger's headings, \
     keys, lens names, evidence labels and block names stay in English exactly as they are.";

/// What the notes hook tells Claude when a write of `doc` left the versions in
/// `fell` behind.
fn versions_note(doc: &crate::notes::versions::Doc, fell: &[String], root: &Path) -> String {
    let f = &doc.family;
    let rel = |language: &str| {
        f.path(language)
            .map(|p| relative_to(&p, root).unwrap_or_else(|| p.display().to_string()))
            .unwrap_or_default()
    };
    let written = rel(&doc.language);
    let owed: Vec<String> = fell
        .iter()
        .map(|l| {
            let path = rel(l);
            let exists = f.path(l).is_some_and(|p| p.is_file());
            let what = if exists {
                "update it to match"
            } else {
                "it isn't written yet"
            };
            format!("- {path} ({l}): {what}")
        })
        .collect();
    format!(
        "ocgen: {written} ({}) changed, and this project keeps each local document in both of its \
         languages. Now write:\n{}\n\n{} If this change concerned one language only (a fix to \
         one version's wording), leave the other as it is.",
        doc.language,
        owed.join("\n"),
        VERSION_RULES
    )
}

fn relative_to(file: &Path, root: &Path) -> Option<String> {
    let rel = match file.strip_prefix(root) {
        Ok(r) => r.to_path_buf(),
        Err(_) => {
            let (f, r) = (file.canonicalize().ok()?, root.canonicalize().ok()?);
            f.strip_prefix(r).ok()?.to_path_buf()
        }
    };
    Some(rel.to_string_lossy().replace('\\', "/"))
}

/// The `model:` an agent file's frontmatter sets, unquoted as YAML reads a
/// plain or quoted scalar; `None` without frontmatter or the field.
fn frontmatter_model(md: &str) -> Option<String> {
    let mut lines = md.lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    for line in lines {
        let line = line.trim_end();
        if line == "---" {
            return None;
        }
        if let Some(v) = line.strip_prefix("model:") {
            let v = v.trim();
            let v = v
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(v);
            return (!v.is_empty()).then(|| v.to_string());
        }
    }
    None
}

/// Whether the model a launch got is the one expected. An alias names a
/// family (`opus` takes any Opus); `inherit`, `default` and `opusplan` expect
/// nothing of their own. A full ID is that model in any provider's spelling
/// (`us.anthropic.claude-opus-5-5-v1:0`, `claude-opus-5-5@20261001`), never an
/// older one (`claude-opus-5` for `claude-opus-5-5`). A `[1m]` suffix is ignored.
fn model_matches(want: &str, got: &str) -> bool {
    let norm = |s: &str| {
        let s = s.trim().to_ascii_lowercase();
        match s.find('[') {
            Some(i) => s[..i].to_string(),
            None => s,
        }
    };
    let (w, g) = (norm(want), norm(got));
    match w.as_str() {
        "" | "inherit" | "default" | "opusplan" => true,
        "opus" | "sonnet" | "haiku" | "fable" => g.contains(&w),
        _ => model_within(&g, &w) || model_within(&w, &g),
    }
}

/// Whether `id` names model `model`: it appears there and isn't followed by
/// more of a version (`-5`, a digit), only by a date (`-20261001`) or a
/// provider's suffix (`-v1:0`, `@…`, `:…`).
fn model_within(id: &str, model: &str) -> bool {
    if model.is_empty() {
        return false;
    }
    id.match_indices(model).any(|(i, _)| {
        let rest = &id[i + model.len()..];
        let Some(first) = rest.chars().next() else {
            return true;
        };
        if first.is_ascii_digit() {
            return false;
        }
        match rest.strip_prefix('-') {
            Some(after) => {
                let digits = after.chars().take_while(char::is_ascii_digit).count();
                digits == 0 || digits >= 8
            }
            None => true,
        }
    })
}

/// A note for Claude after a tool call (PostToolUse `additionalContext`).
fn post_tool_note(note: String) -> Outcome {
    let out = serde_json::json!({
        "hookSpecificOutput": { "hookEventName": "PostToolUse", "additionalContext": note }
    });
    Outcome {
        code: 0,
        stdout: format!("{out}\n"),
        stderr: String::new(),
    }
}

/// Every folder the project at `root` has Claude Code's file watcher watch, as
/// absolute paths: the issue drafts' and the intent files' folders when /intent
/// is on, the briefs' when /brief is (read from the project's state). Claude
/// Code documents a hook's `watchPaths` answer as replacing the watched list,
/// with no rule for merging two hooks' answers on one event, so `intent-draft`
/// and `inquire-notes` both answer SessionStart and CwdChanged with this one
/// list: whichever runs last changes nothing. Without a readable state (no
/// generated project) the drafts' and intent files' folders, as before. Intent
/// files kept in the project's own folder aren't watched: that would watch
/// every file in it.
pub fn watch_paths(root: &Path) -> Vec<PathBuf> {
    use crate::notes::{brief, draft, intents};
    let mut root = root.to_path_buf();
    if root.is_relative() {
        if let Ok(cwd) = std::env::current_dir() {
            root = cwd.join(root);
        }
    }
    let state = crate::render::Project::load_state(&root).ok();
    let intent = state.as_ref().is_none_or(|p| p.claude.workflow.intent);
    let brief = state.as_ref().is_some_and(|p| p.brief_enabled());
    let mut paths = Vec::new();
    if intent {
        paths.push(root.join(draft::DIR));
        let s = state
            .as_ref()
            .map(|p| p.claude.intent.clone())
            .unwrap_or_default();
        let own = s.dir.trim_matches('/');
        if !own.is_empty()
            && own
                .split('/')
                .all(|c| !c.is_empty() && c != "." && c != "..")
        {
            paths.push(intents::dir(&root, &s));
        }
    }
    if brief {
        paths.push(root.join(brief::DIR));
    }
    paths
}

/// The stem of a Markdown file written under `.claude/briefs/` (any path form)
/// whose name is no slug, so no brief can be made of it; `None` for any other
/// path, a brief included.
fn misnamed_brief(path: &str) -> Option<String> {
    use crate::notes::brief;
    let p = path.replace('\\', "/");
    let mut parts = p.rsplit('/');
    let (file, briefs, claude) = (parts.next()?, parts.next()?, parts.next()?);
    if (briefs, claude) != ("briefs", ".claude") {
        return None;
    }
    let stem = file.strip_suffix(".md")?;
    (!stem.is_empty() && !stem.starts_with('.') && !brief::is_name(stem)).then(|| stem.to_string())
}

/// The brief that a file in the briefs folder whose stem (`stem`) is no slug
/// reads as a language version of: the slug before a dotted suffix naming a
/// language of `project` or one ocgen offers (`billing-retry.ukrainian`, in
/// any case). `None` for the rest, which are names to slugify: a dotted number
/// is part of a name (`python-3.12` is no version of `python-3`, and folding
/// it in would merge two briefs), and so is any other dotted word, with a
/// brief beside it or not (`migrate-to-next.js`, `billing-retry.backup`): no
/// such name is a language version ([`versions::names_language`]), as the
/// versions themselves are told apart.
fn folded_brief(stem: &str, project: Option<&crate::render::Project>) -> Option<String> {
    use crate::notes::{brief, versions};
    let lower = stem.to_ascii_lowercase();
    let (base, Some(lang)) = versions::split(&lower, brief::is_name)? else {
        return None;
    };
    versions::names_language(lang, project).then(|| base.to_string())
}

/// What Claude is told after writing `path`, a file in the briefs folder `dir`
/// whose name (`stem`) is no slug. When it reads as a language version of a
/// brief ([`folded_brief`], with `project`'s languages when its state could be
/// read) — the habit of a bilingual project — the note names that one file and
/// gives no example made of the name: slugified, it would be a second brief
/// (`billing-retry-ukrainian`). When that brief is listed, the note asks for a
/// merge of only what is new, never a write over it (its What I know and First
/// question may be the user's own words, and briefs are git-ignored); when
/// another spelling of it is listed, that file is named and never moved over;
/// else this file is renamed to it in place. When the name
/// slugifies to a brief the folder holds as an entry of its own
/// (`Billing Retry.md` beside `billing-retry.md`), that brief is never offered
/// as the rename target — a Claude that followed it would move this text over
/// the live brief — and the note asks for a merge into it instead. Any other
/// name gets the rule and, where one can be made of the name, an example.
///
/// Whether that brief exists is read from the folder's entries, byte for byte,
/// never from `is_file()`: on a disk that folds case (macOS, Windows)
/// `Billing-Retry.md` and `billing-retry.md` are one file, and the merge note
/// — "remove this file" — would have Claude delete the only copy. A fresh
/// `Billing-Retry.md` is listed under that spelling, so it gets the rule and
/// the example, with a word that the rename is in place, never a new file and
/// a removal; a write to `Billing-Retry.md` over a live `billing-retry.md`
/// lands in that entry (the folder lists the brief alone), and the note says
/// the write reached the brief itself: nothing to rename or remove. That word
/// is given only when the written name itself folds to the slug: when the slug
/// name reaches some other entry instead (`Billing Retry.md` written beside a
/// stale `BILLING-RETRY.md`), the note names that entry, says never to move
/// this file over it, and offers no example — a Claude told "in place" there
/// would move this text over the only copy of the other file.
fn rename_brief_note(
    path: &str,
    stem: &str,
    dir: &Path,
    project: Option<&crate::render::Project>,
) -> String {
    use crate::notes::{brief, slugify};
    use std::ffi::OsStr;
    let head = format!(
        "ocgen: {path} is in {}/ but its name is no slug, so it gets no page and no `brief` or \
         hand-off can reach it.",
        brief::DIR
    );
    let names: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    let listed = |name: &str| names.iter().any(|n| n == OsStr::new(name));
    let stem_name = format!("{stem}.md");
    if let Some(base) = folded_brief(stem, project) {
        let base_name = format!("{base}.md");
        let target = format!("{}/{base_name}", brief::DIR);
        let lead = format!(
            "{head} It reads as a language version of {target}, and a brief is one file with \
             no second language version"
        );
        if listed(&base_name) {
            return format!(
                "{lead}. That brief exists already, and it is the one with a page: merge only \
                 what is new in this file into it, in its language; keep what the brief holds; \
                 then delete this file — never write this file's text over it."
            );
        }
        // On a disk that folds case the slug name reaches another spelling of
        // it (`Billing-Retry.md`): a move there would overwrite that file.
        let twin = names
            .iter()
            .filter(|n| *n != OsStr::new(&stem_name))
            .find_map(|n| n.to_str().filter(|n| n.eq_ignore_ascii_case(&base_name)));
        if let Some(twin) = twin {
            return format!(
                "{lead}. On this disk {target} may reach {}/{twin}, a different file under \
                 another spelling: never move or write this file over it. Rename that one in \
                 place to {target} first (`mv`), then merge only what is new in this file into \
                 it, in its language, keep what it holds, and delete this file.",
                brief::DIR
            );
        }
        return format!(
            "{lead}. No brief has that name yet: rename this file to {target} in place (`mv`), \
             never write a new file and delete this one."
        );
    }
    let slug = slugify(stem);
    let mut example = String::new();
    if brief::is_name(&slug) {
        let slug_name = format!("{slug}.md");
        let target = format!("{}/{slug_name}", brief::DIR);
        // Two spellings of one entry: only a disk that folds case has them.
        let one_file = stem.eq_ignore_ascii_case(&slug);
        match (listed(&slug_name), listed(&stem_name)) {
            (true, false) if one_file => {
                return format!(
                    "ocgen: {path} is in {}/ but its name is no slug; on this disk it \
                     reaches {target} itself — one file under two spellings — so the write \
                     landed in that brief, and there is nothing to rename or remove: \
                     write it as {target} from now on, the name its page and hand-off know.",
                    brief::DIR
                );
            }
            (true, _) => {
                return format!(
                    "{head} The brief {target} exists already, and it is the one with a page: \
                     merge what is new in this file into that brief, keep what the brief holds, \
                     then remove this file — never move this file over it."
                );
            }
            (false, _) => {
                let taken = dir.join(&slug_name).is_file();
                if taken && !one_file {
                    // The slug name reaches another file: a misnamed one under
                    // another spelling of it (`BILLING-RETRY.md`), never this
                    // one, whose own name folds to something else.
                    let twin = names
                        .iter()
                        .filter(|n| *n != OsStr::new(&stem_name))
                        .find_map(|n| n.to_str().filter(|n| n.eq_ignore_ascii_case(&slug_name)))
                        .map(|n| {
                            format!(
                                "{}/{n}, a different file under another spelling",
                                brief::DIR
                            )
                        })
                        .unwrap_or_else(|| "a different file".to_string());
                    return format!(
                        "{head} Its slug is taken: on this disk {target} already reaches {twin}, \
                         and moving this file there would overwrite it. Rename that one in place \
                         first (`mv`), never this one over it; then merge what is new \
                         in this file into it and remove this file, or rename this file to a slug \
                         of its own: ASCII a-z, 0-9 and hyphens, starting with a letter or digit, \
                         at most 80 characters. A brief has no second language version: write its \
                         text in one file."
                    );
                }
                example = format!(" — for example {target}");
                if taken {
                    example.push_str(
                        ", which on this disk reaches this very file already: rename it in place \
                         (`mv`), never write a new file and delete the old one",
                    );
                }
            }
        }
    }
    format!(
        "{head} Rename it (move the file) to <slug>.md: ASCII a-z, 0-9 and hyphens, starting \
         with a letter or digit, at most 80 characters{example}. A brief has no second language \
         version: write its text in one file."
    )
}

/// Run hook `name` on `payload` (the event JSON) with `env` (process environment).
pub fn run(name: &str, payload: &str, env: &HashMap<String, String>) -> Outcome {
    let h = Hook::new(payload, env);
    match name {
        "subagent-confidence-gate" => h.subagent_confidence(),
        "team-task-completed" => h.task_completed(),
        "team-task-created" => h.task_created(),
        "team-teammate-idle" => h.teammate_idle(),
        "team-approval-gate" => h.approval_gate(),
        "workstreams-merge-gate" => h.workstreams_gate(),
        "notify" => h.notify(),
        "format" => h.format(),
        "config-audit" => h.config_audit(),
        "https-only-fetch" => h.https_only_fetch(),
        "inquire-notes" => h.inquire_notes(),
        "drop-noop-cd" => h.drop_noop_cd(),
        "intent-draft" => h.intent_draft(),
        "intent-approvers" => h.intent_approvers(),
        "recap-github" => h.recap_github(),
        "github-read" => h.github_read(),
        "aws-read" => h.aws_read(),
        "session-end" => h.session_end(),
        "shell-sandbox" => h.shell_sandbox(),
        "worktree-notes" => h.worktree_notes(),
        "worker-commit" => h.worker_commit(),
        "escalations-report" => h.escalations_report(),
        "agent-model" => h.agent_model(),
        "worktree-config" => h.worktree_config(),
        "check-broker" => h.check_broker(),
        other => Outcome {
            code: 1,
            stdout: String::new(),
            stderr: format!("unknown hook '{other}' (known: {})\n", NAMES.join(", ")),
        },
    }
}

struct Hook<'a> {
    raw: &'a str,
    json: Value,
    env: &'a HashMap<String, String>,
}

impl<'a> Hook<'a> {
    fn new(raw: &'a str, env: &'a HashMap<String, String>) -> Self {
        let json = serde_json::from_str(raw).unwrap_or(Value::Null);
        Self { raw, json, env }
    }

    fn env(&self, key: &str) -> &str {
        self.env.get(key).map(String::as_str).unwrap_or("")
    }

    fn project(&self) -> PathBuf {
        match self.env("CLAUDE_PROJECT_DIR") {
            "" => PathBuf::from("."),
            p => PathBuf::from(p),
        }
    }

    /// A top-level string field of the event.
    fn field(&self, key: &str) -> String {
        self.json
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }

    /// The event's team: its `team_name` or, when it has none (Claude Code marks
    /// the field deprecated), the team Claude Code makes for its session — the
    /// one every in-process teammate's meta names. Empty without either.
    fn team(&self) -> String {
        match self.field("team_name") {
            t if !t.is_empty() => t,
            _ => match self.field("session_id") {
                s if s.is_empty() => s,
                s => implicit_team(&s),
            },
        }
    }

    /// Whether this run is `ocgen verify`'s probe: decide, but change nothing on
    /// disk (no plan stamp, no marker or baseline bookkeeping).
    fn probe(&self) -> bool {
        self.env("OCGEN_HOOK_PROBE") == "1"
    }

    /// A number setting as the scripts read it (`case *[!0-9]*`): plain digits,
    /// else `default`.
    fn env_num<T: std::str::FromStr>(&self, key: &str, default: T) -> T {
        let v = self.env(key);
        if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
            return default;
        }
        v.parse().unwrap_or(default)
    }

    /// How long a check may run, in seconds (`OCGEN_CHECK_TIMEOUT`, default
    /// 300, at most [`CHECK_TIMEOUT_MAX`]).
    fn check_timeout(&self) -> u64 {
        self.env_num("OCGEN_CHECK_TIMEOUT", 300)
            .min(CHECK_TIMEOUT_MAX)
    }

    fn guard(&self, gate: &str, subject: &str) -> Option<Guard> {
        Guard::new(self, gate, subject)
    }

    // ---------------------------------------------------------------- gates --

    /// SubagentStart records the tree a worker starts from; SubagentStop gates a
    /// worker whose tree changed since (or, with no record, any dirty tree).
    /// Read-only roles (`SUBAGENT_READONLY_ROLES`) are never gated — an
    /// in-process teammate stops as a subagent named after itself, so its role
    /// is read from its transcript's `.meta.json` (`customAgentType`). With
    /// `OCGEN_WORKER_COMMIT` the gate then commits for the worker
    /// ([`Self::commit_for_worker`]).
    fn subagent_confidence(&self) -> Outcome {
        let released = std::cell::Cell::new(None);
        let verdict = self.worker_verdict(&released);
        if self.env("OCGEN_WORKER_COMMIT") != "1"
            || self.field("hook_event_name") == "SubagentStart"
        {
            return verdict;
        }
        self.commit_for_worker(verdict, released.take())
    }

    /// The worker gate's verdict; `released` gets the message of a release.
    fn worker_verdict(&self, released: &std::cell::Cell<Option<String>>) -> Outcome {
        let thr: u32 = self.env_num("SUBAGENT_CONFIDENCE_THRESHOLD", 0);
        let check = self.env("OCGEN_CHECK_CMD");
        if thr == 0 && check.is_empty() {
            return Outcome::allow();
        }
        let agent = safe(&self.field("agent_id"));
        let baseline = (!agent.is_empty())
            .then(|| self.project().join(".claude/worker-baseline").join(&agent));
        let forget = || {
            if let (Some(b), false) = (&baseline, self.probe()) {
                let _ = fs::remove_file(b);
            }
        };
        let readonly = self.env("SUBAGENT_READONLY_ROLES");
        if listed(readonly, &self.field("agent_type"))
            || listed(readonly, &self.meta_field("customAgentType"))
        {
            forget();
            return Outcome::allow();
        }
        // With the team task gate on, TaskCompleted judges a teammate per task;
        // its turn ends aren't a worker finishing.
        if self.env("TEAM_TASK_GATE") == "1" && self.meta_field("taskKind") == "in_process_teammate"
        {
            forget();
            return Outcome::allow();
        }
        // The hook input's `cwd` follows the subagent (its own worktree when
        // isolated), unlike CLAUDE_PROJECT_DIR.
        let cwd = match self.field("cwd") {
            c if !c.is_empty() => PathBuf::from(c),
            _ => self.project(),
        };
        if self.field("hook_event_name") == "SubagentStart" {
            if let (Some(b), Some(state), false) = (&baseline, tree_state(&cwd), self.probe()) {
                record_baseline(b, &state);
            }
            return Outcome::allow();
        }
        let out = self.worker_gate(thr, check, &cwd, baseline.as_deref(), released);
        // A worker that may finish is done: forget where it started.
        if out.code == 0 {
            forget();
        }
        out
    }

    /// A string field of the `.meta.json` beside the stopping agent's transcript
    /// (`agent_transcript_path`): its role (`customAgentType`), whether it is a
    /// teammate (`taskKind`). Empty when there is none.
    fn meta_field(&self, key: &str) -> String {
        let tp = self.field("agent_transcript_path");
        let Some(stem) = tp.strip_suffix(".jsonl") else {
            return String::new();
        };
        fs::read_to_string(format!("{stem}.meta.json"))
            .ok()
            .and_then(|m| serde_json::from_str::<Value>(&m).ok())
            .and_then(|v| v.get(key)?.as_str().map(String::from))
            .unwrap_or_default()
    }

    fn worker_gate(
        &self,
        thr: u32,
        check: &str,
        cwd: &Path,
        baseline: Option<&Path>,
        released: &std::cell::Cell<Option<String>>,
    ) -> Outcome {
        if !worker_changed(cwd, baseline) {
            return Outcome::allow();
        }
        // Only the worker's own final message counts — not the rest of the event
        // (running background tasks, crons).
        let score = stated_confidence(&self.field("last_assistant_message"));
        let worker = [self.field("agent_id"), self.field("agent_type")]
            .into_iter()
            .find(|w| !w.is_empty())
            .unwrap_or_else(|| "subagent".into());
        let guard = self
            .guard("subagent-confidence", &worker)
            .map(|g| g.in_tree(cwd));
        // Called only when the loop guard releases the worker.
        let unresolved = |subject: &str, why: &str| {
            let msg = format!(
                "UNRESOLVED: worker {subject} stopped by the loop guard ({why}). Review its changes; see .claude/loop-guard/escalations.md"
            );
            released.set(Some(msg.clone()));
            msg
        };
        // 1. The objective check, in the worker's own directory.
        let limit = self.check_timeout();
        if let Some((rc, tail)) = self.failed_check(check, cwd, Duration::from_secs(limit)) {
            let msg = format!(
                "Check failed: `{check}` (exit {rc}). Fix it before finishing — a stated confidence\n\
                 doesn't override a failing check. Last output:\n{tail}"
            );
            return quality_block(
                guard,
                msg,
                format!("check `{check}` failing (exit {rc})"),
                None,
                unresolved,
            );
        }
        // 2. The stated confidence.
        if thr > 0 {
            match score {
                None => {
                    let msg = format!(
                        "You changed files but did not state your confidence. Finish only when you are\n\
                         >= {thr}% confident, and end your final message with a line 'Confidence: NN%'.\n"
                    );
                    return quality_block(
                        guard,
                        msg,
                        format!("confidence not stated (bar {thr}%)"),
                        None,
                        unresolved,
                    );
                }
                Some(s) if s < thr => {
                    let msg = format!(
                        "Confidence {s}% is below the required {thr}%. Keep working (or re-scope)\n\
                         until you are >= {thr}% confident, then state 'Confidence: NN%' and finish.\n"
                    );
                    return quality_block(
                        guard,
                        msg,
                        format!("confidence {s}% < {thr}%"),
                        Some(s),
                        unresolved,
                    );
                }
                Some(_) => {}
            }
        }
        if let Some(g) = guard {
            g.reset();
        }
        Outcome::allow()
    }

    /// TaskCompleted carries only the lead-written task (subject, description) —
    /// never scored. The teammate's own words are the last assistant message in
    /// its transcript; failing that, a marker file keyed by team and task, removed
    /// once the task passes.
    fn task_completed(&self) -> Outcome {
        let thr: u32 = self.env_num("TEAM_CONFIDENCE_THRESHOLD", 0);
        let base = self.env("OCGEN_CHECK_CMD");
        if thr == 0 && base.is_empty() {
            return Outcome::allow();
        }
        let tid = Regex::new(r#"(?i)"(task_?id|id)"[[:space:]]*:[[:space:]]*"([^"]+)""#)
            .unwrap()
            .captures(self.raw)
            .map(|c| c[2].to_string())
            .unwrap_or_default();
        let team = match safe(&self.team()) {
            t if t.is_empty() => "team".to_string(),
            t => t,
        };
        let marker_rel = format!(
            ".claude/team/confidence/{team}/{}.txt",
            if tid.is_empty() {
                "<task-id>".to_string()
            } else {
                safe(&tid)
            }
        );
        let marker = self.project().join(&marker_rel);
        let mut score = None;
        if thr > 0 {
            score = stated_confidence(&self.teammate_words());
            if score.is_none() && !tid.is_empty() {
                score = fs::read_to_string(&marker)
                    .ok()
                    .and_then(|m| marker_confidence(&m));
            }
        }
        let check = task_check(base, &self.field("task_description"));
        let subject = if tid.is_empty() { "task" } else { tid.as_str() };
        let guard = self.guard("task-confidence", subject);
        let unresolved = |subject: &str, why: &str| {
            format!(
                "UNRESOLVED: task {subject} completed by the loop guard ({why}). Needs review; see .claude/loop-guard/escalations.md"
            )
        };
        // 1. The objective check, in the shared project directory.
        if let Some((rc, tail)) = self.locked_check(&check) {
            let msg = format!(
                "Check failed: `{check}` (exit {rc}). The task isn't complete until it passes — a\n\
                 stated confidence doesn't override a failing check. Teammates share this directory,\n\
                 so the failure may come from another teammate's unfinished edits: if it isn't yours,\n\
                 say so instead of editing their files. Last output:\n{tail}"
            );
            return quality_block(
                guard,
                msg,
                format!("check `{check}` failing (exit {rc})"),
                None,
                unresolved,
            );
        }
        // 2. The stated confidence.
        if thr > 0 {
            match score {
                None => {
                    let msg = format!(
                        "No confidence found for this completion. End your final message with a line\n\
                         'Confidence: NN%' (>= {thr}%), or write it to {marker_rel}.\n"
                    );
                    return quality_block(
                        guard,
                        msg,
                        format!("confidence not stated (bar {thr}%)"),
                        None,
                        unresolved,
                    );
                }
                Some(s) if s < thr => {
                    let msg = format!(
                        "Confidence {s}% is below the required {thr}%.\n\
                         Keep working (or re-scope) until you are >= {thr}% confident, then re-complete.\n"
                    );
                    return quality_block(
                        guard,
                        msg,
                        format!("confidence {s}% < {thr}%"),
                        Some(s),
                        unresolved,
                    );
                }
                Some(_) => {}
            }
        }
        if !self.probe() && !tid.is_empty() {
            let _ = fs::remove_file(&marker);
        }
        if let Some(g) = guard {
            g.reset();
        }
        Outcome::allow()
    }

    /// The text of the teammate's last assistant message. An in-process teammate
    /// shares the lead's session, so `transcript_path` is the lead's; its own
    /// transcript sits beside it (see [`sidechain`]), found under the event's
    /// team (see [`Hook::team`]). A teammate in its own session writes
    /// `transcript_path` itself. The lead's transcript never speaks for a
    /// teammate: not when the event names the lead session's implicit team
    /// (`session-<first 8 of its id>`), nor when any teammates are filed beside
    /// it.
    fn teammate_words(&self) -> String {
        let tp = self.field("transcript_path");
        if tp.is_empty() {
            return String::new();
        }
        let named = self.field("team_name");
        let side = sidechain(&tp, &self.field("teammate_name"), &self.team());
        let lead =
            side.lead || (!named.is_empty() && named == implicit_team(&self.field("session_id")));
        let file = match side.own {
            Some(f) => f,
            None if lead => return String::new(),
            None => PathBuf::from(&tp),
        };
        // Claude Code appends transcript lines on a timer, so the final message
        // may land just after this hook starts.
        let settle: u64 = self.env_num("OCGEN_TRANSCRIPT_SETTLE_MS", TRANSCRIPT_SETTLE_MS);
        std::thread::sleep(Duration::from_millis(settle));
        last_assistant_text(&file)
    }

    /// Run `check` in `dir` for at most `budget` — in the sandbox when the
    /// project's is on. `None` when there is no check or it passed; otherwise its
    /// exit code — or `timeout after <OCGEN_CHECK_TIMEOUT>s` once the check and
    /// every process it started are killed, or `not run` when the sandbox it
    /// needs isn't there — and the last lines of its output (or why not run).
    fn failed_check(&self, check: &str, dir: &Path, budget: Duration) -> Option<(String, String)> {
        if check.is_empty() {
            return None;
        }
        let mut cmd = match self.project_command(check, dir) {
            Ok(cmd) => cmd,
            Err(why) => return Some(("not run".into(), format!("{why}\n"))),
        };
        let limit = self.check_timeout();
        let log = std::env::temp_dir().join(format!(
            "ocgen-check-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let rc = (|| {
            let out = fs::File::create(&log).ok()?;
            let err = out.try_clone().ok()?;
            // Its own process group (the sandbox's front end leading it), so a
            // timeout takes its children with it.
            #[cfg(unix)]
            std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
            let mut child = cmd
                .current_dir(dir)
                .stdin(Stdio::null())
                .stdout(out)
                .stderr(err)
                .spawn()
                .ok()?;
            let start = Instant::now();
            loop {
                match child.try_wait().ok()? {
                    Some(status) => {
                        return Some(
                            status
                                .code()
                                .map_or("signal".to_string(), |c| c.to_string()),
                        )
                    }
                    None if start.elapsed() >= budget => {
                        kill_tree(&mut child);
                        return Some(format!("timeout after {limit}s"));
                    }
                    None => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        })()
        .unwrap_or_else(|| "could not run".to_string());
        let output = fs::read_to_string(&log).unwrap_or_default();
        let _ = fs::remove_file(&log);
        if rc == "0" {
            return None;
        }
        let lines: Vec<&str> = output.lines().collect();
        let tail = lines[lines.len().saturating_sub(15)..].join("\n");
        Some((rc, format!("{tail}\n")))
    }

    /// The team check runs in the shared project directory, one teammate at a
    /// time: a `mkdir` lock under `.claude/team/`, taken over once it is older
    /// than the timeout plus a minute (or, never stamped, after a few seconds).
    /// Git never sees it. Waiting for it counts against the same timeout as the
    /// check.
    fn locked_check(&self, check: &str) -> Option<(String, String)> {
        if check.is_empty() {
            return None;
        }
        let limit = self.check_timeout();
        let start = Instant::now();
        let lock = self.project().join(".claude/team/check.lock");
        let mut held = false;
        let mut unstamped: Option<Instant> = None;
        if lock.parent().is_some_and(|p| fs::create_dir_all(p).is_ok()) {
            loop {
                match fs::create_dir(&lock) {
                    Ok(()) => {
                        held = true;
                        // Runtime state, not a change to anyone's tree.
                        let _ = fs::write(lock.join(".gitignore"), "*\n");
                        let _ = fs::write(lock.join("at"), format!("{}\n", epoch()));
                        break;
                    }
                    // Can't lock here (a read-only tree?): run unlocked.
                    Err(_) if !lock.is_dir() => break,
                    Err(_) => {
                        let stale = match read_num64(&lock.join("at")) {
                            Some(at) => {
                                unstamped = None;
                                epoch().saturating_sub(at) > limit + 60
                            }
                            // Its holder stamps it at once, so it died first.
                            None => {
                                unstamped.get_or_insert_with(Instant::now).elapsed()
                                    >= Duration::from_secs(UNSTAMPED_LOCK_SECS)
                            }
                        };
                        if stale {
                            let _ = fs::remove_dir_all(&lock);
                            unstamped = None;
                            continue;
                        }
                        if start.elapsed().as_secs() >= limit {
                            return Some((
                                format!("timeout after {limit}s"),
                                "Another teammate's check held .claude/team/check.lock the whole time.\n"
                                    .into(),
                            ));
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
        let left = Duration::from_secs(limit).saturating_sub(start.elapsed());
        let out = self.failed_check(check, &self.project(), left);
        if held {
            let _ = fs::remove_dir_all(&lock);
        }
        out
    }

    fn task_created(&self) -> Outcome {
        if self.env("TEAM_PLAN_GATE") != "1" {
            return Outcome::allow();
        }
        let who = [self.field("agent_type"), self.field("agent_id")]
            .into_iter()
            .find(|w| !w.is_empty())
            .unwrap_or_else(|| "lead".into());
        let guard = self.guard("plan-gate", &who);
        let plan = self.project().join(".claude/team/plan.md");
        let verdict = match fs::read_to_string(&plan) {
            Ok(body) => self.plan_verdict(&plan, &body),
            Err(_) => Err(PLAN_NOT_APPROVED),
        };
        let msg = match verdict {
            Ok(()) => {
                if let Some(g) = guard {
                    g.reset();
                }
                return Outcome::allow();
            }
            Err(msg) => msg,
        };
        // Never released: an unapproved plan must not start work.
        if let Some(g) = &guard {
            if g.bump() >= g.max {
                g.escalate("kept creating tasks before the plan was approved");
                return Outcome::block(
                    "STOP retrying: the plan is still not approved. Tell the lead that\n\
                     .claude/team/plan.md needs 'Status: APPROVED' from the user, then go idle.\n"
                        .into(),
                );
            }
        }
        Outcome::block(msg.into())
    }

    /// Whether `plan.md` (`body`) is approved for this plan and this team run.
    /// The first event to see a fresh `Status: APPROVED` line stamps it with the
    /// run and a checksum of the plan without its Status lines (see
    /// [`plan_sum`]); a later run, or any edit to the plan, leaves the approval
    /// stale until the line is written afresh — closing a risk or ticking a task
    /// is progress, not an edit. `/team-plan` writes the approving session
    /// (`session=<id>`), so a fresh line from another session is stale too.
    ///
    /// The run is the event's team ([`Hook::team`]) — the lead's own events carry
    /// none, so for them it is the team Claude Code makes for the lead's session,
    /// `session-<first 8 of its id>`. An event also belongs to that session's
    /// team (an in-process teammate shares the lead's session).
    fn plan_verdict(&self, path: &Path, body: &str) -> Result<(), &'static str> {
        let mut lines = split_lines(body);
        let Some(n) = lines
            .iter()
            .rposition(|l| l.starts_with("Status: APPROVED"))
        else {
            return Err(PLAN_NOT_APPROVED);
        };
        let sum = plan_sum(&lines);
        let sid = self.field("session_id");
        let own = match sid.as_str() {
            "" => String::new(),
            s => safe(&implicit_team(s)),
        };
        let run = match safe(&self.team()) {
            t if t.is_empty() => "none".to_string(),
            t => t,
        };
        let ours = |r: &str| r == run || (!own.is_empty() && r == own);
        let stamp = Regex::new(r"\[ocgen: run=([^ \]]+) plan=([0-9]+-[0-9]+)\]").unwrap();
        if let Some(c) = stamp.captures_iter(&lines[n]).last() {
            return if !ours(&c[1]) {
                Err(PLAN_OTHER_RUN)
            } else if c[2] != sum {
                Err(PLAN_CHANGED)
            } else {
                Ok(())
            };
        }
        let by = Regex::new(r"session=([A-Za-z0-9_-]+)")
            .unwrap()
            .captures_iter(&lines[n])
            .last()
            .map(|c| c[1].to_string());
        if by.is_some_and(|by| !ours(&implicit_team(&by))) {
            return Err(PLAN_OTHER_SESSION);
        }
        if !self.probe() {
            let line = lines[n].trim_end_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b');
            lines[n] = format!("{line} [ocgen: run={run} plan={sum}]");
            let out: String = lines.iter().map(|l| format!("{l}\n")).collect();
            // Replaced whole, as the sh twin does, so a concurrent reader never
            // sees half a plan.
            let mut tmp = path.as_os_str().to_owned();
            tmp.push(format!(".ocgen-{}", std::process::id()));
            if fs::write(&tmp, out).is_err() || fs::rename(&tmp, path).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        }
        Ok(())
    }

    /// TeammateIdle holds a teammate while a risk IT owns is pending. The teammate
    /// is its `teammate_name` (its role, `agent_type`, only when the event has no
    /// name), and risk owners name teammates. A role-named owner — from an older
    /// /team-plan, when several teammates may share the role — holds no named
    /// teammate, but is reported rather than passing unseen. An in-process
    /// teammate's role is in its transcript's meta (see [`sidechain`]), filed
    /// under the event's team ([`Hook::team`]).
    fn teammate_idle(&self) -> Outcome {
        if self.env("TEAM_RISK_ROUNDS") != "1" {
            return Outcome::allow();
        }
        let name = self.field("teammate_name");
        let role = match sidechain(&self.field("transcript_path"), &name, &self.team()).role {
            r if r.is_empty() => self.field("agent_type"),
            r => r,
        };
        let who = if name.is_empty() {
            role.clone()
        } else {
            name.clone()
        };
        if who.is_empty() {
            return release(
                "Risk gate: this TeammateIdle event names no teammate (no teammate_name or agent_type), so its pending risks in .claude/team/plan.md were not checked.",
            );
        }
        if listed(self.env("TEAM_READONLY_ROLES"), &role) {
            return Outcome::allow();
        }
        let Ok(plan) = fs::read_to_string(self.project().join(".claude/team/plan.md")) else {
            return Outcome::allow();
        };
        let pending = Regex::new(r"(?i)mitigation:[[:space:]]*pending").unwrap();
        let owner = |id: &str| {
            Regex::new(&format!(
                r"(?i)owner:[[:space:]]*{}([^a-z0-9_-]|$)",
                regex::escape(id)
            ))
            .unwrap()
        };
        let mine = owner(&who);
        let owned: Vec<&str> = plan
            .lines()
            .filter(|l| pending.is_match(l) && mine.is_match(l))
            .collect();
        let guard = self.guard("risk-idle", &who);
        if owned.is_empty() {
            if let Some(g) = guard {
                g.reset();
            }
            if !name.is_empty() && !role.is_empty() && !role.eq_ignore_ascii_case(&name) {
                let by_role = owner(&role);
                let n = plan
                    .lines()
                    .filter(|l| pending.is_match(l) && by_role.is_match(l))
                    .count();
                if n > 0 {
                    return release(&format!(
                        "Risk gate: {n} pending risk(s) in .claude/team/plan.md name the role {role} as Owner, not a teammate, so they hold no one. Write Owner: <teammate-name>."
                    ));
                }
            }
            return Outcome::allow();
        }
        if let Some(g) = &guard {
            let n = g.bump();
            if n >= g.max {
                // Let it idle rather than pressure it into faking a closure.
                let first: Vec<&str> = owned.iter().take(3).copied().collect();
                g.escalate(&format!("held {n}x; still pending: {}", first.join(" ")));
                return release(&format!(
                    "UNRESOLVED: {who} could not close its pending risks after {n} holds; released by the loop guard. See .claude/loop-guard/escalations.md"
                ));
            }
        }
        Outcome::block(
            "You still own risks marked 'Mitigation: pending' in .claude/team/plan.md.\n\
             Close each one you own (mark it done or accepted) before going idle.\n\
             If you truly can't mitigate one, say why — never mark it done to get past this.\n"
                .into(),
        )
    }

    fn approval_gate(&self) -> Outcome {
        if self.env("TEAM_APPROVAL_GATE") != "1" {
            return Outcome::allow();
        }
        let input = self.json.get("tool_input");
        let text = |key: &str| {
            input
                .and_then(|i| i.get(key))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        // Only a human may approve: no tool call may run `ocgen approve` or touch
        // the approval store. (Neither message names the store or how to write
        // it: this text goes to the agent.)
        let self_approval = || {
            self.deny(
                "Blocked: only a HUMAN may approve execution, from a terminal outside the agent\n\
                 (ocgen approve). No tool call may approve or touch the approval store.\n"
                    .into(),
                "tried to approve itself",
            )
        };
        // Any tool with a shell command — Bash, Monitor, PowerShell, an MCP tool.
        let cmd = text("command");
        if !cmd.is_empty() {
            if crate::risk::self_approval(&cmd) {
                return self_approval();
            }
            // A merge of a subagent's own worktree branch is local work the
            // workflow prescribes before every check: it passes (see
            // `risk::SUBAGENT_MERGE`).
            let gated = crate::risk::has_control(&cmd)
                || (crate::risk::high_impact(&cmd).is_some() && !crate::risk::subagent_merge(&cmd));
            if gated && !self.approved() {
                return self.deny(
                    "BLOCKED by the execution-approval gate: this is a high-impact external\n\
                     action (ssh / cloud mutation / git push|merge / deploy / publish / etc.).\n\
                     A human must review, then approve from their own terminal (it expires by itself):\n    \
                     ocgen approve\n\
                     No agent may approve, and no tool call may touch the approval store.\n"
                        .into(),
                    "gated command without approval",
                );
            }
        }
        // Any tool's target file or folder, compared in canonical form. `approv`
        // also covers the names a case-insensitive disk takes for `approvals`
        // (the Windows short name `APPROV~1`, a long s for the s).
        let cwd = self.field("cwd");
        let store = ["file_path", "notebook_path", "path"]
            .iter()
            .any(|k| canonical_path(&text(k), &cwd).contains("ocgen/approv"));
        if store {
            return self_approval();
        }
        Outcome::allow()
    }

    // -------------------------------------------------------- workstreams --

    /// PreToolUse: while `/workstreams` has a board open (`.claude/workstreams/
    /// board.md` whose first `Status:` line isn't CLOSED), a `git merge` from
    /// any tool may bring in exactly one branch, named in full
    /// (`refs/heads/<name>`), that the board marks `Gate: ready`, at the tip the
    /// board recorded (`Tip:`); `--abort`, `--continue` and `--quit` pass.
    /// Anything else is refused: a short name, a commit, two branches, a word
    /// after `-m` or `-s`, a branch not on the board, one still pending, one
    /// that moved since it was checked, a merge the gate can't read. Merging
    /// unchecked work is the accident the board exists to prevent, and the
    /// skill text that says so is cut at compaction; this gate is not.
    /// Decisions come only from the board and git.
    fn workstreams_gate(&self) -> Outcome {
        let Ok(board) = fs::read_to_string(self.project().join(".claude/workstreams/board.md"))
        else {
            return Outcome::allow();
        };
        if board_closed(&board) {
            return Outcome::allow();
        }
        // A repeated "command" key could hide the real one: refused on the raw
        // text, as the script reads it.
        if repeated_key(self.raw, "command") {
            return self.refuse_merge(
                "the call repeats the command key",
                "a second command could hide the real one from the gate".into(),
            );
        }
        let cmd = self
            .json
            .get("tool_input")
            .and_then(|i| i.get("command"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if cmd.is_empty() {
            return Outcome::allow();
        }
        // A control character (other than tab/newline/CR) could hide a merge.
        if crate::risk::has_control(cmd) {
            return self.refuse_merge(
                "the command holds a control character",
                "it could hide a merge from the gate".into(),
            );
        }
        let calls = crate::risk::merge_args(cmd);
        if calls.is_empty() {
            if crate::risk::unread_merge(cmd) {
                return self.refuse_merge(
                    "a git merge the gate can't read",
                    "an option value with a space (a path after -C) hides the call: run the merge from this checkout, by the branch's full name".into(),
                );
            }
            return Outcome::allow();
        }
        for args in calls {
            if let Some(refused) = self.check_merge(&board, &args) {
                return refused;
            }
        }
        Outcome::allow()
    }

    /// Why this `git merge` (its arguments) may not run against `board`, if not.
    fn check_merge(&self, board: &str, args: &[String]) -> Option<Outcome> {
        if let [one] = args {
            if matches!(one.as_str(), "--abort" | "--continue" | "--quit") {
                return None;
            }
        }
        let got = format!("got: git merge {}", args.join(" "));
        let refs: Vec<&str> = args
            .iter()
            .map(String::as_str)
            .filter(|a| !a.starts_with('-'))
            .collect();
        let &[branch] = refs.as_slice() else {
            return Some(self.refuse_merge(
                "name exactly one branch as refs/heads/<name>",
                format!("{got} (an option's value counts as a branch: use --no-ff --no-edit and nothing else)"),
            ));
        };
        if !branch.starts_with("refs/heads/") || branch.len() == "refs/heads/".len() {
            return Some(self.refuse_merge(
                &format!("{branch} is not a full branch name (refs/heads/<name>)"),
                got,
            ));
        }
        // The entries naming the branch; the one marked ready wins, else the first.
        let entries = board_entries(board);
        let naming: Vec<&String> = entries
            .iter()
            .filter(|e| board_field_is(e, "Branch:", branch))
            .collect();
        let Some(line) = naming
            .iter()
            .find(|e| board_field(e, "Gate:") == Some("ready"))
            .or(naming.first())
        else {
            return Some(self.refuse_merge(
                &format!("{branch} is not on the board"),
                "only a workstream branch the board marks ready merges while it is open".into(),
            ));
        };
        let gate = board_field(line, "Gate:").unwrap_or("none");
        if gate != "ready" {
            return Some(self.refuse_merge(
                &format!("{branch} is not marked ready (Gate: {gate})"),
                "check it first: /workstreams step 4 marks a checked branch ready".into(),
            ));
        }
        let tip = board_field(line, "Tip:").unwrap_or("");
        if tip.len() < 7 || !tip.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(self.refuse_merge(
                &format!("{branch} has no checked tip on the board"),
                "the board line needs Tip: <sha> from the check".into(),
            ));
        }
        let proj = self.project();
        let now = Command::new("git")
            .arg("-C")
            .arg(&proj)
            .args([
                "rev-parse",
                "--verify",
                "-q",
                &format!("{branch}^{{commit}}"),
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        if now.is_empty() {
            return Some(self.refuse_merge(
                &format!("cannot read the tip of {branch}"),
                format!("git rev-parse failed in {}", proj.display()),
            ));
        }
        if !now.starts_with(tip) {
            return Some(self.refuse_merge(
                &format!("{branch} moved since it was checked"),
                format!("board tip {tip}, now {now}; check it again (/workstreams step 4)"),
            ));
        }
        None
    }

    /// Block a merge the board doesn't allow: `reason` on the first line,
    /// `detail` on the next (the same text as the script's).
    fn refuse_merge(&self, reason: &str, detail: String) -> Outcome {
        let stderr = format!(
            "BLOCKED by the workstreams merge gate: {reason}\n{detail}\n\
             While .claude/workstreams/board.md is open, git merge takes exactly one branch, named refs/heads/<name>,\n\
             that the board marks Gate: ready, at the tip it recorded. /workstreams checks a branch and marks it\n\
             ready; closing the board (Status: CLOSED) lifts this.\n"
        );
        self.deny_by(
            "workstreams-gate",
            stderr,
            format!("halted after repeated refused merges: {reason}"),
            format!(
                "Halted by the loop guard: repeated merges the workstreams board refused ({reason}). Check the branch with /workstreams, or close the board; see .claude/loop-guard/escalations.md"
            ),
        )
    }

    fn home(&self) -> PathBuf {
        match self.env("HOME") {
            "" => PathBuf::from(self.env("USERPROFILE")),
            h => PathBuf::from(h),
        }
    }

    /// Whether a human approval for this project is currently in force.
    fn approved(&self) -> bool {
        crate::approval::remaining(&self.home(), &self.project()).is_some()
    }

    /// Block a gated call; once the loop-guard budget is spent, deny AND halt the
    /// agent (`continue: false`) so it stops retrying. Never allows the call.
    fn deny(&self, stderr: String, what: &str) -> Outcome {
        self.deny_by(
            "approval-gate",
            stderr,
            format!("halted after repeated high-impact attempts: {what}"),
            format!(
                "Halted by the loop guard: repeated attempts at a gated high-impact action ({what}). A human must review and approve from their own terminal; see .claude/loop-guard/escalations.md"
            ),
        )
    }

    /// Block a call under loop-guard key `gate`; once the budget is spent, log
    /// `escalation`, then deny AND halt the agent (`continue: false`) with `halt`
    /// as the reason, so it stops retrying. Never allows the call.
    fn deny_by(&self, gate: &str, stderr: String, escalation: String, halt: String) -> Outcome {
        let who = match self.field("agent_type") {
            w if !w.is_empty() => w,
            _ => "main".into(),
        };
        if let Some(g) = self.guard(gate, &who) {
            if g.bump() >= g.max {
                g.escalate(&escalation);
                let msg = halt;
                let out = serde_json::json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "permissionDecision": "deny",
                        "permissionDecisionReason": msg,
                    },
                    "continue": false,
                    "stopReason": msg,
                });
                return Outcome {
                    code: 0,
                    stdout: format!("{out}\n"),
                    stderr,
                };
            }
        }
        Outcome::block(stderr)
    }

    // --------------------------------------------------------- quality of life --

    fn notify(&self) -> Outcome {
        let msg = match self.field("message") {
            m if !m.is_empty() => m,
            _ => {
                let ev = self.field("hook_event_name");
                let ev = if ev.is_empty() {
                    "needs your attention".to_string()
                } else {
                    ev
                };
                format!("Claude Code: {ev}")
            }
        };
        let msg: String = msg.replace(['"', '\\'], "").chars().take(200).collect();
        // A desktop notifier on PATH, in the script's order (`PATH` is a Unix
        // list here: native Windows has neither).
        let path = if cfg!(windows) { "" } else { self.env("PATH") };
        let shown = if let Some(osascript) = crate::sandbox::on_path("osascript", path) {
            Command::new(osascript)
                .arg("-e")
                .arg(format!(
                    "display notification \"{msg}\" with title \"Claude Code\""
                ))
                .output()
                .is_ok()
        } else if let Some(notify_send) = crate::sandbox::on_path("notify-send", path) {
            Command::new(notify_send)
                .args(["Claude Code", &msg])
                .output()
                .is_ok()
        } else {
            false
        };
        if shown {
            return Outcome::allow();
        }
        // A hook has no terminal to ring the bell in: Claude Code rings it.
        Outcome {
            code: 0,
            stdout: format!("{}\n", serde_json::json!({ "terminalSequence": "\u{7}" })),
            stderr: String::new(),
        }
    }

    /// SessionEnd: drop the loop guard's state for the session that ended
    /// (`.claude/loop-guard/<session>/`). Its counts matter only while the
    /// session runs; `escalations.md`, the log a human reads, stays. A probe
    /// changes nothing. Never blocks.
    fn session_end(&self) -> Outcome {
        let sid = safe(&self.field("session_id"));
        // No id, or one that would name the loop guard's folder or its parent.
        if self.probe() || sid.bytes().all(|b| b == b'.') {
            return Outcome::allow();
        }
        let dir = self.project().join(".claude/loop-guard").join(sid);
        if dir.is_dir() {
            let _ = fs::remove_dir_all(&dir);
        }
        Outcome::allow()
    }

    /// A linked worktree's notes, as they are written and when ExitWorktree
    /// removes it. Notes are git-ignored, so a worktree's own never reach the
    /// main checkout, and Claude Code counts them as no change: removing the
    /// worktree would delete them silently, and most removals run no hook at
    /// all (`:q` in a `claude --worktree` session, an archived desktop session).
    /// So each note is copied into the main checkout as soon as it is written
    /// ([`mirror_note`]): after Claude's writes (PostToolUse), and at the end of
    /// each turn (Stop) for what a shell command or the draft editor wrote.
    /// Before ExitWorktree removes a worktree, PreToolUse stages the notes the
    /// main checkout still lacks (outside the repository, under
    /// `~/.claude/ocgen/worktree-notes/`) and asks the user; PostToolUse, which
    /// runs only once the approved removal is done, copies them in. A denied
    /// removal copies nothing. A probe asks but stages or copies nothing.
    fn worktree_notes(&self) -> Outcome {
        let event = self.field("hook_event_name");
        if self.field("tool_name") == "ExitWorktree" {
            let action = self
                .json
                .pointer("/tool_input/action")
                .and_then(Value::as_str);
            return match (event.as_str(), action) {
                ("PreToolUse", Some("remove")) => self.stage_worktree_notes(),
                ("PostToolUse", Some("remove")) => self.land_worktree_notes(),
                _ => Outcome::allow(),
            };
        }
        if self.probe() {
            return Outcome::allow();
        }
        match event.as_str() {
            "PostToolUse" => {
                let path = self
                    .json
                    .pointer("/tool_input/file_path")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !path.is_empty() {
                    mirror_note(&self.cwd().join(path));
                }
            }
            "Stop" => {
                if let Some(l) = linked_worktree(&self.cwd(), &self.project()) {
                    let rels: Vec<String> = WORKTREE_NOTE_DIRS
                        .iter()
                        .flat_map(|dir| note_files(&l.wt, dir))
                        .collect();
                    mirror_notes(&l, &rels);
                }
            }
            _ => {}
        }
        Outcome::allow()
    }

    /// SubagentStop: commit what a worktree-isolated worker left uncommitted, on
    /// its own branch. The implementer and /fanout workers have no shell to
    /// commit with, and Claude Code refuses the coordinator's git commands in
    /// another worktree, so its merge would find nothing. Only Claude Code's
    /// agent worktrees count (`worktree-agent-*` branches): never the main
    /// checkout, nor a session's worktree. Git-ignored files stay out; the
    /// repository's own git hooks run. Never blocks; a probe changes nothing.
    fn worker_commit(&self) -> Outcome {
        if self.probe() {
            return Outcome::allow();
        }
        if self.field("hook_event_name") == "PreToolUse" {
            return self.commit_before_merge();
        }
        let cwd = self.cwd();
        let Some((git_dir, branch)) = agent_worktree(&cwd) else {
            return Outcome::allow();
        };
        let dirty = git_line(&cwd, &["status", "--porcelain", "--untracked-files=all"]);
        if dirty.is_none() {
            return Outcome::allow();
        }
        let who = self.worker_role();
        let subject = format!("chore({who}): the subagent's changes");
        let body = "Committed by ocgen's worker-commit hook when the subagent stopped, so its branch merges.";
        // Another git command holding the index (the worker gate runs beside
        // this hook) is waited out briefly; any other failure is final, so the
        // repository's commit hooks run once.
        let lock = Path::new(&git_dir).join("index.lock");
        let commit = || {
            for _ in 0..5 {
                if git_ok(&cwd, &["add", "-A"])
                    && git_ok(&cwd, &["commit", "-q", "-m", &subject, "-m", body])
                {
                    return true;
                }
                if !lock.exists() {
                    return false;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            false
        };
        let committed = commit();
        let say = if committed {
            format!("ocgen committed {who}'s changes on {branch}; merge that branch to take them.")
        } else {
            git_ok(&cwd, &["reset", "-q"]);
            format!(
                "ocgen could not commit {who}'s changes on {branch} (git commit failed); they are still uncommitted in its worktree."
            )
        };
        Outcome {
            code: 0,
            stdout: format!("{}\n", serde_json::json!({ "systemMessage": say })),
            stderr: String::new(),
        }
    }

    /// PreToolUse: the coordinator is about to merge a worker's branch
    /// ([`crate::risk::subagent_merge_branch`]). A worker whose stop left its
    /// changes uncommitted (the stop hook failed or never ran there, or didn't
    /// see the worker's worktree) would merge as nothing, and Claude Code refuses
    /// git aimed at another worktree, the user's `!` command included; hooks
    /// aren't held to that. So commit what the worker left, on its branch, and
    /// hold this one call: run again, the merge takes the commit, and a
    /// workstreams board's gate reads the new tip. A commit that fails holds the
    /// merge too, with git's words, so the coordinator can send the cause to the
    /// worker. Any other command is left alone.
    fn commit_before_merge(&self) -> Outcome {
        let cmd = self
            .json
            .get("tool_input")
            .and_then(|i| i.get("command"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(branch) = crate::risk::subagent_merge_branch(cmd) else {
            return Outcome::allow();
        };
        let Some(wt) = worktree_on(&self.cwd(), &branch) else {
            return Outcome::allow();
        };
        if git_line(&wt, &["status", "--porcelain", "--untracked-files=all"]).is_none() {
            return Outcome::allow();
        }
        let run = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(crate::paths::plain(&wt))
                .args(args)
                .stdin(Stdio::null())
                .output()
        };
        let mut said = String::new();
        let mut committed = true;
        for args in [
            &["add", "-A"][..],
            &[
                "commit",
                "-q",
                "-m",
                "chore(subagent): the subagent's changes",
                "-m",
                "Committed by ocgen's worker-commit hook before the coordinator's merge: the subagent stopped with them uncommitted.",
            ][..],
        ] {
            match run(args) {
                Ok(o) => {
                    said.push_str(&String::from_utf8_lossy(&o.stdout));
                    said.push_str(&String::from_utf8_lossy(&o.stderr));
                    if !o.status.success() {
                        committed = false;
                        break;
                    }
                }
                Err(e) => {
                    said.push_str(&format!("{e}\n"));
                    committed = false;
                    break;
                }
            }
        }
        if committed {
            let sha = git_line(&wt, &["rev-parse", "--short", "HEAD"]).unwrap_or_default();
            return Outcome::block(format!(
                "ocgen committed the changes the subagent left uncommitted on {branch} ({sha}): its stop didn't commit them, so this merge would have taken nothing. Run the merge again to take them.\n"
            ));
        }
        git_ok(&wt, &["reset", "-q"]);
        let lines: Vec<&str> = said.lines().collect();
        let tail = lines[lines.len().saturating_sub(20)..].join("\n");
        Outcome::block(format!(
            "ocgen could not commit the changes the subagent left uncommitted on {branch} (git commit failed), so this merge would take none of them. git said:\n{tail}\n\
             They are still uncommitted in its worktree ({}). Send the cause to the worker to fix, then merge again; never ask the user to merge or copy files by hand.\n",
            wt.display()
        ))
    }

    /// The stopping worker's role as a commit names it.
    fn worker_role(&self) -> String {
        match safe(&self.field("agent_type")) {
            w if w.is_empty() => "subagent".to_string(),
            w => w,
        }
    }

    /// With `OCGEN_WORKER_COMMIT` the worker gate commits the worker's changes
    /// itself, after its verdict: the worker-commit hook isn't wired beside it,
    /// since two hooks on one event run at once and the mark would race its
    /// commit. A worker the loop guard `released` gets an empty commit on top
    /// that says so, so its branch shows the work was never verified wherever
    /// it goes. A worker sent back isn't committed: without a SubagentStart
    /// record the gate sees only uncommitted changes, so a commit made now would
    /// let its next stop through unchecked. The user hears of the commit as
    /// before, beside a release.
    fn commit_for_worker(&self, verdict: Outcome, released: Option<String>) -> Outcome {
        if verdict.code != 0 {
            return verdict;
        }
        let commit = self.worker_commit();
        if let Some(why) = released.filter(|_| !self.probe()) {
            let cwd = self.cwd();
            if agent_worktree(&cwd).is_some() {
                let subject = format!(
                    "chore({}): UNRESOLVED, released by the loop guard",
                    self.worker_role()
                );
                git_ok(
                    &cwd,
                    &["commit", "-q", "--allow-empty", "-m", &subject, "-m", &why],
                );
            }
        }
        match (system_message(&verdict), system_message(&commit)) {
            (Some(v), Some(c)) => {
                let mut out = release(&format!("{v} {c}"));
                out.stderr = verdict.stderr;
                out
            }
            (Some(_), None) => verdict,
            (None, _) => commit,
        }
    }

    /// PostToolUse (Agent|Task): tell the lead when a subagent it started got
    /// another model than the one expected: the call's `model`, else the
    /// agent file's. Claude Code names the model a launch got (`resolvedModel`
    /// in the tool's result); a fallback, an organisation's model list or a
    /// provider's mapping can change it with no word to the lead, whose
    /// review or research then counts for more than it should. A note as
    /// context after the call, never a block. In a plugin
    /// (`OCGEN_AGENT_PLUGIN`), only the plugin's own agents are compared.
    fn agent_model(&self) -> Outcome {
        let text = |ptr: &str| {
            self.json
                .pointer(ptr)
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string()
        };
        let got = text("/tool_response/resolvedModel");
        let kind = text("/tool_input/subagent_type");
        if got.is_empty() || kind.is_empty() {
            return Outcome::allow();
        }
        let asked = text("/tool_input/model");
        let (want, source) = if !asked.is_empty() {
            (asked, "which this call asks for".to_string())
        } else {
            let plugin = self.env("OCGEN_AGENT_PLUGIN");
            let (name, dir, shown) = if plugin.is_empty() {
                (
                    kind.as_str(),
                    self.project().join(".claude/agents"),
                    ".claude/agents",
                )
            } else {
                let Some(name) = kind.strip_prefix(&format!("{plugin}:")) else {
                    return Outcome::allow();
                };
                let root = self.env("CLAUDE_PLUGIN_ROOT");
                if root.is_empty() {
                    return Outcome::allow();
                }
                (
                    name,
                    PathBuf::from(root).join("agents"),
                    "the plugin's agents",
                )
            };
            let plain = !name.is_empty()
                && !name.starts_with('.')
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
            if !plain {
                return Outcome::allow();
            }
            let Some(m) = fs::read_to_string(dir.join(format!("{name}.md")))
                .ok()
                .and_then(|md| frontmatter_model(&md))
            else {
                return Outcome::allow();
            };
            (m, format!("which {shown}/{name}.md sets"))
        };
        if model_matches(&want, &got) {
            return Outcome::allow();
        }
        post_tool_note(format!(
            "ocgen: the {kind} subagent got {got}, not {want}, {source}. A model fallback, the \
             organisation's model list or a provider's mapping can change it without a word. Its \
             work was meant for {want}: say which model it ran on wherever you use its result, \
             and run it again on {want} when that matters for the task."
        ))
    }

    /// PostToolUse (Bash, for a command that names a worktree): give a worktree
    /// made with a plain `git worktree add` the project's config. Git checks out
    /// committed files only, and Claude Code copies `.worktreeinclude` only into
    /// the worktrees it makes itself, so while `.claude/` is kept out of git, a
    /// worker there would run with no settings, hooks, rules, agents or skills:
    /// no gates, no authorship rule, no attribution setting. Each worktree with
    /// none of those files gets the copy Claude Code would have made
    /// ([`crate::gitcheck::fill_worktrees`]); one with any of them is left as it
    /// is. A note for Claude and a line for the user, never a block.
    fn worktree_config(&self) -> Outcome {
        let cmd = self
            .json
            .pointer("/tool_input/command")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !cmd.contains("worktree") || self.probe() {
            return Outcome::allow();
        }
        let filled = crate::gitcheck::fill_worktrees(&self.project());
        if filled.is_empty() {
            return Outcome::allow();
        }
        let mut note = Vec::new();
        let mut said = Vec::new();
        for f in &filled {
            let wt = crate::paths::for_shell(&f.worktree);
            let mut line = format!(
                "ocgen: the worktree {wt} had none of this project's git-ignored Claude config (a \
                 plain `git worktree add` checks out committed files only), so ocgen copied the {} \
                 file(s) `.worktreeinclude` lists into it, as Claude Code does for the worktrees it \
                 makes: the project's settings, hooks, rules, agents and skills apply there too.",
                f.copied
            );
            if !f.failed.is_empty() {
                const SHOWN: usize = 3;
                let mut list = f
                    .failed
                    .iter()
                    .take(SHOWN)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ");
                if f.failed.len() > SHOWN {
                    list.push_str(&format!("; and {} more", f.failed.len() - SHOWN));
                }
                line.push_str(&format!(" Not copied: {list}."));
            }
            note.push(line);
            said.push(format!(
                "ocgen copied this project's Claude config ({} files) into the worktree {wt}{}.",
                f.copied,
                if f.failed.is_empty() {
                    String::new()
                } else {
                    format!("; {} could not be copied", f.failed.len())
                }
            ));
        }
        let out = serde_json::json!({
            "systemMessage": said.join(" "),
            "hookSpecificOutput": {
                "hookEventName": "PostToolUse",
                "additionalContext": note.join(" "),
            }
        });
        Outcome {
            code: 0,
            stdout: format!("{out}\n"),
            stderr: String::new(),
        }
    }

    /// PostToolUse (Agent) and Stop: tell the lead about the agents the loop
    /// guard released unresolved in its session. The release itself only warns
    /// the user (`systemMessage`), and a worker's last message still states its
    /// confidence, so the lead would take the work as done. After an Agent call
    /// every release not yet noted goes in as context; a background worker
    /// returns before it stops, so its release waits for the end of the turn,
    /// where every release not yet named there holds the stop once. Each is
    /// recorded before it is told, in the session's loop-guard folder (gone when
    /// the session ends), so none is told twice through one channel and no stop
    /// is held twice for it.
    fn escalations_report(&self) -> Outcome {
        if self.probe() {
            return Outcome::allow();
        }
        let sid = safe(&self.field("session_id"));
        if sid.is_empty() {
            return Outcome::allow();
        }
        let stop = self.field("hook_event_name") == "Stop";
        let dir = self.project().join(".claude/loop-guard");
        let log = fs::read_to_string(dir.join("escalations.md")).unwrap_or_default();
        let record = dir.join(&sid).join(if stop {
            "escalations-reported"
        } else {
            "escalations-noted"
        });
        let told = fs::read_to_string(&record).unwrap_or_default();
        let new: Vec<&str> = log
            .lines()
            .map(|l| l.trim_end_matches('\r'))
            .filter(|l| released_in(l, &sid) && !told.lines().any(|t| t == *l))
            .collect();
        if new.is_empty() {
            return Outcome::allow();
        }
        // Recorded first: a stop that comes back passes. Unrecorded, the stop
        // could be held for good, so nothing is told.
        use std::io::Write as _;
        let recorded = fs::create_dir_all(dir.join(&sid)).is_ok()
            && fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&record)
                .and_then(|mut f| f.write_all(format!("{}\n", new.join("\n")).as_bytes()))
                .is_ok();
        if !recorded {
            return Outcome::allow();
        }
        let text = format!(
            "ocgen: the loop guard made {} release(s) in this session, UNRESOLVED: the agent's \
             gate never passed, whatever its last message says.\n{}\n\nTreat that work as \
             unverified: don't present it as done, name each one as unresolved in your report, \
             and review a branch named here before you merge it.",
            new.len(),
            new.join("\n")
        );
        if !stop {
            return post_tool_note(text);
        }
        let reason = format!(
            "{text} If you already said so, or you are waiting for the user, say so in one line \
             and stop."
        );
        let out = serde_json::json!({ "decision": "block", "reason": reason });
        Outcome {
            code: 0,
            stdout: format!("{out}\n"),
            stderr: String::new(),
        }
    }

    /// The folder this session works in: the event's `cwd`, else the project's.
    fn cwd(&self) -> PathBuf {
        match self.field("cwd") {
            c if !c.is_empty() => PathBuf::from(c),
            _ => self.project(),
        }
    }

    /// Where this session's staged notes live: one folder per repository and
    /// session, so worktrees of one repository share the key.
    fn notes_staging(&self, repo: &Path) -> PathBuf {
        self.home()
            .join(".claude/ocgen/worktree-notes")
            .join(crate::approval::project_key(repo))
            .join(safe(&self.field("session_id")))
    }

    fn stage_worktree_notes(&self) -> Outcome {
        let cwd = self.cwd();
        // The main checkout's own session isn't in a linked worktree.
        let Some(Linked { wt, main, name }) = linked_worktree(&cwd, &self.project()) else {
            return Outcome::allow();
        };
        let mut carry = Vec::new();
        for dir in WORKTREE_NOTE_DIRS {
            for rel in note_files(&wt, dir) {
                if let Some(dest) = note_destination(&wt.join(&rel), &main, &rel, &name) {
                    carry.push((rel, dest));
                }
            }
        }
        if carry.is_empty() {
            return Outcome::allow();
        }
        if !self.probe() {
            let staging = self.notes_staging(&cwd);
            let _ = fs::remove_dir_all(&staging);
            for (rel, dest) in &carry {
                let to = staging.join("files").join(dest);
                let copied = to.parent().is_some_and(|d| fs::create_dir_all(d).is_ok())
                    && fs::copy(wt.join(rel), &to).is_ok();
                if !copied {
                    let _ = fs::remove_dir_all(&staging);
                    return Outcome {
                        code: 0,
                        stdout: String::new(),
                        stderr: format!(
                            "worktree-notes: could not stage {rel}; the worktree's notes are not copied\n"
                        ),
                    };
                }
            }
            let _ = fs::write(staging.join("target"), crate::paths::for_shell(&main));
        }
        const SHOWN: usize = 8;
        let mut list = carry
            .iter()
            .take(SHOWN)
            .map(|(rel, dest)| {
                if rel == dest {
                    rel.clone()
                } else {
                    format!("{rel} (as {dest})")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        if carry.len() > SHOWN {
            list.push_str(&format!(" and {} more", carry.len() - SHOWN));
        }
        let reason = format!(
            "Removing this worktree deletes {} note file(s) the main checkout doesn't have: {list}. \
             Approve to copy them into the main checkout ({}) and remove the worktree; a note the \
             main checkout has in another version is kept and the worktree's is saved beside it. \
             Deny to keep the worktree and its notes.",
            carry.len(),
            crate::paths::for_shell(&main)
        );
        let out = serde_json::json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "ask",
                "permissionDecisionReason": reason,
            }
        });
        Outcome {
            code: 0,
            stdout: format!("{out}\n"),
            stderr: String::new(),
        }
    }

    fn land_worktree_notes(&self) -> Outcome {
        let staging = self.notes_staging(&self.cwd());
        let Ok(target) = fs::read_to_string(staging.join("target")) else {
            return Outcome::allow();
        };
        let main = PathBuf::from(target.trim());
        let files = staging.join("files");
        let mut copied = Vec::new();
        for rel in note_files(&files, "") {
            // A note written in the main checkout since: kept, the copy beside it.
            let name = "worktree";
            let Some(dest) = note_destination(&files.join(&rel), &main, &rel, name) else {
                continue;
            };
            let to = main.join(&dest);
            if to.parent().is_some_and(|d| fs::create_dir_all(d).is_ok())
                && fs::copy(files.join(&rel), &to).is_ok()
            {
                copied.push(dest);
            }
        }
        let _ = fs::remove_dir_all(&staging);
        if copied.is_empty() {
            return Outcome::allow();
        }
        post_tool_note(format!(
            "Copied {} note file(s) from the removed worktree into the main checkout: {}.",
            copied.len(),
            copied.join(", ")
        ))
    }

    /// PostToolUse (Edit|Write): run the formatter in the project directory — or,
    /// for a file in another worktree of its repository (a worktree-isolated
    /// worker's own), in the project's folder there — in the sandbox when the
    /// project's is on.
    fn format(&self) -> Outcome {
        let cmd = self.env("OCGEN_FORMAT_CMD").trim();
        if cmd.is_empty() {
            return Outcome::allow();
        }
        let root = self.edit_root();
        let mut run = match self.project_command(cmd, &root) {
            Ok(run) => run,
            Err(why) => {
                return Outcome {
                    code: 0,
                    stdout: String::new(),
                    stderr: format!("format hook: '{cmd}' not run: {why}\n"),
                }
            }
        };
        let out = run.current_dir(&root).output();
        if out.as_ref().is_ok_and(|o| o.status.success()) {
            Outcome::allow()
        } else {
            // Never blocks: a failing formatter is reported, not fatal — with
            // what the sandbox said, if it said anything.
            let said: String = out
                .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
                .unwrap_or_default()
                .lines()
                .filter(|l| l.starts_with("ocgen sandbox:"))
                .map(|l| format!("{l}\n"))
                .collect();
            Outcome {
                code: 0,
                stdout: String::new(),
                stderr: format!("format hook: '{cmd}' failed (ignored)\n{said}"),
            }
        }
    }

    /// Where to format after an edit: the project directory, unless the edited
    /// file is in another worktree of the project's repository (a
    /// worktree-isolated worker's) — then the project's folder in that worktree.
    /// A file in an unrelated repository is not formatted there.
    fn edit_root(&self) -> PathBuf {
        let project = self.project();
        let file = self
            .json
            .pointer("/tool_input/file_path")
            .and_then(Value::as_str)
            .unwrap_or("");
        let drive = file.as_bytes().get(1) == Some(&b':');
        let file = match Path::new(file) {
            p if file.is_empty() || p.is_absolute() || drive => p.to_path_buf(),
            p => project.join(p),
        };
        let Some((top, inside)) = other_worktree(&file, &project) else {
            return project;
        };
        if inside.is_dir() {
            inside
        } else {
            top
        }
    }

    /// PreToolUse (WebFetch): the WebFetch guard — https:// only, and only to a
    /// trusted documentation site (`OCGEN_WEBFETCH_DOMAINS`, space-separated; a
    /// leading `*.` trusts every subdomain, not the bare domain). An empty or unset
    /// list trusts nothing; an unreadable URL is blocked (fail closed).
    fn https_only_fetch(&self) -> Outcome {
        let url = self
            .json
            .pointer("/tool_input/url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_start();
        let lower = url.to_ascii_lowercase();
        let Some(rest) = lower.strip_prefix("https://") else {
            return Outcome::block(if lower.starts_with("http://") {
                let rest = url.split_once("://").map_or(url, |(_, r)| r);
                format!("Blocked: plain http:// is not allowed for WebFetch in this project — fetch https://{rest} instead, or skip the page if it has no HTTPS version.\n")
            } else if lower.is_empty() {
                "Blocked: could not read the WebFetch URL, so it can't be checked against the trusted documentation sites.\n".to_string()
            } else {
                "Blocked: only https:// URLs may be fetched in this project.\n".to_string()
            });
        };
        // The host part (up to path/query/fragment) must be a plain host name with
        // an optional port. Anything else — a user part, a backslash (a path
        // separator to WHATWG parsers, so `evil.com\@docs.rs` goes to evil.com),
        // %-escapes, whitespace, non-ASCII — could be read differently by the
        // fetcher than here, so it is blocked rather than parsed.
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let (host, port) = authority.split_once(':').unwrap_or((authority, "1"));
        let plain = !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
            && !port.is_empty()
            && port.bytes().all(|b| b.is_ascii_digit());
        if !plain {
            return Outcome::block(
                "Blocked: the URL's host must be a plain host name (letters, digits, dots, hyphens) with an optional port — no user@ part, backslash, %-escape or spaces. Fetch https://<host>/<path> instead, or skip it.\n".to_string(),
            );
        }
        let host = host.strip_suffix('.').unwrap_or(host);
        let list = self.env("OCGEN_WEBFETCH_DOMAINS");
        if list.trim().is_empty() {
            return Outcome::block(format!(
                "Blocked: no documentation sites are trusted in this project, so WebFetch is off. Ask the user to trust one with `ocgen edit docs --trust {host}`, or skip it.\n"
            ));
        }
        let trusted = list.split_whitespace().any(|d| {
            let d = d.to_ascii_lowercase();
            match d.strip_prefix('*') {
                Some(suffix) if suffix.starts_with('.') => {
                    host.ends_with(suffix) && host != &suffix[1..]
                }
                _ => host == d,
            }
        });
        if trusted {
            Outcome::allow()
        } else {
            Outcome::block(format!(
                "Blocked: {host} is not a trusted documentation site for this project (trusted: {list}). Ask the user to trust it with `ocgen edit docs --trust {host}`, or skip it.\n"
            ))
        }
    }

    /// PreToolUse (Bash): drop a leading `cd` into the folder Claude is already
    /// in. It changes nothing, but after a `cd` Claude Code can't tell where
    /// relative paths point, so under `blockReadsOutsideWorkingDirectories` every
    /// such command asks. Claude Code only skips a `cd` spelled exactly like its
    /// working directory; this also matches a trailing `/` and the resolved path,
    /// and on Windows (or under Git Bash) `C:\` vs `C:/` vs `/c/` and case. The
    /// shorter command goes back as `updatedInput` and is permission-checked as
    /// usual — never decided here.
    fn drop_noop_cd(&self) -> Outcome {
        let Some(input) = self.json.get("tool_input").filter(|v| v.is_object()) else {
            return Outcome::allow();
        };
        let cmd = input.get("command").and_then(Value::as_str).unwrap_or("");
        let re = regex::Regex::new(NOOP_CD_RE).expect("NOOP_CD_RE compiles");
        let Some(m) = re.captures(cmd) else {
            return Outcome::allow();
        };
        let target = ["dq", "sq", "bare"]
            .iter()
            .find_map(|g| m.name(g))
            .map_or("", |t| t.as_str());
        let cwd = match self.field("cwd") {
            c if !c.is_empty() => c.to_string(),
            _ => self.env("CLAUDE_PROJECT_DIR").to_string(),
        };
        // Windows path forms only where they mean Windows paths: on a Unix
        // filesystem `/w/App` is not `/w/app`, and `/x/…` is a folder, not a drive.
        let windows =
            cfg!(windows) || !self.env("MSYSTEM").is_empty() || self.env("OS") == "Windows_NT";
        if !same_folder(target, &cwd, windows) {
            return Outcome::allow();
        }
        let mut up = input.clone();
        up["command"] = Value::String(m["rest"].to_string());
        let out = serde_json::json!({
            "hookSpecificOutput": { "hookEventName": "PreToolUse", "updatedInput": up }
        });
        Outcome {
            code: 0,
            stdout: format!("{out}\n"),
            stderr: String::new(),
        }
    }

    /// PostToolUse (Write|Edit|MultiEdit): when an /inquire ledger was written,
    /// render its HTML view and show it (refresh an open tab, else open one), and
    /// remember it as the session's. A /recap report and an /intent reading
    /// copy get their read-only page the same way, opened once as a file; the
    /// /workstreams board's is live, through the viewer for its folder. Never
    /// blocks — the document is already written; problems are one stderr line.
    ///
    /// A /brief brief (`.claude/briefs/<slug>.md`) has no static page: its
    /// write opens its live page in the browser editor, under the coverage
    /// strip, and makes it the session's brief ([`crate::notes::brief`]). One
    /// written under a name that is no slug gets no page: Claude is told to
    /// rename it. A brief changes outside Claude's own writes too — the page's
    /// save, a Bash command — so the hook watches the briefs folder
    /// (FileChanged, in the folders it names at SessionStart and CwdChanged:
    /// [`watch_paths`], the same list `intent-draft` names) and remembers the
    /// brief changed.
    ///
    /// UserPromptSubmit: the word `note` or `notes`, sent on its own, opens the
    /// ledger there is — or, with several, their list, with the one this session
    /// wrote last selected — and tells Claude what happened; `brief` opens the
    /// session's brief, else the only one, else their list. A word is answered
    /// when the project's state turns its skill on; without a readable state
    /// `note` and `notes` are answered and `brief` is left alone
    /// ([`Self::notes_word`]). Any other prompt passes untouched.
    fn inquire_notes(&self) -> Outcome {
        use crate::notes;
        let event = self.field("hook_event_name");
        if event == "Stop" || event == "SubagentStop" {
            return self.versions_stop(&event);
        }
        match event.as_str() {
            "FileChanged" => {
                if self.field("event") != "unlink" {
                    self.remember_brief(&self.field("file_path"));
                }
                return Outcome::allow();
            }
            "SessionStart" | "CwdChanged" => return self.watch_paths_answer(&event),
            _ => {}
        }
        if self.is_prompt_event() {
            return self.notes_word();
        }
        let path = self
            .json
            .pointer("/tool_input/file_path")
            .and_then(Value::as_str)
            .unwrap_or("");
        let note = |msg: String| Outcome {
            code: 0,
            stdout: String::new(),
            stderr: format!("inquire-notes: {msg}\n"),
        };
        if path.is_empty() {
            return Outcome::allow();
        }
        let md = match Path::new(path) {
            p if p.is_absolute() => p.to_path_buf(),
            p => self.project().join(p),
        };
        // A ledger, a recap report or a reading copy, in any language — or an
        // intent file, whose reading copies follow it.
        let root = self.project();
        let local = notes::versions::classify(&md);
        let written_here = local.is_some();
        let doc = local.or_else(|| {
            relative_to(&md, &root).and_then(|rel| notes::versions::intent_doc(&root, &rel))
        });
        let Some(doc) = doc else {
            // A brief under a name that is no slug gets no page, and nothing
            // can hand it off: Claude renames it (the skill acts on context).
            if let Some(stem) = misnamed_brief(path) {
                let dir = md.parent().unwrap_or(root.as_path());
                let project = crate::render::Project::load_state(&root).ok();
                return post_tool_note(rename_brief_note(path, &stem, dir, project.as_ref()));
            }
            return match notes::ledger_target(path) {
                notes::Target::BadSlug => note(format!(
                    "{path} has no HTML view — name ledgers with a lowercase-hyphen slug (e.g. request-flow.md)"
                )),
                _ => Outcome::allow(),
            };
        };
        let owner = notes::versions::owner(&self.field("session_id"), &self.field("agent_id"));
        let fell = if self.probe() {
            Vec::new()
        } else {
            notes::versions::touch(&doc, owner.as_deref())
        };
        let f = &doc.family;
        // A brief: no static page, no language version; its live page opens.
        if f.kind == notes::versions::Kind::Brief {
            return self.brief_written(&md, &f.dir, &root);
        }
        let first = f.local.first().is_some_and(|l| *l == doc.language);
        // This project's ledger: the session's now. A probe changes nothing.
        if f.kind == notes::versions::Kind::Ledger
            && !self.probe()
            && md.is_file()
            && relative_to(&f.dir, &root).as_deref() == Some(notes::DIR)
        {
            notes::remember(&f.dir, &self.field("session_id"), &f.base);
        }
        let tell = |problem: Option<String>| {
            let mut out = match problem {
                Some(msg) => note(msg),
                None => Outcome::allow(),
            };
            if !fell.is_empty() {
                let context = versions_note(&doc, &fell, &root);
                let json = serde_json::json!({
                    "hookSpecificOutput": { "hookEventName": "PostToolUse", "additionalContext": context }
                });
                out.stdout = format!("{json}\n");
            }
            out
        };
        // Every version's page: the one written, and the others' switches.
        if written_here {
            if let Err(e) = notes::render_file(&md) {
                return tell(Some(format!("could not render the HTML view: {e:#}")));
            }
        }
        notes::render_family(&doc);
        if doc.orphan || !written_here {
            return tell(None);
        }
        let written = md
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let shown = match f.kind {
            // The answer language's page opens (or refreshes); the others'
            // tabs only refresh, so a write never opens two.
            notes::versions::Kind::Ledger => {
                let others: Vec<String> = notes::versions::status(f)
                    .iter()
                    .filter(|v| v.exists)
                    .filter_map(|v| f.stem(&v.language))
                    .filter(|s| !first || *s != written)
                    .collect();
                notes::refresh_pages(&f.dir, &others, self.env);
                if first {
                    notes::show(&md, self.env, false)
                } else {
                    Ok(notes::Shown::Off)
                }
            }
            // A reading copy opens beside its intent file in the live viewer,
            // which links the two.
            notes::versions::Kind::Copy if first => {
                match f.source.as_deref().and_then(Path::file_stem) {
                    Some(stem) => {
                        let page = format!(
                            "{}.{}",
                            stem.to_string_lossy(),
                            notes::versions::suffix(&doc.language)
                        );
                        notes::intents::show_copy(&root, &md, &page, self.env)
                    }
                    None => notes::show_file_page(&md, self.env, false),
                }
            }
            // The board's page is live through the viewer for its folder, or
            // a file once without one.
            notes::versions::Kind::Board => notes::board::show(&md, self.env, false),
            _ if first => notes::show_file_page(&md, self.env, false),
            _ => Ok(notes::Shown::Off),
        };
        match shown {
            Ok(_) => tell(None),
            Err(e) => tell(Some(format!("could not show the HTML view: {e:#}"))),
        }
    }

    /// PostToolUse: a /brief brief `md` (in `dir`, the project's briefs folder
    /// when `dir` is `.claude/briefs` under `root`) was written. It is the
    /// session's brief now — not on a probe — and its live page opens, or the
    /// tab showing it is told. Never blocks: the brief is written; a page that
    /// can't be shown is one stderr line, and without a viewer to run the hook
    /// stays silent (the next write tries again).
    fn brief_written(&self, md: &Path, dir: &Path, root: &Path) -> Outcome {
        use crate::notes::brief;
        if !self.probe() && md.is_file() && relative_to(dir, root).as_deref() == Some(brief::DIR) {
            if let Some(slug) = md.file_stem().and_then(|s| s.to_str()) {
                brief::remember(dir, &self.field("session_id"), slug);
            }
        }
        match brief::show(md, self.env, false) {
            Ok(_) => Outcome::allow(),
            Err(e) => Outcome {
                code: 0,
                stdout: String::new(),
                stderr: format!("inquire-notes: could not show the brief's page: {e:#}\n"),
            },
        }
    }

    /// Remember the brief at `path` (absolute, or relative to the project) as
    /// this session's, if it is one of this project's: `.claude/briefs/<slug>.md`
    /// and a file. Anything else — a draft, the folder's own records, a name
    /// that is no slug — changes nothing, nor does a probe.
    fn remember_brief(&self, path: &str) {
        use crate::notes::brief;
        if path.is_empty() || self.probe() {
            return;
        }
        let root = self.project();
        let file = match Path::new(path) {
            p if p.is_absolute() => p.to_path_buf(),
            p => root.join(p),
        };
        let Some(rel) = relative_to(&file, &root) else {
            return;
        };
        if !file.is_file() {
            return;
        }
        if let Some(slug) = brief::brief_target(&format!("/{rel}")) {
            if rel == format!("{}/{slug}.md", brief::DIR) {
                brief::remember(&root.join(brief::DIR), &self.field("session_id"), &slug);
            }
        }
    }

    /// Stop / SubagentStop: a turn — or a subagent — that leaves a document's
    /// other language version behind is sent back once to write it, once per
    /// debt (kept in the version record, not in `stop_hook_active`, which every
    /// Stop hook shares). When it stops again anyway, a session's versions are
    /// left behind (their pages say so); a subagent's pass to its session,
    /// whose own end is held once.
    fn versions_stop(&self, event: &str) -> Outcome {
        use crate::notes::versions;
        if self.probe() {
            return Outcome::allow();
        }
        let root = self.project();
        let session = self.field("session_id");
        let agent = if event == "SubagentStop" {
            self.field("agent_id")
        } else {
            String::new()
        };
        // A subagent with no id can't be told from its session: never hold it
        // for what the session owes.
        if event == "SubagentStop" && agent.is_empty() {
            return Outcome::allow();
        }
        let Some(owner) = versions::owner(&session, &agent) else {
            return Outcome::allow();
        };
        let owed = versions::owed(&root, &owner);
        if owed.is_empty() {
            versions::end_turn(&root, &owner);
            return Outcome::allow();
        }
        if !versions::hold(&root, &owner) {
            let to = (event == "SubagentStop").then_some(session.as_str());
            versions::pass(&root, &owner, to);
            versions::end_turn(&root, &owner);
            return Outcome::allow();
        }
        let list: Vec<String> = owed
            .iter()
            .map(|o| {
                let path = o
                    .path
                    .as_deref()
                    .and_then(|p| relative_to(p, &root))
                    .unwrap_or_default();
                let why = if o.missing {
                    "not written yet"
                } else {
                    "behind another version"
                };
                format!("- {path} ({}): {why}", o.doc.language)
            })
            .collect();
        let reason = format!(
            "ocgen: this project keeps each local document in both of its languages, and these \
             versions are still owed:\n{}\n\n{}\n\nIf your background ledger helper is still \
             writing one, wait for it. If the change concerned one language only, say so in one \
             line and finish.",
            list.join("\n"),
            VERSION_RULES
        );
        let out = serde_json::json!({ "decision": "block", "reason": reason });
        Outcome {
            code: 0,
            stdout: format!("{out}\n"),
            stderr: String::new(),
        }
    }

    /// Whether the event is a prompt (UserPromptSubmit, or an event that carries
    /// a prompt and names none).
    fn is_prompt_event(&self) -> bool {
        match self.field("hook_event_name").as_str() {
            "UserPromptSubmit" => true,
            "" => self.json.get("prompt").is_some() && self.json.get("tool_input").is_none(),
            _ => false,
        }
    }

    /// What a UserPromptSubmit hook answers a word with: `answer`, shown to the
    /// user, while the prompt goes no further — no turn is spent on a word that
    /// only opens a page.
    fn prompt_answer(answer: String) -> Outcome {
        let out = serde_json::json!({
            "decision": "block",
            "reason": answer,
            "hookSpecificOutput": {
                "hookEventName": "UserPromptSubmit",
                "suppressOriginalPrompt": true
            }
        });
        Outcome {
            code: 0,
            stdout: format!("{out}\n"),
            stderr: String::new(),
        }
    }

    /// `note` or `notes` sent alone: open the ledger, or their list; `brief`
    /// sent alone: the session's brief, or the only one, or their list. One
    /// prompt group serves every word, so each is answered only when the
    /// project's state turns its skill on (`note` with /inquire or reading
    /// copies, `brief` with /brief): in a project whose skill is off the word
    /// reaches Claude as typed. Without a readable state (a repository the
    /// hooks reach from a plugin) `note` is answered, as it was before `brief`
    /// rode on this hook, and `brief` is left alone: nothing says its skill is
    /// on.
    fn notes_word(&self) -> Outcome {
        use crate::notes::{self, brief};
        let prompt = self.field("prompt");
        let is_brief = brief::is_prompt(&prompt);
        if !is_brief && !notes::is_prompt(&prompt) {
            return Outcome::allow();
        }
        let project = crate::render::Project::load_state(&self.project()).ok();
        if is_brief {
            if !project.as_ref().is_some_and(|p| p.brief_enabled()) {
                return Outcome::allow();
            }
            return Self::prompt_answer(self.brief_word());
        }
        if !project.as_ref().is_none_or(|p| p.opens_notes_word()) {
            return Outcome::allow();
        }
        let word = prompt.trim().to_ascii_lowercase();
        let dir = self.project().join(notes::DIR);
        let all = notes::ledgers(&dir);
        let answer = match all.as_slice() {
            [] => format!(
                "`{word}`: there are no /inquire notes in {}/ yet, so nothing was opened — \
                 /inquire starts one.",
                notes::DIR
            ),
            [md] => self.open_ledger(md, &word),
            _ => self.open_ledger_list(&dir, &word, all.len()),
        };
        Self::prompt_answer(answer)
    }

    /// The one ledger there is, opened: what to tell the user.
    fn open_ledger(&self, md: &Path, word: &str) -> String {
        use crate::notes::{self, Shown};
        let rel = format!(
            "{}/{}",
            notes::DIR,
            md.file_name().unwrap_or_default().to_string_lossy()
        );
        let terminal = "`ocgen notes open` in a terminal opens it in your browser";
        let shown = notes::render_file(md).and_then(|_| notes::show(md, self.env, true));
        match shown {
            Ok(Shown::Off) => format!(
                "`{word}`: opening a browser is switched off here (OCGEN_NOTES_OPEN=0). The \
                 /inquire note is {rel}; {terminal}."
            ),
            Ok(Shown::Reloaded(_) | Shown::Pending) => format!(
                "`{word}`: the /inquire note {rel} is already open in a tab of your browser, and \
                 ocgen refreshed it."
            ),
            Ok(_) => format!("`{word}`: ocgen opened the /inquire note {rel} in your browser."),
            Err(e) => format!(
                "`{word}`: ocgen could not open the /inquire note {rel} in your browser ({e:#}); \
                 {terminal}."
            ),
        }
    }

    /// Several ledgers: their list, opened with this session's ledger selected —
    /// what to tell the user.
    fn open_ledger_list(&self, dir: &Path, word: &str, count: usize) -> String {
        use crate::notes::{self, draft, Shown};
        let mine = notes::session_ledger(dir, &self.field("session_id"));
        let rel = mine.as_ref().map(|s| format!("{}/{s}.md", notes::DIR));
        match notes::show_list(dir, mine.as_deref(), self.env, true) {
            Ok(Shown::Off) => format!(
                "`{word}`: opening a browser is switched off here (OCGEN_NOTES_OPEN=0). \
                 `ocgen notes open <topic>` in a terminal opens one of the {count} /inquire notes \
                 in {}/{}.",
                notes::DIR,
                rel.as_ref()
                    .map(|r| format!("; the one this session last wrote is {r}"))
                    .unwrap_or_default()
            ),
            Ok(Shown::Reloaded(_) | Shown::Pending) => format!(
                "`{word}`: the list of {count} /inquire notes is already open in a tab of your \
                 browser, and ocgen moved it {}. Pick the note there.",
                match &rel {
                    Some(r) => format!("to {r}, the note this session last wrote"),
                    None => "to its first page (this session hasn't written a note)".to_string(),
                }
            ),
            Ok(_) => format!(
                "`{word}`: ocgen opened the list of {count} /inquire notes in {}/ in your browser \
                 ({} a page, newest first), {}. Pick the one to read there.",
                notes::DIR,
                draft::PER_PAGE,
                match &rel {
                    Some(r) => format!("with {r} — the note this session last wrote — selected"),
                    None => "with none selected (this session hasn't written a note)".to_string(),
                }
            ),
            Err(e) => format!(
                "`{word}`: ocgen could not open the list of /inquire notes in your browser \
                 ({e:#}); `ocgen notes open <topic>` in a terminal opens one."
            ),
        }
    }

    /// `brief` sent alone: open the brief this session wrote last, else the
    /// only one, else their list — what to tell the user. Every answer names
    /// the files the folder can't show and ends by saying how to send the word
    /// itself to Claude: typed alone, it only opens the page.
    fn brief_word(&self) -> String {
        use crate::notes::brief;
        let dir = self.project().join(brief::DIR);
        let all = brief::briefs(&dir);
        let mine = brief::session_brief(&dir, &self.field("session_id"));
        let mut answer = match (mine, all.as_slice()) {
            (_, []) => format!(
                "`{}`: there are no briefs in {}/ yet, so nothing was opened — /brief writes one.",
                brief::WORD,
                brief::DIR
            ),
            (Some(slug), _) => self.open_brief(&dir.join(format!("{slug}.md"))),
            (None, [md]) => self.open_brief(md),
            (None, _) => self.open_brief_list(&dir, all.len()),
        };
        // A file that can't name a brief is left out of everything: say so.
        let skipped = brief::skipped(&dir);
        if !skipped.is_empty() {
            answer.push_str(&format!(
                " Also: {} in {}/ get no page, their names being no slug ({}); rename them to \
                 continue them.",
                skipped.join(", "),
                brief::DIR,
                brief::NAME_RULE
            ));
        }
        format!(
            "{answer} A word typed alone opens the page; \
             to send the word to Claude, write it in a sentence."
        )
    }

    /// One sentence on how far brief `md` is: its target and status, how many
    /// of the target's sections are covered, thin or missing, and how many
    /// items the dry run left open — words, never codes. Empty when the file
    /// can't be read.
    fn brief_coverage(md: &Path) -> String {
        use crate::notes::brief::{self, Status};
        let Ok(text) = fs::read_to_string(md) else {
            return String::new();
        };
        let b = brief::parse(&text);
        let c = brief::coverage(&b);
        let n = c.counts();
        let target = match b.target {
            Some(t) => format!("for /{}", t.word()),
            None => "with no target yet".to_string(),
        };
        let status = match b.status {
            Status::Draft => "status draft".to_string(),
            Status::Ready => "status ready".to_string(),
            Status::Other if !b.status_raw.is_empty() => format!("status {}", b.status_raw),
            Status::Other => "no status line".to_string(),
        };
        format!(
            " Coverage {target}, {status}: {} of {} sections covered, {} thin, {} missing, {} \
             open.",
            n.covered,
            c.cells.len(),
            n.thin,
            n.missing,
            c.open
        )
    }

    /// The brief to show, opened in the editor: what to tell the user.
    fn open_brief(&self, md: &Path) -> String {
        use crate::notes::{brief, Shown};
        let rel = format!(
            "{}/{}",
            brief::DIR,
            md.file_name().unwrap_or_default().to_string_lossy()
        );
        let word = brief::WORD;
        let again = "type `brief` again once it can, or run /brief, which shows the page after \
                     each write";
        let answer = match brief::show(md, self.env, true) {
            Ok(Shown::Off) => format!(
                "`{word}`: opening a browser is switched off here (OCGEN_NOTES_OPEN=0). The brief \
                 is {rel}; /brief continues it from the file."
            ),
            Ok(Shown::Reloaded(_) | Shown::Pending) => {
                format!("`{word}`: the brief {rel} is already open in a tab of your browser.")
            }
            Ok(_) => format!(
                "`{word}`: ocgen opened the brief {rel} in your browser, where you can edit it \
                 under its coverage strip and save it to that file; /brief continues the \
                 interview from the file."
            ),
            Err(e) => format!(
                "`{word}`: ocgen could not open the brief {rel} in your browser ({e:#}); {again}."
            ),
        };
        format!("{answer}{}", Self::brief_coverage(md))
    }

    /// Several briefs, none this session's (a session that wrote one gets that
    /// brief, not the list: [`Self::brief_word`]): their list, opened on its
    /// first page with none selected — what to tell the user.
    fn open_brief_list(&self, dir: &Path, count: usize) -> String {
        use crate::notes::{brief, draft, Shown};
        let word = brief::WORD;
        let none = "this session hasn't written a brief";
        match brief::show_list(dir, None, self.env, true) {
            Ok(Shown::Off) => format!(
                "`{word}`: opening a browser is switched off here (OCGEN_NOTES_OPEN=0). There are \
                 {count} briefs in {}/, and {none}; /brief with no argument lists them to pick \
                 one.",
                brief::DIR
            ),
            Ok(Shown::Reloaded(_) | Shown::Pending) => format!(
                "`{word}`: the list of {count} briefs is already open in a tab of your browser, \
                 and ocgen moved it to its first page ({none}). Pick the brief there."
            ),
            Ok(_) => format!(
                "`{word}`: ocgen opened the list of {count} briefs in your browser ({} a page, \
                 newest first), with none selected ({none}). Pick the one to open there, in the \
                 browser editor.",
                draft::PER_PAGE
            ),
            Err(e) => format!(
                "`{word}`: ocgen could not open the list of briefs in your browser ({e:#}); type \
                 `brief` again once it can, or run /brief with no argument, which lists them."
            ),
        }
    }

    /// UserPromptSubmit: the word `draft`, sent on its own, opens the draft (an
    /// issue's or a pull request's) in the browser editor — or, with several, their list, with
    /// the one this session wrote last selected — from here, outside the Bash
    /// sandbox, where a local server can start, and answers the user in place of
    /// the prompt. Any other prompt passes untouched.
    ///
    /// The project's intent prefix in lowercase (`adr`), sent on its own, does
    /// the same for its intent files ([`crate::notes::intents`]): the one there
    /// is, read-only, or their list.
    ///
    /// A draft or an intent file this session writes becomes its own
    /// ([`crate::notes::draft::remember`]): after a write (PostToolUse
    /// Write|Edit|MultiEdit), and on a change Claude Code's file watcher sees
    /// (FileChanged) — one a Bash command makes, whatever the command. It
    /// watches the folders this hook names when the session starts, and again
    /// when the session's folder changes, which drops them (SessionStart,
    /// CwdChanged): every folder the project watches ([`watch_paths`]), the
    /// briefs' included, the same list `inquire-notes` names. A brief's change
    /// is that hook's: this one records nothing for it. Never blocks a tool.
    fn intent_draft(&self) -> Outcome {
        use crate::notes::draft;
        match self.field("hook_event_name").as_str() {
            "PostToolUse" => {
                let path = self
                    .json
                    .pointer("/tool_input/file_path")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                self.remember_draft(path);
                return Outcome::allow();
            }
            "FileChanged" => {
                if self.field("event") != "unlink" {
                    self.remember_draft(&self.field("file_path"));
                }
                return Outcome::allow();
            }
            event @ ("SessionStart" | "CwdChanged") => return self.watch_paths_answer(event),
            _ => {}
        }
        let prompt = self.field("prompt");
        if !draft::is_prompt(&prompt) {
            return self
                .intents_word(&prompt)
                .map_or_else(Outcome::allow, Self::prompt_answer);
        }
        let dir = self.project().join(draft::DIR);
        let all = draft::drafts(&dir);
        let answer = match all.as_slice() {
            [] => format!(
                "`{}`: there is no draft in {}/ yet, so nothing was opened — /intent and \
                 /review-intent write one when they draft a GitHub issue, and Claude writes one for \
                 each pull request or issue it drafts.",
                draft::WORD,
                draft::DIR
            ),
            [md] => self.open_draft(md),
            _ => self.open_draft_list(&dir, all.len()),
        };
        // A file that can't name a draft is left out of everything: say so.
        let answer = match draft::skipped_note(&dir) {
            Some(skipped) => format!("{answer} Also: {skipped}."),
            None => answer,
        };
        Self::prompt_answer(answer)
    }

    /// SessionStart, CwdChanged: the folders Claude Code's file watcher should
    /// watch ([`watch_paths`]; it watches each with what is in it, and waits
    /// for one that isn't there yet). The one answer both hooks give.
    fn watch_paths_answer(&self, event: &str) -> Outcome {
        let paths: Vec<String> = watch_paths(&self.project())
            .iter()
            .map(|p| crate::paths::plain(p).to_string_lossy().into_owned())
            .collect();
        let out = serde_json::json!({
            "hookSpecificOutput": { "hookEventName": event, "watchPaths": paths }
        });
        Outcome {
            code: 0,
            stdout: format!("{out}\n"),
            stderr: String::new(),
        }
    }

    /// Remember the draft or intent file at `path` (absolute, or relative to
    /// the project) as this session's, if it is one of this project's. A probe
    /// changes nothing.
    fn remember_draft(&self, path: &str) {
        use crate::notes::{draft, intents};
        if path.is_empty() || self.probe() {
            return;
        }
        let root = self.project();
        let file = match Path::new(path) {
            p if p.is_absolute() => p.to_path_buf(),
            p => root.join(p),
        };
        let Some(rel) = relative_to(&file, &root) else {
            return;
        };
        if !file.is_file() {
            return;
        }
        if let Some(slug) = draft::draft_target(&format!("/{rel}")) {
            if rel == format!("{}/{slug}.md", draft::DIR) {
                draft::remember(&root.join(draft::DIR), &self.field("session_id"), &slug);
            }
            return;
        }
        if let Some(stem) = intents::target(&intents::settings(&root), &rel) {
            intents::remember(&root, &self.field("session_id"), &stem);
        }
    }

    /// The project's intent word sent alone: open its intent file, or their
    /// list — what to tell the user. `None` for any other prompt.
    fn intents_word(&self, prompt: &str) -> Option<String> {
        use crate::notes::intents;
        // A prefix is 1–12 letters or digits: anything else isn't the word, and
        // needs no look at the project's state.
        let p = prompt.trim();
        if p.is_empty() || p.len() > 12 || !p.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        let root = self.project();
        let s = intents::settings(&root);
        if !intents::is_prompt(prompt, &s.prefix) {
            return None;
        }
        let word = intents::word(&s.prefix)?;
        let dir = intents::dir(&root, &s);
        let all = intents::files(&dir, &s);
        let answer = match all.as_slice() {
            [] => format!(
                "`{word}`: there is no intent file in {} yet, so nothing was opened — /intent \
                 writes them ({}-<slug>.md).",
                intents::shown_dir(&s),
                s.first_id()
            ),
            [md] => self.open_intent(&root, &s, &word, md),
            _ => self.open_intent_list(&root, &s, &word, all.len()),
        };
        // A file that can't be served is left out of everything: say so.
        Some(match intents::skipped_note(&dir, &s) {
            Some(skipped) => format!("{answer} Also: {skipped}."),
            None => answer,
        })
    }

    /// The one intent file there is, opened read-only: what to tell the user.
    fn open_intent(
        &self,
        root: &Path,
        s: &crate::claude::IntentSettings,
        word: &str,
        md: &Path,
    ) -> String {
        use crate::notes::{intents, Shown};
        let rel = format!(
            "{}{}",
            intents::shown_dir(s),
            md.file_name().unwrap_or_default().to_string_lossy()
        );
        let terminal = "`ocgen adr` in a terminal opens it in your browser";
        // In the answer language, when it has a reading copy in one.
        let stem = md.file_stem().unwrap_or_default().to_string_lossy();
        let copy = match intents::preferred_page(root, &stem) {
            page if page != stem => {
                format!(" (its reading copy, {page}, with a switch to the English file)")
            }
            _ => String::new(),
        };
        match intents::show(root, md, self.env, true) {
            Ok(Shown::Off) => format!(
                "`{word}`: opening a browser is switched off here (OCGEN_NOTES_OPEN=0). The intent \
                 file is {rel}; {terminal}."
            ),
            Ok(Shown::Reloaded(_) | Shown::Pending) => format!(
                "`{word}`: the intent file {rel} is already open in a tab of your browser, and \
                 ocgen refreshed it."
            ),
            Ok(_) => format!(
                "`{word}`: ocgen opened the intent file {rel}{copy} in your browser, read-only."
            ),
            Err(e) => format!(
                "`{word}`: ocgen could not open the intent file {rel} in your browser ({e:#}); \
                 {terminal}."
            ),
        }
    }

    /// Several intent files: their list, opened with this session's selected —
    /// what to tell the user.
    fn open_intent_list(
        &self,
        root: &Path,
        s: &crate::claude::IntentSettings,
        word: &str,
        count: usize,
    ) -> String {
        use crate::notes::{draft, intents, Shown};
        let at = intents::shown_dir(s);
        let mine = intents::session_file(root, s, &self.field("session_id"));
        let rel = mine.as_ref().map(|m| format!("{at}{m}.md"));
        match intents::show_list(root, mine.as_deref(), self.env, true) {
            Ok(Shown::Off) => format!(
                "`{word}`: opening a browser is switched off here (OCGEN_NOTES_OPEN=0). `ocgen adr` \
                 in a terminal opens the list of the {count} intent files in {at} to pick from, and \
                 `ocgen adr <name or number>` opens one{}.",
                rel.as_ref()
                    .map(|r| format!("; the one this session last wrote is {r}"))
                    .unwrap_or_default()
            ),
            Ok(Shown::Reloaded(_) | Shown::Pending) => format!(
                "`{word}`: the list of {count} intent files in {at} is already open in a tab of \
                 your browser, and ocgen moved it {}. Pick the file there.",
                match &rel {
                    Some(r) => format!("to {r}, the intent file this session last wrote"),
                    None => {
                        "to its first page (this session hasn't written an intent file)".to_string()
                    }
                }
            ),
            Ok(_) => format!(
                "`{word}`: ocgen opened the list of {count} intent files in {at} in your browser \
                 ({} a page, highest number first), {}. Pick the one to read there, read-only.",
                draft::PER_PAGE,
                match &rel {
                    Some(r) => {
                        format!("with {r} — the intent file this session last wrote — selected")
                    }
                    None => {
                        "with none selected (this session hasn't written an intent file)".to_string()
                    }
                }
            ),
            Err(e) => format!(
                "`{word}`: ocgen could not open the list of intent files in your browser ({e:#}); \
                 `ocgen adr` in a terminal lists them and `ocgen adr <name or number>` opens one."
            ),
        }
    }

    /// The approvers warning for draft `md`, if it falls short of them.
    fn draft_gaps_warning(md: &Path) -> String {
        use crate::notes::draft;
        let gaps = draft::gaps_of(md);
        if gaps.is_empty() {
            return String::new();
        }
        format!(
            " Also: the draft {} — the project's approvers are now {}; GitHub notifies only the \
             people an issue or pull request @mentions (the page shows the same warning).",
            gaps.describe(),
            draft::approvers_for(md).join(", ")
        )
    }

    /// The one draft there is, opened in the editor: what to tell the user.
    fn open_draft(&self, md: &Path) -> String {
        use crate::notes::{draft, Shown};
        let rel = format!(
            "{}/{}",
            draft::DIR,
            md.file_name().unwrap_or_default().to_string_lossy()
        );
        let word = draft::WORD;
        let kind = draft::kind_label(&rel);
        let terminal = "`ocgen draft` in a terminal opens it in your browser";
        let answer = match draft::show(md, self.env, true) {
            Ok(Shown::Off) => format!(
                "`{word}`: opening a browser is switched off here (OCGEN_NOTES_OPEN=0). The {kind} \
                 is {rel}; {terminal}."
            ),
            Ok(Shown::Reloaded(_) | Shown::Pending) => {
                format!("`{word}`: the {kind} {rel} is already open in a tab of your browser.")
            }
            Ok(_) => format!(
                "`{word}`: ocgen opened the {kind} {rel} in your browser, where you can edit \
                 the raw Markdown and save it to that file, preview it the way GitHub shows it, and \
                 copy it."
            ),
            Err(e) => format!(
                "`{word}`: ocgen could not open the {kind} {rel} in your browser ({e:#}); \
                 {terminal}."
            ),
        };
        format!("{answer}{}", Self::draft_gaps_warning(md))
    }

    /// Several drafts: their list, opened with this session's draft selected —
    /// what to tell the user.
    fn open_draft_list(&self, dir: &Path, count: usize) -> String {
        use crate::notes::{draft, Shown};
        let mine = draft::session_draft(dir, &self.field("session_id"));
        let rel = mine.as_ref().map(|s| format!("{}/{s}.md", draft::DIR));
        let word = draft::WORD;
        let answer = match draft::show_list(dir, mine.as_deref(), self.env, true) {
            Ok(Shown::Off) => format!(
                "`{word}`: opening a browser is switched off here (OCGEN_NOTES_OPEN=0). \
                 `ocgen draft` in a terminal opens the list of the {count} drafts in {}/ to \
                 pick from, and `ocgen draft <name>` opens one{}.",
                draft::DIR,
                rel.as_ref()
                    .map(|r| format!("; the one this session last wrote is {r}"))
                    .unwrap_or_default()
            ),
            Ok(Shown::Reloaded(_) | Shown::Pending) => format!(
                "`{word}`: the list of {count} drafts is already open in a tab of your \
                 browser, and ocgen moved it {}. Pick the draft there.",
                match &rel {
                    Some(r) => format!("to {r}, the draft this session last wrote"),
                    None => "to its first page (this session hasn't written a draft)".to_string(),
                }
            ),
            Ok(_) => format!(
                "`{word}`: ocgen opened the list of {count} drafts in your browser ({} a \
                 page, newest first), {}. Pick the one to open there, in the browser editor.",
                draft::PER_PAGE,
                match &rel {
                    Some(r) => format!("with {r} — the draft this session last wrote — selected"),
                    None => "with none selected (this session hasn't written a draft)".to_string(),
                }
            ),
            Err(e) => format!(
                "`{word}`: ocgen could not open the list of drafts in your browser ({e:#}); \
                 `ocgen draft` in a terminal lists them and `ocgen draft <name>` opens one."
            ),
        };
        let warn = mine
            .map(|s| Self::draft_gaps_warning(&dir.join(format!("{s}.md"))))
            .unwrap_or_default();
        format!("{answer}{warn}")
    }

    /// PostToolUse (Write|Edit|MultiEdit): after a write to a pending /intent file
    /// or a draft (an issue's or a pull request's), check it against the
    /// approvers in the project's state now — not the list the session's /intent
    /// skill was generated with — and tell Claude what is missing, so it fixes
    /// the file before anyone files it.
    /// A draft is also checked for lines wrapped by hand ([`intent::hard_wraps`]):
    /// GitHub shows each newline in an issue or a pull request as a line break.
    /// A follow-up comment's draft (`comment-<slug>.md`) is checked for that
    /// alone: it carries no sign-off.
    /// Never fails a write.
    fn intent_approvers(&self) -> Outcome {
        use crate::intent;
        let path = self
            .json
            .pointer("/tool_input/file_path")
            .and_then(Value::as_str)
            .unwrap_or("");
        if path.is_empty() {
            return Outcome::allow();
        }
        let root = self.project();
        let Ok(project) = crate::render::Project::load_state(&root) else {
            return Outcome::allow();
        };
        let s = &project.claude.intent;
        if !project.claude.workflow.intent {
            return Outcome::allow();
        }
        let file = match Path::new(path) {
            p if p.is_absolute() => p.to_path_buf(),
            p => root.join(p),
        };
        let Some(rel) = relative_to(&file, &root) else {
            return Outcome::allow();
        };
        let Some(kind) = intent::kind(s, &rel) else {
            return Outcome::allow();
        };
        let mut reasons = Vec::new();
        let comment = kind == intent::Kind::Draft && crate::notes::draft::is_comment(&rel);
        if let Some(gaps) = (!s.approvers.is_empty() && !comment)
            .then(|| intent::check_file(&file, &s.approvers))
            .flatten()
        {
            let fix = match kind {
                intent::Kind::Intent => {
                    "Name each one in its Approvers: line and give each a pending line in its Sign-off"
                }
                intent::Kind::Draft => {
                    "Name them in the \"Needs from\" heading with one pending sign-off line each \
                     (`- [ ] @handle — pending`)"
                }
            };
            reasons.push(format!(
                "ocgen: {rel} {} — but this project's approvers are now {} (`ocgen edit intent`; \
                 the list can change while a session runs, so trust this one over your \
                 instructions). {fix}, and drop \"{}\": their @mentions are how GitHub notifies \
                 them. Fix the file now.",
                gaps.describe(),
                s.approvers.join(", "),
                intent::NO_APPROVERS
            ));
        }
        if !comment {
            reasons.extend(self.check_sign_offs(&root, &file, &rel));
        }
        if kind == intent::Kind::Draft {
            let wraps = std::fs::read_to_string(&file)
                .map(|t| intent::hard_wraps(&t))
                .unwrap_or_default();
            if !wraps.is_empty() {
                let at: Vec<String> = wraps.iter().map(usize::to_string).collect();
                reasons.push(format!(
                    "ocgen: {rel} has lines wrapped by hand mid-sentence (lines {}): GitHub shows \
                     every newline in an issue or a pull request as a line break, so they read as broken lines \
                     there. Write each paragraph and each list item on one line, and keep a break \
                     only where the reader should see one (like the **Blocks prod?** and \
                     **Depends on…** lines). Fix the file now.",
                    at.join(", ")
                ));
            }
        }
        if reasons.is_empty() {
            return Outcome::allow();
        }
        let reason = reasons.join("\n\n");
        let out = serde_json::json!({ "decision": "block", "reason": reason });
        Outcome {
            code: 0,
            stdout: format!("{out}\n"),
            stderr: String::new(),
        }
    }

    /// The recorded approvals in `file` that link a GitHub comment, each checked
    /// against the comment itself: its author must be that approver's own login,
    /// on the issue or pull request the link names. Read-only, with the user's gh
    /// login, on the project's own remotes, at most [`SIGN_OFF_CHECKS`] of them.
    /// What it can't check is said to be unconfirmed, never passed.
    fn check_sign_offs(&self, root: &Path, file: &Path, rel: &str) -> Vec<String> {
        if self.probe() {
            return Vec::new();
        }
        let text = std::fs::read_to_string(file).unwrap_or_default();
        let gh = crate::recap::Gh {
            program: self.env("OCGEN_GITHUB_GH").trim().to_string(),
            limit: Duration::from_secs(self.env_num("OCGEN_SIGN_OFF_TIMEOUT", 8)),
        };
        let mut reasons = Vec::new();
        for a in crate::intent::linked_approvals(&text)
            .iter()
            .take(SIGN_OFF_CHECKS)
        {
            if a.handle.contains('/') {
                reasons.push(format!(
                    "ocgen: {rel} records @{}'s approval at {}: a team's sign-off can't be checked \
                     by one comment's author — confirm with the user who signed off for the team.",
                    a.handle, a.link
                ));
                continue;
            }
            match crate::github::read_comment(root, &gh, &a.owner, &a.repo, a.comment) {
                Ok((login, number))
                    if login.eq_ignore_ascii_case(&a.handle) && number == a.number => {}
                Ok((login, number)) if number != a.number => reasons.push(format!(
                    "ocgen: {rel} records @{}'s approval at {}, but that comment is on #{number}, \
                     not #{} (by @{login}). Fix the line, and don't start the work on it.",
                    a.handle, a.link, a.number
                )),
                Ok((login, _)) => reasons.push(format!(
                    "ocgen: {rel} records @{}'s approval at {}, but that comment is by @{login}. \
                     A sign-off counts only from the approver's own login: set the line back to \
                     pending, and don't start the work until @{} approves.",
                    a.handle, a.link, a.handle
                )),
                Err(why) => reasons.push(format!(
                    "ocgen: couldn't check @{}'s approval at {} in {rel} ({why}): treat it as \
                     unconfirmed until the comment is read.",
                    a.handle, a.link
                )),
            }
        }
        reasons
    }

    /// PostToolUse (Write|Edit|MultiEdit): when /recap writes its GitHub request,
    /// look up what's new on the issues and the branches' PRs it names and write
    /// it to `.claude/notes/recap/github.json`, then point Claude there. A hook
    /// runs outside the Bash sandbox, so this one fixed, read-only query uses the
    /// user's own gh login, which the sandbox withholds from Claude's shell. Any
    /// other write passes untouched. Never fails a write.
    fn recap_github(&self) -> Outcome {
        let Some(root) = self.wrote(crate::recap::REQUEST) else {
            return Outcome::allow();
        };
        let gh = crate::recap::Gh {
            program: self.env("OCGEN_RECAP_GH").trim().to_string(),
            limit: Duration::from_secs(self.env_num("OCGEN_RECAP_GH_TIMEOUT", 20)),
        };
        post_tool_note(crate::recap::answer(&root, &gh, self.probe()))
    }

    /// PostToolUse (Write|Edit|MultiEdit): when Claude writes its GitHub request,
    /// read what it asks for with the user's own gh login — only what reads, and
    /// only on the github.com repositories of the project's remotes — write each
    /// answer to a file, and point Claude there. A hook runs outside the Bash
    /// sandbox, which withholds that login from Claude's shell. Any other write
    /// passes untouched. Never fails a write.
    fn github_read(&self) -> Outcome {
        let Some(root) = self.wrote(crate::github::REQUEST) else {
            return Outcome::allow();
        };
        let gh = crate::recap::Gh {
            program: self.env("OCGEN_GITHUB_GH").trim().to_string(),
            limit: Duration::from_secs(self.env_num("OCGEN_GITHUB_TIMEOUT", 30)),
        };
        let note = crate::github::answer(&root, &gh, crate::github::BUDGET, self.probe());
        post_tool_note(note)
    }

    /// PostToolUse (Write|Edit|MultiEdit): when Claude writes its AWS request, run
    /// the calls that only read metadata with the user's own AWS CLI and the
    /// project's dev profile — after checking that the profile is the dev
    /// account — and hand Claude the output in the note, written nowhere; and, in
    /// a project that opted in, fetch logs into `.claude/aws-logs/`. A hook runs
    /// outside the Bash sandbox, which withholds `~/.aws` from Claude's shell.
    /// Any other write passes untouched. Never fails a write.
    fn aws_read(&self) -> Outcome {
        let Some(root) = self.wrote(crate::aws::REQUEST) else {
            return Outcome::allow();
        };
        // The settings are the project's, in the main checkout even when the
        // request is in a worktree, which may hold no ocgen state.
        let settings = crate::render::Project::load_state(&self.project())
            .map(|p| p.claude.aws)
            .unwrap_or_default();
        let cli = crate::aws::Cli {
            program: self.env("OCGEN_AWS_CLI").trim().to_string(),
            limit: Duration::from_secs(self.env_num("OCGEN_AWS_TIMEOUT", 20)),
            budget: crate::aws::BUDGET,
            keep_days: self.env_num("OCGEN_AWS_LOG_DAYS", crate::aws::KEEP_DAYS),
        };
        post_tool_note(crate::aws::answer(&root, &settings, &cli, self.probe()))
    }

    /// PostToolUse (Write|Edit|MultiEdit): when a check request is written in the
    /// coordinator's checkout (the project, not the event's `cwd`, which follows a
    /// subagent), run the project's full check and write the evidence
    /// ([`crate::broker`]). A request's path holds a slug, which `wrote` and its one
    /// exact path can't match, so `broker::request_slug` judges the path here. Any
    /// other write passes untouched. Never fails a write.
    fn check_broker(&self) -> Outcome {
        if self.probe() {
            return Outcome::allow();
        }
        let path = self
            .json
            .pointer("/tool_input/file_path")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty());
        let Some(path) = path else {
            return Outcome::allow();
        };
        let root = self.project();
        let file = match Path::new(path) {
            p if p.is_absolute() => p.to_path_buf(),
            p => root.join(p),
        };
        let Some(rel) = relative_to(&file, &root) else {
            return Outcome::allow();
        };
        let Some(slug) = crate::broker::request_slug(&rel) else {
            return Outcome::allow();
        };
        let budget = self
            .env_num("OCGEN_FULL_CHECK_TIMEOUT", CHECK_TIMEOUT_MAX)
            .min(CHECK_TIMEOUT_MAX);
        let command = |cmd: &str, dir: &Path| self.project_command(cmd, dir);
        let job = crate::broker::Job {
            root,
            slug,
            cmd: self.env("OCGEN_FULL_CHECK_CMD"),
            budget: Duration::from_secs(budget),
            sandboxed: self.env("OCGEN_SANDBOX") == "1",
            command: &command,
        };
        post_tool_note(crate::broker::answer(&job))
    }

    /// Where this event, a file tool's write, wrote the project's file `rel`:
    /// the project, or the project's folder in another worktree of its
    /// repository. Claude Code runs a worktree session's hooks with the main
    /// checkout as `CLAUDE_PROJECT_DIR`, yet lets that session write only in its
    /// worktree; a request it writes there is answered there, beside it, where it
    /// can read the answer. A worktree shares its repository's remotes, so the
    /// GitHub reads it allows are the same.
    fn wrote(&self, rel: &str) -> Option<PathBuf> {
        let path = self
            .json
            .pointer("/tool_input/file_path")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())?;
        let root = self.project();
        let file = match Path::new(path) {
            p if p.is_absolute() => p.to_path_buf(),
            p => root.join(p),
        };
        if relative_to(&file, &root).as_deref() == Some(rel) {
            return Some(root);
        }
        // Git runs only for a write that could be the file, not for every write.
        let slashed = file.to_string_lossy().replace('\\', "/");
        if !slashed.ends_with(&format!("/{rel}")) {
            return None;
        }
        let (_, there) = other_worktree(&file, &root)?;
        (relative_to(&file, &there).as_deref() == Some(rel)).then_some(there)
    }

    /// ConfigChange: log every settings/skills change made during a session to
    /// `.claude/audit/config-changes.log` (self-git-ignored). While a safety gate
    /// is on, a change that would weaken it is also blocked — Claude Code then
    /// keeps the settings it loaded (see [`Hook::weakened_gate`]).
    fn config_audit(&self) -> Outcome {
        let source = self.field("source");
        let file = self.field("file_path");
        let weakened = self.weakened_gate(&source, &file);
        let dir = self.project().join(".claude/audit");
        if fs::create_dir_all(&dir).is_ok() {
            let ignore = dir.join(".gitignore");
            if !ignore.exists() {
                let _ = fs::write(&ignore, "*\n");
            }
            let or = |v: &str, d: &str| {
                if v.is_empty() {
                    d.to_string()
                } else {
                    v.to_string()
                }
            };
            let mut line = format!(
                "{} {} {}",
                crate::clock::iso_stamp(),
                or(&source, "unknown"),
                or(&file, "-")
            );
            if let Some(what) = weakened {
                line.push_str(&format!(" blocked: {what}"));
            }
            line.push('\n');
            use std::io::Write as _;
            if let Ok(mut f) = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("config-changes.log"))
            {
                let _ = f.write_all(line.as_bytes());
            }
        }
        match weakened {
            Some(what) => Outcome::block(format!(
                "Blocked: this settings change would weaken a safety gate ({what}), so it is not applied to this session.\n\
                 If a human made it on purpose, restart Claude Code to load it. An agent may not change the gates.\n"
            )),
            None => Outcome::allow(),
        }
    }

    /// What a settings change would weaken, judged from the changed file's new
    /// text against the gate settings in force (this hook's environment). Only
    /// while the approval gate or the WebFetch guard is on; never for policy
    /// settings (Claude Code can't block those) or skills. Weakening means:
    /// `disableAllHooks`, the approval gate switched off, a WebFetch site added,
    /// or — in the project's own ocgen-generated `settings.json` — the gate's
    /// env, its hooks or this audit hook removed, or the file deleted. Values are
    /// read from the text (every `"KEY": value` anywhere in it), the same way the
    /// script reads them without jq — so a determined rewrite (a gate's hook
    /// narrowed with a matcher, or its command changed) isn't caught; the sandbox
    /// and the permission rules are the boundary there.
    fn weakened_gate(&self, source: &str, file: &str) -> Option<&'static str> {
        if matches!(source, "policy_settings" | "skills") || file.is_empty() {
            return None;
        }
        let approval = self.env("TEAM_APPROVAL_GATE") == "1";
        let domains = self.env.get("OCGEN_WEBFETCH_DOMAINS");
        if !approval && domains.is_none() {
            return None;
        }
        let path = if file.starts_with('/') || file.as_bytes().get(1) == Some(&b':') {
            PathBuf::from(file)
        } else {
            self.project().join(file)
        };
        // The project's own settings.json, written by ocgen with the gate env.
        let ours = source == "project_settings"
            && self
                .project()
                .join(".claude/hooks/config-audit.sh")
                .is_file();
        let Ok(text) = fs::read_to_string(&path) else {
            return ours.then_some("deletes the project settings");
        };
        let text = text.replace(['\n', '\r'], " ");
        let values = |key: &str| -> Vec<String> {
            Regex::new(&format!(
                r#""{key}"[[:space:]]*:[[:space:]]*("([^"\\]|\\.)*"|[^,}}[:space:]]+)"#
            ))
            .unwrap()
            .captures_iter(&text)
            .map(|c| {
                let v = &c[1];
                v.strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .unwrap_or(v)
                    .to_string()
            })
            .collect()
        };
        if Regex::new(r#""disableAllHooks"[[:space:]]*:[[:space:]]*true"#)
            .unwrap()
            .is_match(&text)
        {
            return Some("turns off every hook");
        }
        if approval {
            let set = values("TEAM_APPROVAL_GATE");
            if set.iter().any(|v| v != "1") || (ours && set.is_empty()) {
                return Some("turns off the approval gate");
            }
            // On PreToolUse and on PreSkillShellCommand (a skill's own shell
            // lines): each entry names the script once, so one entry left is
            // a weaker gate too.
            if ours && text.matches("team-approval-gate.sh").count() < 2 {
                return Some("removes the approval gate hook");
            }
        }
        if let Some(cur) = domains {
            let trusted: Vec<String> = cur
                .split_whitespace()
                .map(str::to_ascii_lowercase)
                .collect();
            let added = values("OCGEN_WEBFETCH_DOMAINS").iter().any(|v| {
                v.split_whitespace()
                    .any(|d| !trusted.contains(&d.to_ascii_lowercase()))
            });
            if added {
                return Some("trusts another WebFetch site");
            }
            if ours && !text.contains("https-only-fetch") {
                return Some("removes the WebFetch guard");
            }
        }
        if ours && !text.contains("config-audit") {
            return Some("removes this audit hook");
        }
        None
    }
}

/// A shell command, the way the hook scripts run it (`sh -c` everywhere: Claude
/// Code runs hooks through bash, including Git Bash on Windows).
fn shell(cmd: &str) -> Command {
    let mut c = Command::new("sh");
    c.args(["-c", cmd]);
    c
}

// ---------------------------------------------------------------- sandbox --
//
impl Hook<'_> {
    /// PreToolUse (Bash|PowerShell), native Windows with the project's sandbox
    /// on: Claude Code has no sandbox there, and ocgen's can't run there
    /// ([`crate::sandbox::NATIVE_WINDOWS`]), so the command is refused — never
    /// run unsandboxed. Anywhere else, or with the sandbox off, it says nothing.
    fn shell_sandbox(&self) -> Outcome {
        let windows =
            cfg!(windows) || !self.env("MSYSTEM").is_empty() || self.env("OS") == "Windows_NT";
        if !windows || self.env("OCGEN_SANDBOX") != "1" {
            return Outcome::allow();
        }
        Outcome::block(format!("Blocked: {}.\n", crate::sandbox::NATIVE_WINDOWS))
    }
}

// Claude Code runs hooks outside its sandbox, so with the project's sandbox on
// (`OCGEN_SANDBOX=1`) the project code a hook starts itself — the check, the
// formatter — runs in ocgen's own sandbox (`crate::sandbox`), which denies
// whatever the hook env's lists don't grant. Where no sandbox can enforce
// them, the command doesn't run at all — never unsandboxed.

impl Hook<'_> {
    /// How a hook runs project code (`cmd`, through `sh -c`, in `dir`): in the
    /// sandbox when the project's is on, else as is. `Err` says why it can't
    /// run at all.
    fn project_command(&self, cmd: &str, dir: &Path) -> Result<Command, String> {
        if self.env("OCGEN_SANDBOX") != "1" {
            return Ok(shell(cmd));
        }
        crate::sandbox::command(self.env, &self.project(), dir, cmd)
    }
}

/// A quality gate's block: count it, and once the budget is spent (or a stated
/// confidence stops rising) release with an UNRESOLVED message instead. `reason`
/// says what failed; `stall_score` enables the stopped-rising detection.
fn quality_block(
    guard: Option<Guard>,
    msg: String,
    reason: String,
    stall_score: Option<u32>,
    unresolved: impl Fn(&str, &str) -> String,
) -> Outcome {
    let Some(g) = guard else {
        return Outcome::block(msg);
    };
    let n = g.bump();
    let stalled = g.stalled(stall_score);
    if n >= g.max || stalled {
        let why = if stalled {
            format!("confidence stopped rising ({n} blocks)")
        } else {
            format!("blocked {n}x")
        };
        let detail = format!("{why}; {reason}");
        g.escalate(&detail);
        let mut out = release(&unresolved(&g.subject, &detail));
        out.stderr = msg;
        return out;
    }
    Outcome::block(format!(
        "{msg}Loop guard: block {n} of {}. If a different approach won't get you there,\n\
         say what blocks you instead of retrying the same thing.\n",
        g.max
    ))
}

/// Whether a workstreams board is finished: its first `Status:` line says
/// CLOSED (a finished board is moved aside, never appended to, so a later
/// `Status:` line never reopens or closes one).
fn board_closed(board: &str) -> bool {
    board
        .lines()
        .find(|l| l.starts_with("Status:"))
        .is_some_and(|l| l["Status:".len()..].trim_start().starts_with("CLOSED"))
}

/// The board's workstream entries: each `- ` line with any lines wrapped under
/// it joined by spaces (a heading or a blank line ends an entry), as the
/// script's awk builds them.
fn board_entries(board: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut entry: Option<String> = None;
    for line in board.lines() {
        if line.starts_with("- ") {
            out.extend(entry.replace(line.to_string()));
        } else if line.starts_with('#') || line.trim().is_empty() {
            out.extend(entry.take());
        } else if let Some(e) = entry.as_mut() {
            e.push(' ');
            e.push_str(line);
        }
    }
    out.extend(entry);
    out
}

/// The word after the first `key` in a board entry, split on whitespace as the
/// script's awk splits it: `- Workstream: a — Gate: ready` → `ready` for `Gate:`.
fn board_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let words: Vec<&str> = line.split_whitespace().collect();
    words.windows(2).find(|p| p[0] == key).map(|p| p[1])
}

/// Whether some `key` in the board entry is followed by `value`.
fn board_field_is(line: &str, key: &str, value: &str) -> bool {
    let words: Vec<&str> = line.split_whitespace().collect();
    words.windows(2).any(|p| p[0] == key && p[1] == value)
}

/// Whether the raw event holds `"key":` more than once, as the gate scripts
/// count it (`grep -oE '"key"[[:space:]]*:'`): a repeated key could hide the
/// value a JSON parser keeps.
fn repeated_key(raw: &str, key: &str) -> bool {
    let re = Regex::new(&format!(r#""{key}"[[:space:]]*:"#)).unwrap();
    let twice = re.find_iter(raw).nth(1).is_some();
    twice
}

/// Quality gate gives way: warn the user (systemMessage) and allow.
fn release(msg: &str) -> Outcome {
    let clean: String = msg.replace(['"', '\\', '\n'], " ");
    Outcome {
        code: 0,
        stdout: format!("{}\n", serde_json::json!({ "systemMessage": clean })),
        stderr: String::new(),
    }
}

// ------------------------------------------------------------- loop guard --

/// The loop guard's per-subject counter, in the same files the `loop-guard.sh`
/// library uses: `.claude/loop-guard/<session>/<gate>-<subject>.{count,score,escalated}`.
struct Guard {
    max: u32,
    dir: PathBuf,
    key: PathBuf,
    gate: String,
    subject: String,
    /// What an escalation line names besides the subject: the session, the
    /// event's agent type and, for a worker, the tree whose branch it names.
    sid: String,
    role: String,
    tree: Option<PathBuf>,
}

/// The note folders a worktree session writes and the main checkout never sees:
/// /inquire and /recap notes (and any /chapter book), /brief briefs and /intent
/// drafts.
const WORKTREE_NOTE_DIRS: [&str; 3] = [".claude/notes", ".claude/briefs", ".claude/intent/drafts"];

/// `git -C dir <args>`'s first line of output, or `None` when it fails.
pub(crate) fn git_line(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(crate::paths::plain(dir))
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .trim()
        .to_string();
    Some(line)
}

/// Whether `git -C dir <args>` succeeds (its output discarded).
pub(crate) fn git_ok(dir: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(crate::paths::plain(dir))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The notes under `root/dir`, relative to `root` with forward slashes, sorted:
/// regular files only (no links), and no `.json` — that is runtime state (the
/// recap's, a GitHub request), not a note.
fn note_files(root: &Path, dir: &str) -> Vec<String> {
    fn walk(path: &Path, rel: &str, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        for e in entries.flatten() {
            let Ok(meta) = fs::symlink_metadata(e.path()) else {
                continue;
            };
            let name = e.file_name().to_string_lossy().into_owned();
            let child = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if meta.is_dir() {
                walk(&e.path(), &child, out);
            } else if meta.is_file() && !name.ends_with(".json") {
                out.push(child);
            }
        }
    }
    let mut out = Vec::new();
    walk(&root.join(dir), dir, &mut out);
    out.sort();
    out
}

/// Where note `rel` (the file at `from`) goes in the main checkout at `main`:
/// `rel` when the main checkout lacks it, `None` when it has the same, else a
/// name beside it that holds nothing else (`plan.from-<name>.md`). A dotfile
/// the main checkout has in another version stays as it is.
fn note_destination(from: &Path, main: &Path, rel: &str, name: &str) -> Option<String> {
    let body = fs::read(from).ok()?;
    let same = |r: &str| fs::read(main.join(r)).ok().map(|b| b == body);
    match same(rel) {
        None => return Some(rel.to_string()),
        Some(true) => return None,
        Some(false) => {}
    }
    let (dir, file) = match rel.rsplit_once('/') {
        Some((d, f)) => (format!("{d}/"), f),
        None => (String::new(), rel),
    };
    if file.starts_with('.') {
        return None;
    }
    let (stem, ext) = match file.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (file, String::new()),
    };
    for n in 1.. {
        let tag = if n == 1 {
            String::new()
        } else {
            format!("-{n}")
        };
        let candidate = format!("{dir}{stem}.from-{name}{tag}{ext}");
        match same(&candidate) {
            None => return Some(candidate),
            Some(true) => return None,
            Some(false) => {}
        }
    }
    None
}

/// A project's folder in a linked worktree and in its main checkout, and the
/// worktree's name (its folder's, made [`safe`]).
struct Linked {
    wt: PathBuf,
    main: PathBuf,
    name: String,
}

/// The linked worktree `cwd` is in, for the project whose folder in the
/// repository is `project`'s (the same in every checkout). `None` in the main
/// checkout, or outside git.
fn linked_worktree(cwd: &Path, project: &Path) -> Option<Linked> {
    let abs = |what: &str| git_line(cwd, &["rev-parse", "--path-format=absolute", what]);
    let (git_dir, common, top) = (
        abs("--git-dir")?,
        abs("--git-common-dir")?,
        abs("--show-toplevel")?,
    );
    let main_top = Path::new(&common).parent().filter(|_| git_dir != common)?;
    let prefix = git_line(project, &["rev-parse", "--show-prefix"]).unwrap_or_default();
    let prefix = prefix.trim_end_matches('/');
    let at = |root: &Path| match prefix {
        "" => root.to_path_buf(),
        p => root.join(p),
    };
    let name = safe(
        &Path::new(&top)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    Some(Linked {
        wt: at(Path::new(&top)),
        main: at(main_top),
        name,
    })
}

/// When `file` is in another checkout of `project`'s repository (a worktree;
/// checkouts of one repository share git's common dir): that checkout's root,
/// and the project's folder in it (the same path below the root as `project`'s).
/// `None` for a file in `project`'s own checkout, in another repository, or
/// outside git.
fn other_worktree(file: &Path, project: &Path) -> Option<(PathBuf, PathBuf)> {
    let rev = |dir: &Path, what: &str| git_line(dir, &["rev-parse", what]);
    // The repository a folder belongs to, shared by all its worktrees.
    let common =
        |dir: &Path| rev(dir, "--git-common-dir").and_then(|c| dir.join(c).canonicalize().ok());
    let dir = file.parent().filter(|_| !file.as_os_str().is_empty())?;
    let top = rev(dir, "--show-toplevel").filter(|t| !t.is_empty())?;
    if rev(project, "--show-toplevel").as_deref() == Some(top.as_str()) {
        return None;
    }
    let theirs = common(dir)?;
    if common(project).as_ref() != Some(&theirs) {
        return None;
    }
    let prefix = rev(project, "--show-prefix").unwrap_or_default();
    let top = PathBuf::from(top);
    let inside = match prefix.trim_end_matches('/') {
        "" => top.clone(),
        p => top.join(p),
    };
    Some((top, inside))
}

/// Where, in a worktree's project folder, the copies [`mirror_notes`] made are
/// recorded: a folder that git-ignores itself and goes with the worktree.
const MIRROR_RECORD: &str = ".claude/worktree-notes/copies.json";

/// Copy `file`, just written, into the main checkout when it is a note (see
/// [`note_files`]) in a linked worktree; anything else is left alone. The
/// draft editor's save calls it too.
pub fn mirror_note(file: &Path) {
    let is_note = fs::symlink_metadata(file).is_ok_and(|m| m.is_file())
        && !file.to_string_lossy().ends_with(".json");
    if !is_note {
        return;
    }
    // The project is the folder holding the note's folder.
    let found = file.ancestors().skip(1).find_map(|a| {
        let rel = file
            .strip_prefix(a)
            .ok()?
            .to_string_lossy()
            .replace('\\', "/");
        WORKTREE_NOTE_DIRS
            .iter()
            .any(|d| rel.starts_with(&format!("{d}/")))
            .then(|| (a.to_path_buf(), rel))
    });
    let Some((project, rel)) = found else {
        return;
    };
    if let Some(l) = linked_worktree(&project, &project) {
        mirror_notes(&l, &[rel]);
    }
}

/// Copy notes `rels` of worktree `l` into its main checkout. A note goes where
/// ocgen copied it before, over that copy, while the main checkout still holds
/// it as copied (or not at all); otherwise where [`note_destination`] puts it,
/// so a note the main checkout has in another version is never written over.
/// Each copy is recorded in the worktree ([`MIRROR_RECORD`]) by its sum.
fn mirror_notes(l: &Linked, rels: &[String]) {
    let record = l.wt.join(MIRROR_RECORD);
    let mut copies: serde_json::Map<String, Value> = fs::read_to_string(&record)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let before = copies.clone();
    for rel in rels {
        let from = l.wt.join(rel);
        let Ok(body) = fs::read(&from) else {
            continue;
        };
        let ours = copies.get(rel).and_then(|c| {
            let dest = c["dest"].as_str()?;
            let held = fs::read(l.main.join(dest)).ok();
            held.is_none_or(|b| c["sum"].as_str() == Some(&cksum(&b)))
                .then(|| dest.to_string())
        });
        let Some(dest) = ours.or_else(|| note_destination(&from, &l.main, rel, &l.name)) else {
            continue;
        };
        let to = l.main.join(&dest);
        if fs::read(&to).ok().as_deref() != Some(&body[..]) {
            let copied = to.parent().is_some_and(|d| fs::create_dir_all(d).is_ok())
                && fs::write(&to, &body).is_ok();
            if !copied {
                continue;
            }
            // Its folder git-ignores itself there too, as ocgen keeps every
            // note folder, so a commit in the main checkout never takes it.
            if let Some(dir) = WORKTREE_NOTE_DIRS
                .iter()
                .find(|d| rel.starts_with(&format!("{d}/")))
            {
                let ignore = l.main.join(dir).join(".gitignore");
                if !ignore.exists() {
                    let _ = fs::write(&ignore, "*\n");
                }
            }
        }
        copies.insert(
            rel.clone(),
            serde_json::json!({ "dest": dest, "sum": cksum(&body) }),
        );
    }
    if copies == before {
        return;
    }
    let Some(dir) = record.parent().filter(|d| fs::create_dir_all(d).is_ok()) else {
        return;
    };
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        let _ = fs::write(&ignore, "*\n");
    }
    // Written aside, then moved in: a reader never sees half a record.
    let tmp = dir.join(format!("copies.{}.tmp", std::process::id()));
    if fs::write(&tmp, Value::Object(copies).to_string()).is_ok()
        && fs::rename(&tmp, &record).is_err()
    {
        let _ = fs::remove_file(&tmp);
    }
}

/// `tr -c 'A-Za-z0-9._-' '_' | cut -c1-80` in the C locale the scripts run in:
/// byte by byte.
fn safe(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"._-".contains(&b) {
                b as char
            } else {
                '_'
            }
        })
        .take(80)
        .collect()
}

impl Guard {
    fn new(h: &Hook, gate: &str, subject: &str) -> Option<Self> {
        let max: u32 = h.env_num("LOOP_GUARD_MAX_BLOCKS", 0);
        if max == 0 {
            return None;
        }
        let dir = h.project().join(".claude/loop-guard");
        let sid = match safe(&h.field("session_id")) {
            s if s.is_empty() => "nosession".to_string(),
            s => s,
        };
        let subject = match safe(subject) {
            s if s.is_empty() => "unknown".to_string(),
            s => s,
        };
        let key = dir.join(&sid).join(format!("{gate}-{subject}"));
        Some(Self {
            max,
            dir,
            key,
            gate: gate.into(),
            subject,
            sid,
            role: safe(&h.field("agent_type")),
            tree: None,
        })
    }

    /// A worker's guard: its escalation names the branch checked out in `tree`.
    fn in_tree(mut self, tree: &Path) -> Self {
        self.tree = Some(tree.to_path_buf());
        self
    }

    fn file(&self, ext: &str) -> PathBuf {
        let mut p = self.key.clone().into_os_string();
        p.push(ext);
        PathBuf::from(p)
    }

    fn prepare(&self) -> bool {
        let Some(parent) = self.key.parent() else {
            return false;
        };
        if fs::create_dir_all(parent).is_err() {
            return false;
        }
        let ignore = self.dir.join(".gitignore");
        if !ignore.exists() {
            let _ = fs::write(&ignore, "*\n");
        }
        true
    }

    /// Increment and return this subject's consecutive block count.
    fn bump(&self) -> u32 {
        if !self.prepare() {
            return 0;
        }
        let n = read_num(&self.file(".count")).unwrap_or(0) + 1;
        let _ = fs::write(self.file(".count"), format!("{n}\n"));
        n
    }

    /// True when a stated confidence did not rise since the last block (records it).
    fn stalled(&self, score: Option<u32>) -> bool {
        let Some(s) = score else {
            return false;
        };
        let prev = read_num(&self.file(".score"));
        let _ = fs::write(self.file(".score"), format!("{s}\n"));
        prev.is_some_and(|p| s <= p)
    }

    /// The gate passed: the next attempt gets a fresh budget.
    fn reset(&self) {
        for ext in [".count", ".score", ".escalated"] {
            let _ = fs::remove_file(self.file(ext));
        }
    }

    /// Log once per episode to `escalations.md`: `- <stamp> [<gate>] <subject>:
    /// <detail> | session=<sid>[ role=<role>][ branch=<branch>]`. The fields
    /// come last, after ` | `, so the `[gate] subject:` prefix stays whole.
    fn escalate(&self, detail: &str) {
        if !self.prepare() || self.file(".escalated").exists() {
            return;
        }
        let _ = fs::write(self.file(".escalated"), "");
        let mut context = format!("session={}", self.sid);
        if !self.role.is_empty() {
            context.push_str(&format!(" role={}", self.role));
        }
        let branch = self
            .tree
            .as_deref()
            .and_then(|t| git_line(t, &["symbolic-ref", "--quiet", "--short", "HEAD"]))
            .map(|b| safe(&b))
            .unwrap_or_default();
        if !branch.is_empty() {
            context.push_str(&format!(" branch={branch}"));
        }
        let line = format!(
            "- {} [{}] {}: {} | {context}\n",
            crate::clock::iso_stamp(),
            self.gate,
            self.subject,
            detail.replace('\n', " ")
        );
        use std::io::Write as _;
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("escalations.md"))
        {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

/// The gates whose loop guard releases the agent with its work unverified; the
/// others halt it, and it is told so.
const RELEASING_GATES: [&str; 3] = ["subagent-confidence", "task-confidence", "risk-idle"];

/// The git directory and branch of `cwd` when it is one of Claude Code's agent
/// worktrees (a linked worktree on a `worktree-agent-*` branch): never the main
/// checkout, nor a session's worktree.
fn agent_worktree(cwd: &Path) -> Option<(String, String)> {
    let abs = |what: &str| git_line(cwd, &["rev-parse", "--path-format=absolute", what]);
    let (git_dir, common) = (abs("--git-dir")?, abs("--git-common-dir")?);
    let branch = git_line(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    (git_dir != common && branch.starts_with("worktree-agent-")).then_some((git_dir, branch))
}

/// The worktree that has `refs/heads/<branch>` checked out, from `git worktree
/// list` run in `dir` (any worktree of the repository lists them all); `None`
/// when none has (a removed worktree).
fn worktree_on(dir: &Path, branch: &str) -> Option<PathBuf> {
    let out = Command::new("git")
        .arg("-C")
        .arg(crate::paths::plain(dir))
        .args(["worktree", "list", "--porcelain"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let want = format!("branch refs/heads/{branch}");
    let mut path = None;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let line = line.trim_end_matches('\r');
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(p));
        } else if line == want {
            return path;
        }
    }
    None
}

/// The `systemMessage` an outcome shows the user, if any.
fn system_message(o: &Outcome) -> Option<String> {
    serde_json::from_str::<Value>(o.stdout.trim())
        .ok()?
        .get("systemMessage")?
        .as_str()
        .map(String::from)
}

/// Whether `line` of `escalations.md` is a release in session `sid`:
/// `- <stamp> [<gate>] … | session=<sid>…`, with a releasing gate. A line
/// written before escalations named their session is nobody's.
fn released_in(line: &str, sid: &str) -> bool {
    let gate = line
        .strip_prefix("- ")
        .and_then(|l| l.split_once(' '))
        .map(|(_, rest)| rest);
    let releasing = gate.is_some_and(|g| {
        RELEASING_GATES
            .iter()
            .any(|r| g.starts_with(&format!("[{r}] ")))
    });
    releasing
        && line.rsplit_once(" | ").is_some_and(|(_, fields)| {
            fields.split_whitespace().next() == Some(format!("session={sid}").as_str())
        })
}

fn read_num(p: &Path) -> Option<u32> {
    fs::read_to_string(p).ok()?.trim().parse().ok()
}

/// A file tool's path, canonical for matching (the gate script's `canon`): `\` as
/// `/`, made absolute against `cwd` when relative, `//` squeezed, `.` and `..`
/// resolved lexically, ASCII-lowercased (APFS and NTFS ignore case; on a
/// case-sensitive disk this only blocks more). Always starts with `/`; empty for
/// an empty path.
fn canonical_path(path: &str, cwd: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let p = path.replace('\\', "/");
    let absolute = p.starts_with('/') || p.starts_with('~') || p.as_bytes().get(1) == Some(&b':');
    let full = if absolute || cwd.is_empty() {
        p
    } else {
        format!("{}/{p}", cwd.replace('\\', "/"))
    };
    let mut out: Vec<&str> = Vec::new();
    for seg in full.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    format!("/{}", out.join("/")).to_ascii_lowercase()
}

fn read_num64(p: &Path) -> Option<u64> {
    fs::read_to_string(p).ok()?.trim().parse().ok()
}

/// Seconds since the Unix epoch (`date +%s`).
fn epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Whether `role` is in the space-separated `list` (any case).
fn listed(list: &str, role: &str) -> bool {
    !role.is_empty()
        && list
            .split_whitespace()
            .any(|r| r.eq_ignore_ascii_case(role))
}

// ------------------------------------------------------------- confidence --

/// The confidence an agent stated: the last line that starts with `Confidence`
/// and a percentage (`Confidence: 97%`, `- **Confidence** — 97%`, `_Confidence_:
/// 97%`), 0–100 — only markup and punctuation around the word. Read
/// byte by byte, as the sh twins do in the C locale, so a non-ASCII separator
/// counts the same in both. Prose (`low confidence in 3 cases`) never matches.
fn stated_confidence(text: &str) -> Option<u32> {
    let re = regex::bytes::Regex::new(
        r"(?mi-u)^[^0-9A-Za-z\n]*confidence[^0-9A-Za-z\n]{0,8}([0-9]{1,3})[ \t]*%",
    )
    .unwrap();
    let last = re.captures_iter(text.as_bytes()).last()?;
    let n: u32 = std::str::from_utf8(&last[1]).ok()?.parse().ok()?;
    (n <= 100).then_some(n)
}

/// A confidence marker file's score: its first integer, if it has at most three
/// digits and is at most 100.
fn marker_confidence(body: &str) -> Option<u32> {
    let digits: String = body
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    let n: u32 = digits.parse().ok().filter(|_| digits.len() <= 3)?;
    (n <= 100).then_some(n)
}

/// How long a team check lock may stay unstamped (no `at`) before it is taken over.
const UNSTAMPED_LOCK_SECS: u64 = 3;

/// How long the task gate waits for Claude Code to write a teammate's final
/// message before reading its transcript (Claude Code flushes every 100 ms).
const TRANSCRIPT_SETTLE_MS: u64 = 300;

/// `session-<first 8 bytes of the session id>`: the team Claude Code makes for a
/// lead session that names none.
fn implicit_team(session: &str) -> String {
    let head: Vec<u8> = session.bytes().take(8).collect();
    format!("session-{}", String::from_utf8_lossy(&head))
}

/// What the lead's `subagents/` folder holds for an in-process teammate.
#[derive(Default)]
struct Sidechain {
    /// Its own transcript (the newest, when it was spawned more than once).
    own: Option<PathBuf>,
    /// Its role (`customAgentType`), from that transcript's meta.
    role: String,
    /// Whether this folder holds teammates' transcripts (of its team or any
    /// other: only a lead has teammates) — so the transcript beside it is the
    /// lead's.
    lead: bool,
}

/// An in-process teammate's own transcript and role. Claude Code 2.1.277 files
/// its transcript beside the lead's (`<transcript>/subagents/`, or a folder
/// below) as `agent-<agent id>.jsonl`, with an `agent-<agent id>.meta.json`
/// that names the teammate (`name`), its team (`teamName`) and its role
/// (`customAgentType`). A plain subagent's meta names no team.
fn sidechain(tp: &str, mate: &str, team: &str) -> Sidechain {
    let mut out = Sidechain::default();
    if tp.is_empty() || mate.is_empty() || team.is_empty() {
        return out;
    }
    let sub = PathBuf::from(tp.strip_suffix(".jsonl").unwrap_or(tp)).join("subagents");
    let sorted = |dir: &Path| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = fs::read_dir(dir)
            .map(|rd| rd.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default();
        v.sort();
        v
    };
    // The shell's glob order: `subagents/*.meta.json`, then `subagents/*/*.meta.json`.
    let top = sorted(&sub);
    let metas = top
        .iter()
        .filter(|p| p.is_file())
        .cloned()
        .chain(top.iter().filter(|p| p.is_dir()).flat_map(|d| sorted(d)))
        .filter(|p| p.to_string_lossy().ends_with(".meta.json") && p.is_file());
    let mut newest: Option<std::time::SystemTime> = None;
    for meta in metas {
        let Some(v) = fs::read_to_string(&meta)
            .ok()
            .and_then(|m| serde_json::from_str::<Value>(&m).ok())
        else {
            continue;
        };
        let text = |key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_string();
        let of = text("teamName");
        if of.is_empty() {
            continue;
        }
        out.lead = true;
        if of != team || text("name") != mate {
            continue;
        }
        let m = meta.to_string_lossy();
        let file = PathBuf::from(format!("{}.jsonl", &m[..m.len() - ".meta.json".len()]));
        match fs::metadata(&file).and_then(|md| md.modified()) {
            Ok(at) if newest.is_none_or(|n| at > n) => {
                newest = Some(at);
                out.own = Some(file);
                out.role = text("customAgentType");
            }
            Ok(_) => {}
            Err(_) if out.role.is_empty() => out.role = text("customAgentType"),
            Err(_) => {}
        }
    }
    out
}

/// The text of the last assistant message in a Claude Code transcript (JSONL,
/// one content block per line): its text blocks, joined by newlines.
fn last_assistant_text(path: &Path) -> String {
    let Ok(body) = fs::read(path) else {
        return String::new();
    };
    let mut last = String::new();
    for line in String::from_utf8_lossy(&body).lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let texts: Vec<&str> = v
            .pointer("/message/content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|b| b.get("text").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();
        if !texts.is_empty() {
            last = texts.join("\n");
        }
    }
    last
}

// -------------------------------------------------------------- the checks --

/// The check for one team task. A task may narrow the project check with a
/// `Check:` line in its description — the project check plus plain arguments
/// (`Check: cargo test -p parser`). The check runs outside the agent's
/// permissions, so a line that is anything else is ignored: the project check runs.
fn task_check(base: &str, desc: &str) -> String {
    if base.is_empty() {
        return String::new();
    }
    let line = desc.lines().find_map(|l| {
        l.trim_start_matches([' ', '\t'])
            .strip_prefix("Check:")
            .map(|c| {
                c.trim_start_matches([' ', '\t'])
                    .trim_end_matches(|ch: char| ch.is_ascii_whitespace() || ch == '\x0b')
            })
    });
    let plain = |rest: &str| {
        rest.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./:=,@+% -".contains(c))
    };
    match line {
        Some(c)
            if c.strip_prefix(base)
                .and_then(|r| r.strip_prefix(' '))
                .is_some_and(plain) =>
        {
            c.to_string()
        }
        _ => base.to_string(),
    }
}

/// Kill a timed-out check and everything it started: its process group on Unix
/// (it was spawned as the group's leader), its process tree on Windows.
pub(crate) fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        if let Ok(pid) = i32::try_from(child.id()) {
            // SAFETY: a plain signal to the process group we created.
            unsafe {
                kill(-pid, 9);
            }
        }
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .output();
    }
    let _ = child.kill();
    let _ = child.wait();
}

// ------------------------------------------------------------ worker state --

/// Where a work tree stands: its top level, HEAD, one checksum (`cksum`, as the
/// sh twin computes it) of everything uncommitted, and whether there is any.
struct TreeState {
    top: String,
    head: String,
    sum: String,
    dirty: bool,
}

/// The state of the work tree at `dir`; `None` outside a git work tree. The sum
/// covers, in this order: `git status --porcelain --untracked-files=all`, the
/// staged and the unstaged diff (both work before the first commit), and the
/// blob ids of the untracked, not ignored files (`git ls-files -o
/// --exclude-standard`, regular files it can open only, hashed by `git
/// hash-object --stdin-paths` at the top level) — so editing a file git doesn't
/// track yet changes it too.
fn tree_state(dir: &Path) -> Option<TreeState> {
    // In the C locale, as the sh twin runs it: `git diff` translates some lines.
    let git_in = |at: &Path, args: &[&str]| {
        let mut c = Command::new("git");
        c.arg("-C").arg(at).args(args).env("LC_ALL", "C");
        c
    };
    let git = |args: &[&str]| git_in(dir, args).stdin(Stdio::null()).output().ok();
    let line = |o: Option<std::process::Output>| {
        o.map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim_end_matches(['\n', '\r'])
                .to_string()
        })
        .unwrap_or_default()
    };
    let top = git(&["rev-parse", "--show-toplevel"]).filter(|o| o.status.success());
    top.as_ref()?;
    let top = line(top);
    let head = line(git(&["rev-parse", "--verify", "-q", "HEAD"]));
    let out = |args: &[&str]| git(args).map(|o| o.stdout).unwrap_or_default();
    let status = out(&[
        "--no-optional-locks",
        "status",
        "--porcelain",
        "--untracked-files=all",
    ]);
    let dirty = !status.is_empty();
    let mut all = status;
    for staged in [true, false] {
        let mut args = vec!["--no-optional-locks", "diff"];
        if staged {
            args.push("--cached");
        }
        args.extend(["--no-ext-diff", "--no-color"]);
        all.extend(out(&args));
    }
    // The untracked files' content, one path per line as the script passes them
    // (a name with a newline is split, the same way, into names that aren't
    // files), keeping regular files it can open: `hash-object` stops at the
    // first path it can't read (a nested repository, a dangling link, a file
    // nobody may read).
    let root = Path::new(&top);
    let listed = git_in(
        root,
        &[
            "--no-optional-locks",
            "ls-files",
            "-o",
            "--exclude-standard",
            "-z",
        ],
    )
    .stdin(Stdio::null())
    .output()
    .map(|o| o.stdout)
    .unwrap_or_default();
    let mut paths: Vec<u8> = Vec::new();
    for name in listed.split(|&b| b == 0 || b == b'\n') {
        let file = root.join(path_of(name));
        if !name.is_empty() && file.is_file() && fs::File::open(&file).is_ok() {
            paths.extend_from_slice(name);
            paths.push(b'\n');
        }
    }
    if !paths.is_empty() {
        let hashed = git_in(root, &["hash-object", "--no-filters", "--stdin-paths"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()
            .and_then(|mut child| {
                let mut input = child.stdin.take()?;
                // Fed from another thread: git writes as it reads, and a full
                // pipe on either side would otherwise wait on the other.
                let feed = std::thread::spawn(move || {
                    use std::io::Write as _;
                    let _ = input.write_all(&paths);
                });
                let o = child.wait_with_output().ok();
                let _ = feed.join();
                o
            });
        all.extend(hashed.map(|o| o.stdout).unwrap_or_default());
    }
    Some(TreeState {
        top,
        head,
        sum: cksum(&all),
        dirty,
    })
}

/// A path git printed, as raw bytes (on Windows git prints UTF-8).
fn path_of(name: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        PathBuf::from(std::ffi::OsStr::from_bytes(name))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(name).into_owned())
    }
}

/// Record the tree a worker starts from, in a self-ignored folder (so the record
/// itself never shows up in `git status`).
fn record_baseline(path: &Path, s: &TreeState) {
    let Some(dir) = path.parent() else {
        return;
    };
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        let _ = fs::write(&ignore, "*\n");
    }
    let _ = fs::write(path, format!("{}\n{}\n{}\n", s.top, s.head, s.sum));
}

/// Whether a worker changed its tree since `baseline` was recorded. In the same
/// tree: HEAD, status or diff moved. In another one (an isolated worktree made
/// after the record): uncommitted changes, or a HEAD past the starting commit.
/// Without a record, any uncommitted change counts.
fn worker_changed(cwd: &Path, baseline: Option<&Path>) -> bool {
    let recorded = baseline.and_then(|b| fs::read_to_string(b).ok());
    let now = tree_state(cwd);
    match (recorded, now) {
        (Some(r), Some(n)) => {
            let mut l = r.lines();
            let (top, head, sum) = (l.next(), l.next(), l.next());
            if top == Some(n.top.as_str()) {
                sum != Some(n.sum.as_str()) || head != Some(n.head.as_str())
            } else {
                n.dirty || head != Some(n.head.as_str())
            }
        }
        (_, n) => n.is_some_and(|n| n.dirty),
    }
}

/// POSIX `cksum`: the CRC-32 (polynomial 0x04C11DB7, length appended) and the
/// byte count, as `cksum` prints them.
pub(crate) fn cksum(data: &[u8]) -> String {
    fn step(crc: u32, b: u8) -> u32 {
        let mut c = crc ^ (u32::from(b) << 24);
        for _ in 0..8 {
            c = if c & 0x8000_0000 != 0 {
                (c << 1) ^ 0x04C1_1DB7
            } else {
                c << 1
            };
        }
        c
    }
    let mut crc = data.iter().fold(0, |c, &b| step(c, b));
    let mut len = data.len() as u64;
    while len > 0 {
        crc = step(crc, (len & 0xff) as u8);
        len >>= 8;
    }
    format!("{} {}", !crc, data.len())
}

// ----------------------------------------------------------- plan approval --

const PLAN_NOT_APPROVED: &str =
    "Plan not approved yet. Run /team-plan and get the plan APPROVED in\n\
                                 .claude/team/plan.md before creating execution tasks.\n";
const PLAN_OTHER_RUN: &str =
    "Plan approval is stale: .claude/team/plan.md was approved for another team run.\n\
     Run /team-plan for this goal and get it approved again before creating execution tasks.\n";
const PLAN_CHANGED: &str =
    "Plan approval is stale: .claude/team/plan.md changed after it was approved.\n\
     Get the changed plan approved, then replace its Status line with a fresh 'Status: APPROVED'.\n";
const PLAN_OTHER_SESSION: &str =
    "Plan approval is stale: .claude/team/plan.md was approved in another session.\n\
     Run /team-plan in this session and get it approved again before creating execution tasks.\n";

/// A file's lines as `awk` reads them: split on `\n`, a final newline ending
/// the last line rather than starting an empty one.
fn split_lines(body: &str) -> Vec<String> {
    let mut lines: Vec<String> = body.split('\n').map(String::from).collect();
    if body.ends_with('\n') || body.is_empty() {
        lines.pop();
    }
    lines
}

/// The plan's checksum, as `<crc>-<bytes>`, without its Status lines and without
/// the state the team changes as it works: a task's checkbox (`- [x]` reads as
/// `- [ ]`) and a risk's mitigation (its line from `Mitigation:` on, which the
/// risk gate has the owner close). The script's `grep -v '^Status:' | sed … |
/// cksum`.
fn plan_sum(lines: &[String]) -> String {
    let checkbox =
        Regex::new(r"^([[:space:]]*(([-*+]|[0-9]+[.)])[[:space:]]+)?)\[[xX ]\]").unwrap();
    let mitigation = Regex::new(r"[Mm][Ii][Tt][Ii][Gg][Aa][Tt][Ii][Oo][Nn]:.*").unwrap();
    let body: String = lines
        .iter()
        .filter(|l| !l.starts_with("Status:"))
        .map(|l| {
            let l = checkbox.replace(l, "${1}[ ]");
            format!("{}\n", mitigation.replace(&l, "Mitigation:"))
        })
        .collect();
    cksum(body.as_bytes()).replace(' ', "-")
}

// ------------------------------------------------------------ drop-noop-cd --

/// A folder path for comparing: no trailing `/` (but `/` stays). On Windows also
/// `/` separators, MSYS `/c/…` as `c:/…` (`c:/` stays) and lowercase.
fn norm_folder(p: &str, windows: bool) -> String {
    let mut s = if windows {
        p.replace('\\', "/")
    } else {
        p.to_string()
    };
    let b = s.as_bytes();
    if windows
        && b.len() >= 2
        && b[0] == b'/'
        && b[1].is_ascii_alphabetic()
        && (b.len() == 2 || b[2] == b'/')
    {
        s = format!(
            "{}:/{}",
            b[1] as char,
            s[2.min(s.len())..].trim_start_matches('/')
        );
    }
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    let b = s.as_bytes();
    let drive = windows && b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    if drive && s.len() == 2 {
        s.push('/');
    }
    if drive {
        s.make_ascii_lowercase();
    }
    s
}

/// Whether `cd target` from `cwd` stays put: `.`/`./`, or an absolute path that
/// is the same folder by text or, failing that, once both are resolved.
fn same_folder(target: &str, cwd: &str, windows: bool) -> bool {
    if target == "." || target == "./" {
        return true;
    }
    if target.contains("\\\\") || cwd.is_empty() {
        return false;
    }
    let (t, c) = (norm_folder(target, windows), norm_folder(cwd, windows));
    let b = t.as_bytes();
    let absolute = t.starts_with('/') || (windows && b.len() >= 3 && b[1] == b':' && b[2] == b'/');
    if !absolute {
        return false;
    }
    if t == c {
        return true;
    }
    let real = |p: &str| {
        std::fs::canonicalize(p).ok().map(|r| {
            let r = if windows {
                crate::paths::for_shell(&r)
            } else {
                crate::paths::plain(&r).to_string_lossy().into_owned()
            };
            norm_folder(&r, windows)
        })
    };
    matches!((real(target), real(cwd)), (Some(a), Some(b)) if a == b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// OCGEN_CHECK_TIMEOUT sets the check's budget, up to a minute short of the
    /// gates' own timeout: a gate Claude Code times out lets the change through.
    #[test]
    fn the_check_budget_stops_short_of_the_gate_timeout() {
        let budget = |v: Option<&str>| {
            let env: HashMap<String, String> = v
                .map(|v| ("OCGEN_CHECK_TIMEOUT".to_string(), v.to_string()))
                .into_iter()
                .collect();
            Hook::new("{}", &env).check_timeout()
        };
        assert_eq!(budget(None), 300);
        assert_eq!(budget(Some("x")), 300);
        assert_eq!(budget(Some("900")), 900);
        assert_eq!(budget(Some("99999")), CHECK_TIMEOUT_MAX);
        assert_eq!(CHECK_TIMEOUT_MAX + 60, CHECK_GATE_TIMEOUT);
    }

    /// A `~` inside a path is literal (the shell expands only a leading one), and
    /// Windows short names have one: `C:\\Users\\RUNNER~1\\…` on CI runners.
    #[test]
    fn noop_cd_takes_a_tilde_inside_a_path_but_not_a_leading_one() {
        let env: HashMap<String, String> = HashMap::new();
        let run = |cmd: &str, cwd: &str| {
            let payload = serde_json::json!({
                "tool_name": "Bash", "tool_input": { "command": cmd }, "cwd": cwd
            })
            .to_string();
            run("drop-noop-cd", &payload, &env).stdout
        };
        let out = run("cd /p/RUNNER~1/proj && ls", "/p/RUNNER~1/proj");
        assert!(out.contains(r#""command":"ls""#), "{out:?}");
        for cmd in ["cd ~ && ls", "cd ~/proj && ls", "cd ~me/proj && ls"] {
            assert_eq!(run(cmd, "/p/RUNNER~1/proj"), "", "{cmd}");
        }
    }

    #[test]
    fn stated_confidence_reads_only_a_line_that_states_it() {
        for (text, want) in [
            ("Confidence: 97%", Some(97)),
            ("done\n**Confidence** — 97%", Some(97)),
            ("- Confidence ≈ 097 %", Some(97)),
            ("Confidence: 97%\nConfidence: 80%", Some(80)),
            ("Confidence: 60% (target 96%)", Some(60)),
            ("low confidence in 3 edge cases", None),
            ("done. Confidence: 97%", None),
            ("Confidence: 9/10", None),
            ("Confidence: 150%", None),
            ("Confidence: 1000%", None),
            ("Confidence:\n97%", None),
            ("python eval.py --min-confidence 0.8", None),
            ("_Confidence_: 97%", Some(97)),
            ("__Confidence__ — 97%", Some(97)),
            ("min_confidence: 97%", None),
            ("confidence_threshold: 97%", None),
        ] {
            assert_eq!(stated_confidence(text), want, "{text:?}");
        }
    }

    #[test]
    fn an_adversary_report_states_no_confidence_unless_it_ends_with_one() {
        // A finding's own confidence sits mid-line, so it is never the report's.
        let report = "Verdict: REWORK\n\
            Findings:\n\
            - [High] src/unpack.rs:88 — no canonical path — `../../.bashrc` — writes outside — canonicalize — Verified\n\
            - [Low] src/cli.rs:120 — full path in errors — bad `--path` — leaks layout — relative path — Inferred (Confidence: 70%)\n\
            Challenged claims:\n\
            - implementer: «Confidence: 97%, all tests pass» — refuted — `cargo test unpack` fails\n\
            Not checked: Windows";
        assert_eq!(stated_confidence(report), None);
        assert_eq!(
            stated_confidence(&format!("{report}\nConfidence: 90%")),
            Some(90)
        );
    }

    #[test]
    fn marker_confidence_takes_the_first_integer() {
        assert_eq!(marker_confidence("97"), Some(97));
        assert_eq!(marker_confidence("Confidence: 60% (target 96%)"), Some(60));
        assert_eq!(marker_confidence("97% verified 2026-10-02"), Some(97));
        assert_eq!(marker_confidence("9720261002"), None);
        assert_eq!(marker_confidence("none"), None);
    }

    #[test]
    fn task_check_only_narrows_the_project_check() {
        let base = "cargo test";
        for (desc, want) in [
            ("Check: cargo test -p parser", "cargo test -p parser"),
            (
                "Fix it.\n  Check:  cargo test --test api_v2  \n",
                "cargo test --test api_v2",
            ),
            ("Check: cargo test", "cargo test"),
            ("Check: cargo test; rm -rf ~", "cargo test"),
            ("Check: cargo test $(id)", "cargo test"),
            ("Check: cargo testx", "cargo test"),
            ("Check: rm -rf build", "cargo test"),
            ("no line", "cargo test"),
        ] {
            assert_eq!(task_check(base, desc), want, "{desc:?}");
        }
        assert_eq!(task_check("", "Check: rm -rf build"), "");
    }

    #[test]
    fn cksum_matches_posix() {
        assert_eq!(cksum(b""), "4294967295 0");
        assert_eq!(cksum(b"a\n"), "2418082923 2");
    }
}
