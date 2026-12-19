//! A Claude Code worktree is a fresh checkout of committed files, and its
//! `.worktreeinclude` copies only git-ignored ones. These tests pin that a project
//! whose `.claude/` isn't in git still gets its config into every worktree: ocgen
//! keeps the config out of git in this clone (`.git/info/exclude`), so the copy
//! picks it up — and steps aside once `.claude/` is committed.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ocgen::agent;
use ocgen::gitcheck::{self, worktree_gaps, WORKTREE_COPIES};
use ocgen::manifest::Manifest;
use ocgen::render::Project;
use ocgen::target::Target;
use ocgen::verify::{verify, Options, Status};
use tempfile::tempdir;

fn claude_project(name: &str) -> Project {
    let m = Manifest::load().unwrap();
    let mut p = Project::from_manifest(&m, "English");
    p.target = Target::ClaudeCode;
    p.project_name = name.into();
    p.providers.clear();
    p.agents = agent::claude_default_pipeline("English").unwrap();
    p
}

fn git(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = git(dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn ignored(dir: &Path, rel: &str) -> bool {
    git(dir, &["check-ignore", "-q", "--", rel])
        .status
        .success()
}

/// The repository's local exclude file, shared by all its worktrees.
fn exclude_file(dir: &Path) -> PathBuf {
    PathBuf::from(git_ok(
        dir,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "info/exclude",
        ],
    ))
}

fn exclude(dir: &Path) -> String {
    fs::read_to_string(exclude_file(dir)).unwrap_or_default()
}

fn blocks(text: &str) -> usize {
    text.lines()
        .filter(|l| l.starts_with("# ocgen:exclude "))
        .count()
}

fn first_file(dir: &Path, sub: &str) -> String {
    let name = fs::read_dir(dir.join(sub))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .find(|n| !n.starts_with('.'))
        .unwrap_or_else(|| panic!("nothing in {sub}"));
    format!("{sub}/{name}")
}

#[test]
fn uncommitted_claude_config_is_kept_out_of_git_so_worktrees_copy_it() {
    let dir = tempdir().unwrap();
    git_ok(dir.path(), &["init", "-q"]);
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    claude_project("local").scaffold(dir.path(), false).unwrap();

    let text = exclude(dir.path());
    assert_eq!(blocks(&text), 1, "{text}");

    // What a worktree must find: ignored, so `.worktreeinclude` copies it.
    let hook = first_file(dir.path(), ".claude/hooks");
    for rel in [
        ".claude/settings.json",
        ".claude/rules/ocgen-workflow.md",
        hook.as_str(),
        ".claude/.ocgen-state.json",
        "CLAUDE.md",
    ] {
        assert!(ignored(dir.path(), rel), "{rel} not ignored:\n{text}");
    }
    assert!(ignored(dir.path(), ".claude/agents/implementer.md"));
    assert!(ignored(dir.path(), ".claude/skills/fanout/SKILL.md"));
    // Kept out of git with the rest: the agents' memory, which the lead keeps
    // and worktrees get a copy of, and the worktrees themselves.
    assert!(ignored(
        dir.path(),
        ".claude/agent-memory/reviewer/MEMORY.md"
    ));
    assert!(ignored(
        dir.path(),
        ".claude/agent-memory-local/explorer/MEMORY.md"
    ));
    assert!(ignored(dir.path(), ".claude/worktrees/w1/x"));
    // The copy list itself and the user's code stay visible, and so does
    // REVIEW.md: /code-review reads it only from the default branch.
    assert!(!ignored(dir.path(), ".worktreeinclude"));
    assert!(!ignored(dir.path(), "REVIEW.md"));
    assert!(!ignored(dir.path(), "src/main.rs"));

    let status = git_ok(
        dir.path(),
        &["status", "--porcelain", "--untracked-files=all"],
    );
    assert!(
        !status
            .lines()
            .any(|l| l.contains(".claude/") || l.contains("CLAUDE.md")),
        "{status}"
    );

    // Nothing a worktree needs is left uncopyable.
    let gaps = worktree_gaps(dir.path()).unwrap();
    assert!(gaps.missing.is_empty(), "{:?}", gaps.missing);
    assert!(!gaps.committed);
    assert!(gitcheck::excluded_locally(dir.path()));
}

#[test]
fn rewriting_keeps_one_block_and_the_users_lines() {
    let dir = tempdir().unwrap();
    git_ok(dir.path(), &["init", "-q"]);
    let file = exclude_file(dir.path());
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "# mine\n*.log\n").unwrap();

    let p = claude_project("again");
    p.scaffold(dir.path(), false).unwrap();
    let once = exclude(dir.path());
    p.scaffold(dir.path(), true).unwrap();
    let twice = exclude(dir.path());

    assert_eq!(once, twice, "a rewrite changes nothing");
    assert_eq!(blocks(&twice), 1);
    assert!(twice.starts_with("# mine\n*.log\n"), "{twice}");
    assert!(ignored(dir.path(), "x.log"));
}

#[test]
fn committing_claude_config_drops_the_block() {
    let dir = tempdir().unwrap();
    git_ok(dir.path(), &["init", "-q"]);
    let p = claude_project("shared");
    p.scaffold(dir.path(), false).unwrap();
    assert_eq!(blocks(&exclude(dir.path())), 1);

    // The user chose to commit `.claude/`: anything under it tracked means so.
    git_ok(dir.path(), &["add", "-f", ".claude/settings.json"]);
    git_ok(dir.path(), &["commit", "-q", "-m", "config"]);
    p.scaffold(dir.path(), true).unwrap();

    let text = exclude(dir.path());
    assert_eq!(blocks(&text), 0, "{text}");
    assert!(!ignored(dir.path(), ".claude/rules/ocgen-workflow.md"));

    // The rest is now neither committed nor ignored: a worktree misses it.
    let gaps = worktree_gaps(dir.path()).unwrap();
    assert!(gaps.committed);
    assert!(gaps
        .missing
        .iter()
        .any(|f| f == ".claude/rules/ocgen-workflow.md"));
    assert!(!gaps.missing.iter().any(|f| f == ".claude/settings.json"));
    assert!(gitcheck::gaps_warning(&gaps).contains("Commit"));
}

#[test]
fn a_project_in_a_subfolder_gets_its_own_prefixed_block() {
    let top = tempdir().unwrap();
    git_ok(top.path(), &["init", "-q"]);
    let svc = top.path().join("svc/api");
    fs::create_dir_all(&svc).unwrap();
    claude_project("svc").scaffold(&svc, false).unwrap();

    let text = exclude(top.path());
    assert_eq!(blocks(&text), 1);
    assert!(text.contains("# ocgen:exclude svc/api/"), "{text}");
    assert!(ignored(top.path(), "svc/api/.claude/settings.json"));
    assert!(ignored(top.path(), "svc/api/CLAUDE.md"));
    // Only that project's files: another folder's config isn't swept up.
    assert!(!ignored(top.path(), "CLAUDE.md"));
    assert!(!ignored(top.path(), "web/.claude/settings.json"));

    // A second project in the same repository adds its own block.
    let web = top.path().join("web");
    fs::create_dir_all(&web).unwrap();
    claude_project("web").scaffold(&web, false).unwrap();
    let text = exclude(top.path());
    assert_eq!(blocks(&text), 2, "{text}");
    assert!(ignored(top.path(), "web/.claude/settings.json"));
    assert!(ignored(top.path(), "svc/api/.claude/settings.json"));
}

#[test]
fn linked_worktrees_share_the_exclusion() {
    let top = tempdir().unwrap();
    let main = top.path().join("main");
    fs::create_dir_all(&main).unwrap();
    git_ok(&main, &["init", "-q"]);
    fs::write(main.join("README"), "x\n").unwrap();
    git_ok(&main, &["add", "README"]);
    git_ok(&main, &["commit", "-q", "-m", "init"]);
    claude_project("shared-wt").scaffold(&main, false).unwrap();

    git_ok(&main, &["worktree", "add", "-q", "../wt"]);
    let wt = top.path().join("wt");
    // The worktree's own `.claude/` (a copy) is ignored there too.
    assert!(ignored(&wt, ".claude/settings.json"));
    assert!(ignored(&wt, "CLAUDE.md"));
}

#[test]
fn no_git_means_nothing_to_do() {
    let dir = tempdir().unwrap();
    claude_project("nogit").scaffold(dir.path(), false).unwrap();
    assert!(worktree_gaps(dir.path()).is_none());
    assert!(!gitcheck::excluded_locally(dir.path()));
}

#[test]
fn gaps_list_only_config_a_worktree_cannot_get() {
    let dir = tempdir().unwrap();
    git_ok(dir.path(), &["init", "-q"]);
    fs::create_dir_all(dir.path().join(".claude/agents")).unwrap();
    fs::write(dir.path().join(".claude/settings.json"), "{}\n").unwrap();
    fs::write(dir.path().join(".claude/agents/a.md"), "x\n").unwrap();
    fs::write(dir.path().join("CLAUDE.md"), "x\n").unwrap();

    let gaps = worktree_gaps(dir.path()).unwrap();
    let mut missing = gaps.missing.clone();
    missing.sort();
    assert_eq!(
        missing,
        [".claude/agents/a.md", ".claude/settings.json", "CLAUDE.md"]
    );
    assert!(!gaps.committed);
    let warning = gitcheck::gaps_warning(&gaps);
    assert!(warning.contains("ocgen doctor"), "{warning}");

    // Ignored by the user's own .gitignore: copied by `.worktreeinclude`.
    fs::write(dir.path().join(".gitignore"), ".claude/\nCLAUDE.md\n").unwrap();
    assert!(worktree_gaps(dir.path()).unwrap().missing.is_empty());
}

#[test]
fn every_copied_pattern_is_in_the_worktreeinclude() {
    let dir = tempdir().unwrap();
    let mut p = claude_project("wti");
    // Not tied to /fanout or /deliver: `claude --worktree` exists either way.
    p.claude.workflow.fanout = false;
    p.claude.workflow.deliver = false;
    p.scaffold(dir.path(), false).unwrap();
    let wti = fs::read_to_string(dir.path().join(".worktreeinclude")).unwrap();
    for want in WORKTREE_COPIES {
        assert!(
            wti.lines().any(|l| l.trim() == want),
            "missing {want}:\n{wti}"
        );
    }
}

/// The files Claude Code copies into a new worktree: untracked, git-ignored and
/// matched by `.worktreeinclude` (gitignore syntax).
fn worktree_copy(dir: &Path) -> Vec<String> {
    let list = |extra: &str| -> Vec<String> {
        git_ok(dir, &["ls-files", "--others", "--ignored", extra])
            .lines()
            .map(str::to_string)
            .collect()
    };
    let ignored = list("--exclude-standard");
    list("--exclude-from=.worktreeinclude")
        .into_iter()
        .filter(|f| ignored.contains(f))
        .collect()
}

/// A worktree session needs the skills where the model looks for them: a
/// user-run skill such as /deliver is never in the model's skills list, so with
/// no `.claude/skills/` in the worktree it concludes the skill doesn't exist.
#[test]
fn a_worktree_gets_the_agents_commands_and_skills() {
    let dir = tempdir().unwrap();
    git_ok(dir.path(), &["init", "-q"]);
    claude_project("copy").scaffold(dir.path(), false).unwrap();
    for (rel, body) in [
        (".claude/commands/legacy.md", "x\n"),
        (".claude/skills/deliver/reference/notes.md", "x\n"),
        (".claude/agent-memory/reviewer/MEMORY.md", "x\n"),
        (".claude/agent-memory-local/explorer/MEMORY.md", "x\n"),
        (".claude/worktrees/w1/x", "x\n"),
    ] {
        let path = dir.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    let copied = worktree_copy(dir.path());
    for want in [
        ".claude/skills/deliver/SKILL.md",
        ".claude/skills/deliver/reference/notes.md",
        ".claude/agents/implementer.md",
        ".claude/commands/legacy.md",
        ".claude/settings.json",
        "CLAUDE.md",
        // The lead keeps the agents' memory in the main checkout; a worker
        // reads it from its own worktree.
        ".claude/agent-memory/reviewer/MEMORY.md",
        ".claude/agent-memory-local/explorer/MEMORY.md",
    ] {
        assert!(copied.iter().any(|f| f == want), "{want}: {copied:#?}");
    }
    assert!(
        !copied.iter().any(|f| f.starts_with(".claude/worktrees/")),
        "the worktrees: {copied:#?}"
    );
}

/// verify in-process, with no user settings.
fn worktree_check(dir: &Path) -> (Status, String) {
    let user = tempdir().unwrap();
    let p = Project::load_state(dir).unwrap();
    let checks = verify(
        &p,
        dir,
        &Options {
            run_claude: false,
            run_check: false,
            user_settings: Some(user.path().join("settings.json")),
        },
    );
    let c = checks
        .iter()
        .find(|c| c.name.contains("worktree"))
        .unwrap_or_else(|| panic!("no worktree check: {checks:#?}"));
    (c.status, c.detail.clone())
}

#[test]
fn verify_warns_when_a_worktree_would_miss_config() {
    let dir = tempdir().unwrap();
    git_ok(dir.path(), &["init", "-q"]);
    claude_project("check").scaffold(dir.path(), false).unwrap();
    let (status, detail) = worktree_check(dir.path());
    assert_eq!(status, Status::Pass, "{detail}");

    // Without ocgen's block the config is merely untracked: nothing copies it.
    fs::write(exclude_file(dir.path()), "").unwrap();
    let (status, detail) = worktree_check(dir.path());
    assert_eq!(status, Status::Warn);
    assert!(
        detail.contains("`.claude/agents/") && detail.contains("ocgen doctor"),
        "{detail}"
    );
}

// ------------------------------------------- a plain `git worktree add` --

/// What the main session's Bash call hands the PostToolUse hook.
fn bash_call(command: &str, cwd: &Path) -> String {
    serde_json::json!({
        "session_id": "s", "hook_event_name": "PostToolUse", "tool_name": "Bash",
        "tool_input": { "command": command },
        "tool_response": { "stdout": "", "stderr": "", "interrupted": false },
        "cwd": ocgen::paths::for_shell(cwd),
    })
    .to_string()
}

fn hook_env(project: &Path) -> std::collections::HashMap<String, String> {
    [(
        "CLAUDE_PROJECT_DIR".to_string(),
        ocgen::paths::for_shell(project),
    )]
    .into_iter()
    .collect()
}

/// The hook's PostToolUse output: (note for Claude, message for the user).
fn notes(o: &ocgen::hooks::Outcome) -> (String, String) {
    assert_eq!(o.code, 0, "{o:?}");
    if o.stdout.trim().is_empty() {
        return (String::new(), String::new());
    }
    let v: serde_json::Value = serde_json::from_str(o.stdout.trim()).unwrap();
    let text = |p: &str| {
        v.pointer(p)
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string()
    };
    (
        text("/hookSpecificOutput/additionalContext"),
        text("/systemMessage"),
    )
}

/// A repository with one commit (a worktree needs one), its Claude config
/// generated and kept out of git, plus what isn't config: notes, runtime
/// state and the worktrees folder, which a worktree never gets.
fn repo_with_config(top: &Path) -> PathBuf {
    let main = top.join("main");
    fs::create_dir_all(&main).unwrap();
    git_ok(&main, &["init", "-q"]);
    fs::write(main.join("README"), "x\n").unwrap();
    fs::write(main.join(".gitignore"), ".env\n").unwrap();
    git_ok(&main, &["add", "README", ".gitignore"]);
    git_ok(&main, &["commit", "-q", "-m", "init"]);
    claude_project("plain-wt").scaffold(&main, false).unwrap();
    for (rel, body) in [
        (".env", "KEY=1\n"),
        (".claude/agent-memory/reviewer/MEMORY.md", "remembered\n"),
        (".claude/notes/study.md", "a note\n"),
        (".claude/worktrees/w1/x", "x\n"),
    ] {
        let path = main.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    main
}

/// The heads-up that started this: a lead made a worktree with a plain `git
/// worktree add`, which checks out only committed files, so a worker there
/// started with no rules, hooks or settings — no authorship rule, no
/// attribution setting. After the lead's command, the worktree gets what
/// Claude Code copies into the worktrees it makes itself.
#[test]
fn a_plain_git_worktree_gets_the_config_claude_code_would_copy() {
    let top = tempdir().unwrap();
    let main = repo_with_config(top.path());
    git_ok(&main, &["worktree", "add", "-q", "../pr1"]);
    let wt = top.path().join("pr1");
    assert!(!wt.join(".claude/rules/ocgen-workflow.md").exists());

    let want = worktree_copy(&main);
    assert_eq!(
        gitcheck::include_files(&main).unwrap(),
        {
            let mut w = want.clone();
            w.sort();
            w
        },
        "the files Claude Code would copy"
    );

    let o = ocgen::hooks::run(
        "worktree-config",
        &bash_call("git worktree add ../pr1 -b pr1", &main),
        &hook_env(&main),
    );
    let (note, said) = notes(&o);
    for rel in &want {
        assert_eq!(
            fs::read(wt.join(rel)).ok(),
            fs::read(main.join(rel)).ok(),
            "{rel}"
        );
    }
    for rel in [
        ".claude/rules/ocgen-workflow.md",
        ".claude/settings.json",
        "CLAUDE.md",
        ".env",
        ".claude/agent-memory/reviewer/MEMORY.md",
    ] {
        assert!(wt.join(rel).is_file(), "{rel}");
    }
    let hook = first_file(&main, ".claude/hooks");
    assert!(wt.join(&hook).is_file(), "{hook}");
    // Notes, runtime state and the worktrees stay where they are.
    assert!(!wt.join(".claude/notes").exists());
    assert!(!wt.join(".claude/worktrees").exists());
    // The copies are git-ignored there too: the worktree has no changes.
    assert_eq!(
        git_ok(&wt, &["status", "--porcelain", "--untracked-files=all"]),
        ""
    );
    let shown = ocgen::paths::for_shell(&wt.canonicalize().unwrap());
    let n = want.len().to_string();
    assert!(
        note.contains(&shown) && note.contains(&n) && note.contains(".worktreeinclude"),
        "{note}"
    );
    assert!(said.contains(&shown) && said.contains(&n), "{said}");

    // Once there, the config is the worktree's own: nothing is copied again.
    fs::write(wt.join("CLAUDE.md"), "edited in the worktree\n").unwrap();
    let again = ocgen::hooks::run(
        "worktree-config",
        &bash_call("git worktree list", &main),
        &hook_env(&main),
    );
    assert_eq!(notes(&again), (String::new(), String::new()));
    assert_eq!(
        fs::read_to_string(wt.join("CLAUDE.md")).unwrap(),
        "edited in the worktree\n"
    );
}

/// Only a worktree command, run for real, starts a copy; a worktree that has
/// any of the config already is left as it is; the main checkout is never
/// written.
#[test]
fn the_copy_waits_for_a_worktree_command_and_never_overwrites() {
    let top = tempdir().unwrap();
    let main = repo_with_config(top.path());
    git_ok(&main, &["worktree", "add", "-q", "../wt"]);
    let wt = top.path().join("wt");

    let o = ocgen::hooks::run("worktree-config", &bash_call("ls", &main), &hook_env(&main));
    assert_eq!(notes(&o), (String::new(), String::new()));
    assert!(!wt.join(".claude").exists());

    // verify's probe decides but changes nothing.
    let mut probe = hook_env(&main);
    probe.insert("OCGEN_HOOK_PROBE".into(), "1".into());
    let o = ocgen::hooks::run(
        "worktree-config",
        &bash_call("git worktree add ../wt", &main),
        &probe,
    );
    assert_eq!(notes(&o), (String::new(), String::new()));
    assert!(!wt.join(".claude").exists());

    // A worktree that already has some of it is someone's own setup.
    fs::write(wt.join("CLAUDE.md"), "mine\n").unwrap();
    let before = git_ok(
        &main,
        &[
            "status",
            "--porcelain",
            "--ignored",
            "--untracked-files=all",
        ],
    );
    let o = ocgen::hooks::run(
        "worktree-config",
        &bash_call("git -C . worktree add ../wt", &main),
        &hook_env(&main),
    );
    assert_eq!(notes(&o), (String::new(), String::new()));
    assert_eq!(fs::read_to_string(wt.join("CLAUDE.md")).unwrap(), "mine\n");
    assert!(!wt.join(".claude").exists());
    assert_eq!(
        git_ok(
            &main,
            &[
                "status",
                "--porcelain",
                "--ignored",
                "--untracked-files=all"
            ]
        ),
        before
    );
}

/// A project in a subfolder fills its own folder of the worktree, from its own
/// `.worktreeinclude`, and nothing above it.
#[test]
fn a_project_in_a_subfolder_fills_its_folder_of_the_worktree() {
    let top = tempdir().unwrap();
    let main = top.path().join("main");
    let svc = main.join("svc/api");
    fs::create_dir_all(&svc).unwrap();
    git_ok(&main, &["init", "-q"]);
    fs::write(svc.join("README"), "x\n").unwrap();
    git_ok(&main, &["add", "svc/api/README"]);
    git_ok(&main, &["commit", "-q", "-m", "init"]);
    claude_project("svc").scaffold(&svc, false).unwrap();
    git_ok(&main, &["worktree", "add", "-q", "../wt"]);
    let wt = top.path().join("wt");

    let o = ocgen::hooks::run(
        "worktree-config",
        &bash_call("cd ../.. && git worktree add ../wt", &svc),
        &hook_env(&svc),
    );
    let (note, _) = notes(&o);
    assert!(!note.is_empty(), "{o:?}");
    for rel in [
        ".claude/settings.json",
        ".claude/rules/ocgen-workflow.md",
        "CLAUDE.md",
    ] {
        assert_eq!(
            fs::read(wt.join("svc/api").join(rel)).ok(),
            fs::read(svc.join(rel)).ok(),
            "{rel}"
        );
    }
    assert!(!wt.join(".claude").exists());
    assert!(!wt.join("CLAUDE.md").exists());
}

/// Every project gets the hook, after a Bash command that names a worktree
/// (the hook's `if`); its script stand-in, for a machine without a matching
/// ocgen, says nothing. The plugin's copy has no `.worktreeinclude` to read.
#[test]
fn worktree_commands_run_the_config_hook() {
    let dir = tempdir().unwrap();
    let mut p = claude_project("hooked");
    p.claude.output.plugin = true;
    p.claude.output.project = true;
    p.scaffold(dir.path(), false).unwrap();
    let table = |rel: &str| -> Vec<serde_json::Value> {
        let v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join(rel)).unwrap()).unwrap();
        v["hooks"]["PostToolUse"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|g| g["matcher"] == "Bash")
            .flat_map(|g| g["hooks"].as_array().unwrap().clone())
            .filter(|h| {
                h["command"]
                    .as_str()
                    .unwrap_or("")
                    .contains("worktree-config")
            })
            .collect()
    };
    let hooks = table(".claude/settings.json");
    assert_eq!(hooks.len(), 1, "{hooks:#?}");
    assert_eq!(hooks[0]["if"], "Bash(*worktree*)");
    assert!(hooks[0]["command"]
        .as_str()
        .unwrap()
        .contains("ocgen hook worktree-config"));
    assert!(table("plugin/hooked/hooks/hooks.json").is_empty());
    assert!(ocgen::hooks::NAMES.contains(&"worktree-config"));

    let script = dir.path().join(".claude/hooks/worktree-config.sh");
    let mut child = Command::new("sh")
        .arg(&script)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write as _;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(bash_call("git worktree add ../x", dir.path()).as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        (
            out.status.code(),
            out.stdout.as_slice(),
            out.stderr.as_slice()
        ),
        (Some(0), &b""[..], &b""[..])
    );
}
