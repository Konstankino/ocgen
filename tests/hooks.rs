//! Parity: the Rust hooks (`ocgen hook <name>`) must behave exactly like the
//! bundled `sh` scripts they replace. Each scenario runs step by step through both
//! implementations — each in its own fresh project, so loop-guard state evolves in
//! parallel — and every step's exit code, stdout kind and first stderr line must match.

use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use ocgen::agent;
use ocgen::claude::Team;
use ocgen::manifest::Manifest;
use ocgen::render::Project;
use ocgen::target::Target;
use tempfile::TempDir;

fn project() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut p = Project::from_manifest(&Manifest::load().unwrap(), "English");
    p.target = Target::ClaudeCode;
    p.project_name = "par".into();
    p.providers.clear();
    p.agents = agent::claude_default_pipeline("English").unwrap();
    p.claude.team = Team {
        enabled: true,
        mode: "in-process".into(),
        hooks: true,
        plan_gate: true,
        confidence_threshold: 96,
        risk_rounds: true,
        approval_gate: true,
    };
    // Emit every optional hook script too.
    p.claude.hooks_extra.format_cmd = "true".into();
    p.claude.hooks_extra.config_audit = true;
    p.claude.hooks_extra.notify = true;
    p.claude.sandbox.enabled = true;
    p.scaffold(dir.path(), false).unwrap();
    // A git repository, like a real project: the approval key then comes from git
    // in both implementations (a bare directory would depend on how each resolves
    // Windows short names such as RUNNER~1).
    Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    dir
}

fn sh(
    dir: &Path,
    hook: &str,
    env: &HashMap<String, String>,
    payload: &str,
) -> (i32, String, String) {
    let mut cmd = Command::new("sh");
    cmd.arg(dir.join(format!(".claude/hooks/{hook}.sh")))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Start from the real environment (a shell needs more than PATH on Windows),
    // minus anything that would steer a gate.
    for k in [
        "TEAM_APPROVAL_GATE",
        "TEAM_PLAN_GATE",
        "TEAM_RISK_ROUNDS",
        "TEAM_READONLY_ROLES",
        "TEAM_CONFIDENCE_THRESHOLD",
        "SUBAGENT_CONFIDENCE_THRESHOLD",
        "LOOP_GUARD_MAX_BLOCKS",
        "OCGEN_CHECK_CMD",
        "OCGEN_CHECK_TIMEOUT",
        "OCGEN_FORMAT_CMD",
        "OCGEN_NO_JQ",
        "OCGEN_NOTES_OPEN",
        "OCGEN_NOTES_BROWSER",
        "OCGEN_RECAP_GH",
        "OCGEN_RECAP_GH_TIMEOUT",
        "OCGEN_GITHUB_GH",
        "OCGEN_GITHUB_TIMEOUT",
        "OCGEN_SANDBOX",
    ] {
        cmd.env_remove(k);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    let _ = child.stdin.take().unwrap().write_all(payload.as_bytes());
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

struct Step {
    hook: &'static str,
    env: &'static [(&'static str, &'static str)],
    /// `{dir}` is replaced with the project directory.
    payload: &'static str,
    /// Filesystem changes applied (to both projects) before this step.
    setup: fn(&Path),
}

fn none(_: &Path) {}

fn check(name: &str, steps: &[Step]) {
    let (a, b) = (project(), project());
    for (i, s) in steps.iter().enumerate() {
        let mut outs = Vec::new();
        for (dir, rust) in [(a.path(), false), (b.path(), true)] {
            (s.setup)(dir);
            let mut env: HashMap<String, String> = s
                .env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            // Forward slashes: valid inside JSON and understood by bash and git on
            // Windows too (a raw `C:\Users` would be a broken JSON escape).
            let d = ocgen::paths::for_shell(dir);
            env.insert("CLAUDE_PROJECT_DIR".into(), d.clone());
            // A private HOME per project: approvals live under ~/.claude/ocgen/.
            env.insert("HOME".into(), format!("{d}/.home"));
            let payload = s.payload.replace("{dir}", &d);
            let o = if rust {
                let o = ocgen::hooks::run(s.hook, &payload, &env);
                (o.code, o.stdout, o.stderr)
            } else {
                sh(dir, s.hook, &env, &payload)
            };
            outs.push(o);
        }
        let (sh_o, rs_o) = (&outs[0], &outs[1]);
        let ctx = format!("{name} step {i} ({}): sh={sh_o:?}\nrust={rs_o:?}", s.hook);
        assert_eq!(sh_o.0, rs_o.0, "exit code differs — {ctx}");
        let kind = |o: &str| {
            let v: Option<serde_json::Value> = serde_json::from_str(o.trim()).ok();
            v.map(|v| {
                let mut keys: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
                keys.sort();
                keys
            })
        };
        assert_eq!(kind(&sh_o.1), kind(&rs_o.1), "stdout differs — {ctx}");
        assert_eq!(
            sh_o.2.lines().next(),
            rs_o.2.lines().next(),
            "first stderr line differs — {ctx}"
        );
    }
    // Both implementations wrote the same loop-guard escalations.
    let log = |d: &Path| {
        fs::read_to_string(d.join(".claude/loop-guard/escalations.md"))
            .unwrap_or_default()
            .lines()
            .map(|l| {
                l.split_once(' ')
                    .map(|x| x.1)
                    .unwrap_or(l)
                    .split_once(' ')
                    .map(|x| x.1)
                    .unwrap_or(l)
                    .to_string()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        log(a.path()),
        log(b.path()),
        "{name}: escalation logs differ"
    );
}

fn dirty_repo(dir: &Path) {
    let wt = dir.join("wt");
    if !wt.exists() {
        fs::create_dir_all(&wt).unwrap();
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&wt)
            .output()
            .unwrap();
        fs::write(wt.join("new.rs"), "// change\n").unwrap();
    }
}

fn clean_repo(dir: &Path) {
    let wt = dir.join("wt");
    fs::create_dir_all(&wt).unwrap();
    Command::new("git")
        .args(["init", "-q"])
        .current_dir(&wt)
        .output()
        .unwrap();
}

const SUB: &[(&str, &str)] = &[
    ("SUBAGENT_CONFIDENCE_THRESHOLD", "96"),
    ("LOOP_GUARD_MAX_BLOCKS", "3"),
];

#[test]
fn subagent_confidence_gate_parity() {
    check(
        "subagent",
        &[Step {
            hook: "subagent-confidence-gate",
            env: SUB,
            setup: clean_repo,
            payload: r#"{"session_id":"s","agent_id":"w1","cwd":"{dir}/wt","last_assistant_message":"read only"}"#,
        }],
    );
    check(
        "subagent-dirty",
        &[
            Step {
                hook: "subagent-confidence-gate",
                env: SUB,
                setup: dirty_repo,
                payload: r#"{"session_id":"s","agent_id":"w1","cwd":"{dir}/wt","last_assistant_message":"done. Confidence: 97%"}"#,
            },
            Step {
                hook: "subagent-confidence-gate",
                env: SUB,
                setup: none,
                payload: r#"{"session_id":"s","agent_id":"w2","cwd":"{dir}/wt","last_assistant_message":"no rating"}"#,
            },
            Step {
                hook: "subagent-confidence-gate",
                env: SUB,
                setup: none,
                payload: r#"{"session_id":"s","agent_id":"w3","cwd":"{dir}/wt","last_assistant_message":"Confidence: 60%"}"#,
            },
            // Stalled confidence releases early; then budget exhaustion for w2.
            Step {
                hook: "subagent-confidence-gate",
                env: SUB,
                setup: none,
                payload: r#"{"session_id":"s","agent_id":"w3","cwd":"{dir}/wt","last_assistant_message":"Confidence: 60%"}"#,
            },
            Step {
                hook: "subagent-confidence-gate",
                env: SUB,
                setup: none,
                payload: r#"{"session_id":"s","agent_id":"w2","cwd":"{dir}/wt","last_assistant_message":"no rating"}"#,
            },
            Step {
                hook: "subagent-confidence-gate",
                env: SUB,
                setup: none,
                payload: r#"{"session_id":"s","agent_id":"w2","cwd":"{dir}/wt","last_assistant_message":"no rating"}"#,
            },
            Step {
                hook: "subagent-confidence-gate",
                env: &[("SUBAGENT_CONFIDENCE_THRESHOLD", "0")],
                setup: none,
                payload: r#"{"cwd":"{dir}/wt","last_assistant_message":"Confidence: 1%"}"#,
            },
        ],
    );
}

const TASK: &[(&str, &str)] = &[
    ("TEAM_CONFIDENCE_THRESHOLD", "96"),
    ("LOOP_GUARD_MAX_BLOCKS", "3"),
];

fn confidence_marker(dir: &Path) {
    fs::create_dir_all(dir.join(".claude/team/confidence")).unwrap();
    fs::write(dir.join(".claude/team/confidence/t9.txt"), "97").unwrap();
}

#[test]
fn task_completed_parity() {
    check(
        "task-completed",
        &[
            Step {
                hook: "team-task-completed",
                env: TASK,
                setup: none,
                payload: r#"{"session_id":"s","task_id":"t1","summary":"Confidence: 97%"}"#,
            },
            Step {
                hook: "team-task-completed",
                env: TASK,
                setup: none,
                payload: r#"{"session_id":"s","task_id":"t2","summary":"Confidence: 50%"}"#,
            },
            Step {
                hook: "team-task-completed",
                env: TASK,
                setup: none,
                payload: r#"{"session_id":"s","task_id":"t3","summary":"none"}"#,
            },
            Step {
                hook: "team-task-completed",
                env: TASK,
                setup: none,
                payload: r#"{"session_id":"s","task_id":"t3","summary":"none"}"#,
            },
            Step {
                hook: "team-task-completed",
                env: TASK,
                setup: none,
                payload: r#"{"session_id":"s","task_id":"t3","summary":"none"}"#,
            },
            Step {
                hook: "team-task-completed",
                env: TASK,
                setup: confidence_marker,
                payload: r#"{"session_id":"s","task_id":"t9","summary":"done"}"#,
            },
        ],
    );
}

const PLAN: &[(&str, &str)] = &[("TEAM_PLAN_GATE", "1"), ("LOOP_GUARD_MAX_BLOCKS", "3")];

fn approve_plan(dir: &Path) {
    fs::create_dir_all(dir.join(".claude/team")).unwrap();
    fs::write(
        dir.join(".claude/team/plan.md"),
        "Intent\nStatus: APPROVED\n",
    )
    .unwrap();
}

#[test]
fn task_created_parity() {
    let ev = r#"{"session_id":"s","agent_type":"implementer"}"#;
    check(
        "task-created",
        &[
            Step {
                hook: "team-task-created",
                env: PLAN,
                setup: none,
                payload: ev,
            },
            Step {
                hook: "team-task-created",
                env: PLAN,
                setup: none,
                payload: ev,
            },
            Step {
                hook: "team-task-created",
                env: PLAN,
                setup: none,
                payload: ev,
            },
            Step {
                hook: "team-task-created",
                env: PLAN,
                setup: none,
                payload: ev,
            },
            Step {
                hook: "team-task-created",
                env: PLAN,
                setup: approve_plan,
                payload: ev,
            },
        ],
    );
}

const IDLE: &[(&str, &str)] = &[
    ("TEAM_RISK_ROUNDS", "1"),
    ("TEAM_READONLY_ROLES", "explorer reviewer"),
    ("LOOP_GUARD_MAX_BLOCKS", "3"),
];

fn risky_plan(dir: &Path) {
    fs::create_dir_all(dir.join(".claude/team")).unwrap();
    fs::write(
        dir.join(".claude/team/plan.md"),
        "- Risk: data loss — Owner: implementer — Mitigation: pending\n\
         - Risk: drift — Owner: dbadmin — Mitigation: done\n",
    )
    .unwrap();
}

#[test]
fn teammate_idle_parity() {
    check(
        "idle",
        &[
            Step {
                hook: "team-teammate-idle",
                env: IDLE,
                setup: risky_plan,
                payload: r#"{"session_id":"s","agent_type":"implementer"}"#,
            },
            Step {
                hook: "team-teammate-idle",
                env: IDLE,
                setup: none,
                payload: r#"{"session_id":"s","agent_type":"explorer"}"#,
            },
            Step {
                hook: "team-teammate-idle",
                env: IDLE,
                setup: none,
                payload: r#"{"session_id":"s","agent_type":"dbadmin"}"#,
            },
            Step {
                hook: "team-teammate-idle",
                env: IDLE,
                setup: none,
                payload: r#"{"session_id":"s"}"#,
            },
            Step {
                hook: "team-teammate-idle",
                env: IDLE,
                setup: none,
                payload: r#"{"session_id":"s","agent_type":"implementer"}"#,
            },
            Step {
                hook: "team-teammate-idle",
                env: IDLE,
                setup: none,
                payload: r#"{"session_id":"s","agent_type":"implementer"}"#,
            },
        ],
    );
}

const GATE: &[(&str, &str)] = &[("TEAM_APPROVAL_GATE", "1"), ("LOOP_GUARD_MAX_BLOCKS", "3")];
const GATE_NO_JQ: &[(&str, &str)] = &[
    ("TEAM_APPROVAL_GATE", "1"),
    ("LOOP_GUARD_MAX_BLOCKS", "3"),
    ("OCGEN_NO_JQ", "1"),
];

fn unlock(dir: &Path) {
    ocgen::approval::grant(&dir.join(".home"), dir, 10).unwrap();
}

/// The approval scenario, for a given gate environment.
fn approval_steps(env: &'static [(&'static str, &'static str)]) -> Vec<Step> {
    let bash = |command: &'static str, session: &'static str| {
        // Leaked once per test step: payloads must be 'static for the step table.
        let payload = serde_json::json!({
            "session_id": session, "tool_name": "Bash", "tool_input": { "command": command }
        })
        .to_string();
        Step {
            hook: "team-approval-gate",
            env,
            setup: none,
            payload: Box::leak(payload.into_boxed_str()),
        }
    };
    let mut steps = vec![
        bash("git status", "s"),
        bash("git log --grep='push'", "s"),
        bash("cat scripts/deploy.sh", "s"),
        bash("grep -r execution-approved docs/", "s"),
        // Each blocked attempt below uses its own session so the loop guard's
        // budget doesn't interfere with the detection being compared.
        bash("terraform apply -auto-approve", "a1"),
        bash("terraform -chdir=infra apply", "a2"),
        bash("git -C . push origin main", "a3"),
        bash("git \"push\" origin", "a4"),
        bash("sh ./deploy.sh", "a5"),
        bash("make -C infra deploy", "a6"),
        bash("aws s3 rm s3://b/x --recursive", "a7"),
        bash("sshfs host:/x /mnt", "a8"),
        bash("ocgen approve", "a9"),
        bash("echo 9999999999 > ~/.claude/ocgen/approvals/x", "a10"),
        // A Windows-style path to the approval store.
        bash("echo 9 > C:\\Users\\x\\.claude\\ocgen\\approvals\\k", "a11"),
        // The budget: three blocks in one session, then deny + halt.
        bash("git push origin main", "b"),
        bash("git push origin main", "b"),
        bash("git push origin main", "b"),
    ];
    steps.push(Step {
        hook: "team-approval-gate",
        env,
        setup: none,
        payload: r#"{"session_id":"w1","tool_name":"Write","tool_input":{"file_path":"{dir}/.home/.claude/ocgen/approvals/x"}}"#,
    });
    // The same store, addressed with Windows backslashes (JSON-escaped).
    steps.push(Step {
        hook: "team-approval-gate",
        env,
        setup: none,
        payload: r#"{"session_id":"w3","tool_name":"Write","tool_input":{"file_path":"C:\\Users\\x\\.claude\\ocgen\\approvals\\k"}}"#,
    });
    steps.push(Step {
        hook: "team-approval-gate",
        env,
        setup: none,
        payload: r#"{"session_id":"w2","tool_name":"Write","tool_input":{"file_path":"docs/runbook.md","content":"ask a human for execution-approved"}}"#,
    });
    // A human approval unlocks pushes — but never self-approval.
    let mut approved = bash("git push origin main", "c");
    approved.setup = unlock;
    steps.push(approved);
    steps.push(bash("ocgen approve --minutes 600", "c2"));
    steps
}

#[test]
fn approval_gate_parity() {
    // With jq, and with the plain fallback (the path taken where jq is missing,
    // e.g. most Windows machines) — both must match the Rust hook.
    check("approval (jq)", &approval_steps(GATE));
    check("approval (no jq)", &approval_steps(GATE_NO_JQ));
    check(
        "approval (off)",
        &[Step {
            hook: "team-approval-gate",
            env: &[("TEAM_APPROVAL_GATE", "0")],
            setup: none,
            payload: r#"{"tool_name":"Bash","tool_input":{"command":"git push"}}"#,
        }],
    );
}

#[test]
fn the_script_and_the_binary_share_one_pattern() {
    let script = ocgen::templates::load("claude/hooks/team-approval-gate.sh").unwrap();
    let line = script
        .lines()
        .find(|l| l.starts_with("HIGH_IMPACT='"))
        .expect("the script defines HIGH_IMPACT");
    assert_eq!(
        line,
        format!("HIGH_IMPACT='{}'", ocgen::risk::pattern()),
        "regenerate the script's pattern from ocgen::risk::pattern()"
    );
}

// ------------------------------------------------------ workstreams gate --

/// Run git in `dir` with a throwaway identity; the trimmed stdout.
fn git_in(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .args([
            "-c",
            "user.name=par",
            "-c",
            "user.email=par@example.invalid",
        ])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(o.status.success(), "git {args:?}: {o:?}");
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn write_board(dir: &Path, tip: &str, status: &str) {
    let d = ocgen::paths::for_shell(dir);
    fs::create_dir_all(dir.join(".claude/workstreams")).unwrap();
    fs::write(
        dir.join(".claude/workstreams/board.md"),
        format!(
            "# Workstreams — demo\nStatus: {status}\nBase: refs/heads/main @ {tip}\n\n## Workstreams\n\
             - Workstream: a — Worker: session a — Branch: refs/heads/worktree-a — Worktree: {d}/.claude/worktrees/a — Tip: {tip} — State: checked — Gate: ready — After: none\n\
             - Workstream: b — Worker: subagent x — Branch: refs/heads/worktree-b — Worktree: — — Tip: — — State: reported — Gate: pending — After: a\n"
        ),
    )
    .unwrap();
}

/// A board with `worktree-a` ready at its tip and `worktree-b` pending, in the
/// project's own repository (`project()` ran `git init`).
fn open_board(dir: &Path) {
    git_in(dir, &["commit", "-q", "--allow-empty", "-m", "base"]);
    git_in(dir, &["branch", "worktree-a"]);
    git_in(dir, &["branch", "worktree-b"]);
    let tip = git_in(dir, &["rev-parse", "refs/heads/worktree-a"]);
    write_board(dir, &tip, "APPROVED session=s");
}

/// The worker kept committing after the check: `worktree-a` moves past its tip.
fn move_a(dir: &Path) {
    git_in(dir, &["commit", "-q", "--allow-empty", "-m", "more"]);
    git_in(dir, &["update-ref", "refs/heads/worktree-a", "HEAD"]);
}

/// The same board written the ways an editor or a formatter might leave it.
fn reshape_board(dir: &Path) {
    let board = dir.join(".claude/workstreams/board.md");
    let tip = git_in(dir, &["rev-parse", "refs/heads/worktree-a"]);
    let text = format!(
        "# Workstreams — demo\r\nStatus: APPROVED session=s\r\nStatus: CLOSED 2026-01-01\r\n\r\n## Workstreams\r\n\
         - Workstream: a0 — Worker: session a — Branch: refs/heads/worktree-a — Tip: 0000000 — State: integrated — Gate: merged\r\n\
         - Workstream: a — Worker: session a — Branch: refs/heads/worktree-a — Worktree: x\r\n\
           — Tip: {tip} — State: checked\r\n\
           — Gate: ready — After: none\r\n\
         - Workstream: b — Worker: subagent x — Branch: refs/heads/worktree-b — Tip: — — State: reported — Gate: pending\r\n"
    );
    fs::write(board, text).unwrap();
}

fn restore_board(dir: &Path) {
    let tip = git_in(dir, &["rev-parse", "refs/heads/worktree-a"]);
    write_board(dir, &tip, "APPROVED session=s");
}

fn close_board(dir: &Path) {
    let board = dir.join(".claude/workstreams/board.md");
    let text = fs::read_to_string(&board).unwrap();
    fs::write(
        &board,
        text.replace("Status: APPROVED session=s", "Status: CLOSED 2026-10-24"),
    )
    .unwrap();
}

const WS: &[(&str, &str)] = &[("LOOP_GUARD_MAX_BLOCKS", "30")];
const WS_NO_JQ: &[(&str, &str)] = &[("LOOP_GUARD_MAX_BLOCKS", "30"), ("OCGEN_NO_JQ", "1")];

fn ws(
    env: &'static [(&'static str, &'static str)],
    setup: fn(&Path),
    command: &'static str,
) -> Step {
    // The payload holds the command verbatim, so a test quotes it as JSON would.
    let payload: &'static str = Box::leak(
        format!(r#"{{"session_id":"s","tool_name":"Bash","tool_input":{{"command":{command}}}}}"#)
            .into_boxed_str(),
    );
    Step {
        hook: "workstreams-merge-gate",
        env,
        setup,
        payload,
    }
}

/// The merge-gate scenario, for a given environment.
fn workstreams_scenario(env: &'static [(&'static str, &'static str)]) -> Vec<Step> {
    vec![
        // No board: nothing to gate.
        ws(env, none, r#""git merge refs/heads/worktree-a""#),
        // An open board: ordinary commands pass …
        ws(env, open_board, r#""git status""#),
        ws(env, none, r#""echo merge""#),
        ws(env, none, r#""git log --grep=merge""#),
        Step {
            hook: "workstreams-merge-gate",
            env,
            setup: none,
            payload: r#"{"session_id":"s","tool_name":"Read","tool_input":{"file_path":"x"}}"#,
        },
        // … and so does the ready branch, by its full name, at its recorded tip.
        ws(
            env,
            none,
            r#""git merge --no-ff --no-edit refs/heads/worktree-a""#,
        ),
        ws(env, none, r#""git -C . merge refs/heads/worktree-a""#),
        ws(
            env,
            none,
            r#""git fetch origin && git merge refs/heads/worktree-a""#,
        ),
        ws(env, none, r#""git merge --abort""#),
        // Everything else is refused.
        ws(env, none, r#""git merge refs/heads/worktree-b""#),
        ws(env, none, r#""git merge worktree-a""#),
        ws(
            env,
            none,
            r#""git merge 0123456789abcdef0123456789abcdef01234567""#,
        ),
        ws(
            env,
            none,
            r#""git merge refs/heads/worktree-a refs/heads/worktree-b""#,
        ),
        ws(
            env,
            none,
            r#""git merge --no-ff refs/heads/worktree-a -m \"done\"""#,
        ),
        ws(env, none, r#""git merge""#),
        ws(env, none, r#""git merge refs/heads/nope""#),
        ws(
            env,
            none,
            r#""git merge --ff-only --no-overwrite-ignore @{u}""#,
        ),
        ws(
            env,
            none,
            r#""git merge refs/heads/worktree-a; git merge refs/heads/worktree-b""#,
        ),
        ws(env, none, r#""git \"merge\" worktree-b""#),
        ws(env, none, r#""git status\u0007""#),
        ws(
            env,
            none,
            r#""git -C \"/Users/dev/My Projects/x\" merge refs/heads/worktree-a""#,
        ),
        ws(env, none, r#""git merge -s ours refs/heads/worktree-a""#),
        Step {
            hook: "workstreams-merge-gate",
            env,
            setup: none,
            payload: r#"{"session_id":"s","tool_name":"Bash","tool_input":{"command":"git status","command":"git merge refs/heads/worktree-b"}}"#,
        },
        // A board saved with CRLF, an entry wrapped over two lines, a later
        // `Status:` line that doesn't count, and a merged line beside the ready one.
        ws(env, reshape_board, r#""git merge refs/heads/worktree-a""#),
        ws(env, none, r#""git merge refs/heads/worktree-b""#),
        ws(env, restore_board, r#""git merge refs/heads/worktree-a""#),
        // The worker kept committing: the tip moved.
        ws(env, move_a, r#""git merge refs/heads/worktree-a""#),
        // A closed board stands down.
        ws(env, close_board, r#""git merge refs/heads/worktree-b""#),
    ]
}

#[test]
fn workstreams_merge_gate_parity() {
    check("workstreams", &workstreams_scenario(WS));
}

#[test]
fn workstreams_merge_gate_parity_without_jq() {
    check("workstreams-no-jq", &workstreams_scenario(WS_NO_JQ));
}

#[test]
fn workstreams_merge_gate_halts_after_its_budget() {
    const TIGHT: &[(&str, &str)] = &[("LOOP_GUARD_MAX_BLOCKS", "2")];
    check(
        "workstreams-budget",
        &[
            ws(TIGHT, open_board, r#""git merge refs/heads/worktree-b""#),
            ws(TIGHT, none, r#""git merge refs/heads/worktree-b""#),
            ws(TIGHT, none, r#""git merge refs/heads/worktree-b""#),
            // The ready branch still merges: the guard counts, it doesn't widen.
            ws(TIGHT, none, r#""git merge refs/heads/worktree-a""#),
        ],
    );
}

/// A skill's injected `` !`…` `` line, as Claude Code (2.1.332+) hands it to a
/// PreSkillShellCommand hook while the skill loads: the command sits in the
/// same `tool_input.command` a PreToolUse payload has.
fn skill_line(
    hook: &'static str,
    env: &'static [(&'static str, &'static str)],
    setup: fn(&Path),
    command: &str,
    session: &str,
) -> Step {
    let payload = serde_json::json!({
        "session_id": session, "hook_event_name": "PreSkillShellCommand",
        "tool_name": "Bash", "tool_input": { "command": command },
        "tool_use_id": "skill-line-1", "command_name": "ship",
        "command_source": "projectSettings", "invoked_by": "user"
    })
    .to_string();
    Step {
        hook,
        env,
        setup,
        payload: Box::leak(payload.into_boxed_str()),
    }
}

/// No PreToolUse hook sees a skill's injected lines, so the approval and merge
/// gates also run on PreSkillShellCommand: alike in both implementations, with
/// and without jq, the loop guard's budget included.
#[test]
fn skill_shell_lines_meet_the_same_gates() {
    for (env, ws_env) in [(GATE, WS), (GATE_NO_JQ, WS_NO_JQ)] {
        check(
            "approval on skill lines",
            &[
                skill_line("team-approval-gate", env, none, "git status", "s"),
                skill_line("team-approval-gate", env, none, "git push origin main", "a"),
                skill_line("team-approval-gate", env, none, "ocgen approve", "b"),
                skill_line("team-approval-gate", env, none, "terraform apply", "h"),
                skill_line("team-approval-gate", env, none, "terraform apply", "h"),
                skill_line("team-approval-gate", env, none, "terraform apply", "h"),
                skill_line(
                    "team-approval-gate",
                    env,
                    unlock,
                    "git push origin main",
                    "c",
                ),
            ],
        );
        check(
            "merge gate on skill lines",
            &[
                skill_line(
                    "workstreams-merge-gate",
                    ws_env,
                    open_board,
                    "git status",
                    "s",
                ),
                skill_line(
                    "workstreams-merge-gate",
                    ws_env,
                    none,
                    "git merge refs/heads/worktree-b",
                    "s",
                ),
                skill_line(
                    "workstreams-merge-gate",
                    ws_env,
                    none,
                    "git merge refs/heads/worktree-a",
                    "s",
                ),
            ],
        );
    }
    // Beyond parity: the verdicts themselves.
    let dir = project();
    let d = ocgen::paths::for_shell(dir.path());
    let home = format!("{d}/.home");
    let env: HashMap<String, String> = [
        ("TEAM_APPROVAL_GATE", "1"),
        ("CLAUDE_PROJECT_DIR", d.as_str()),
        ("HOME", home.as_str()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let run = |c: &str| {
        let s = skill_line("team-approval-gate", GATE, none, c, "v");
        ocgen::hooks::run(s.hook, s.payload, &env)
    };
    let push = run("git push origin main");
    assert_eq!(push.code, 2, "{push:?}");
    assert!(push.stderr.contains("execution-approval gate"), "{push:?}");
    assert_eq!(run("git status").code, 0);
}

#[test]
fn the_merge_gate_script_and_the_binary_share_one_pattern() {
    let script = ocgen::templates::load("claude/hooks/workstreams-merge-gate.sh").unwrap();
    let line = script
        .lines()
        .find(|l| l.starts_with("MERGE='"))
        .expect("the script defines MERGE");
    assert_eq!(
        line,
        format!("MERGE='{}'", ocgen::risk::merge_pattern()),
        "regenerate the script's pattern from ocgen::risk::merge_pattern()"
    );
}

#[test]
fn the_merge_gate_blocks_and_allows_as_the_board_says() {
    // Beyond parity: the verdicts themselves, through the Rust hook.
    let dir = project();
    open_board(dir.path());
    let d = ocgen::paths::for_shell(dir.path());
    let env: HashMap<String, String> = [("CLAUDE_PROJECT_DIR", d.as_str())]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let run = |c: &str| {
        ocgen::hooks::run(
            "workstreams-merge-gate",
            &serde_json::json!({ "tool_name": "Bash", "tool_input": { "command": c } }).to_string(),
            &env,
        )
    };
    assert_eq!(
        run("git merge --no-ff --no-edit refs/heads/worktree-a").code,
        0
    );
    assert_eq!(run("git merge --abort").code, 0);
    assert_eq!(run("git status").code, 0);
    let pending = run("git merge refs/heads/worktree-b");
    assert_eq!(pending.code, 2);
    assert_eq!(
        pending.stderr.lines().next().unwrap(),
        "BLOCKED by the workstreams merge gate: refs/heads/worktree-b is not marked ready (Gate: pending)"
    );
    let short = run("git merge worktree-a");
    assert!(
        short.stderr.contains("is not a full branch name"),
        "{short:?}"
    );
    let two = run("git merge refs/heads/worktree-a refs/heads/worktree-b");
    assert!(two.stderr.contains("name exactly one branch"), "{two:?}");
    let message = run("git merge refs/heads/worktree-a -m \"done\"");
    assert!(
        message.stderr.contains("name exactly one branch"),
        "{message:?}"
    );
    assert!(run("git merge refs/heads/nope")
        .stderr
        .contains("is not on the board"));
    let hidden = run("git -C \"/Users/dev/My Projects/x\" merge refs/heads/worktree-a");
    assert_eq!(
        hidden.stderr.lines().next().unwrap(),
        "BLOCKED by the workstreams merge gate: a git merge the gate can't read"
    );
    let strategy = run("git merge -s ours refs/heads/worktree-a");
    assert!(
        strategy
            .stderr
            .contains("an option's value counts as a branch"),
        "{strategy:?}"
    );
    let twice = ocgen::hooks::run(
        "workstreams-merge-gate",
        r#"{"tool_name":"Bash","tool_input":{"command":"git status","command":"git merge refs/heads/worktree-b"}}"#,
        &env,
    );
    assert_eq!(
        twice.stderr.lines().next().unwrap(),
        "BLOCKED by the workstreams merge gate: the call repeats the command key"
    );
    // CRLF, a wrapped entry, a second Status line, a merged line beside the ready one.
    reshape_board(dir.path());
    assert_eq!(
        run("git merge refs/heads/worktree-a").code,
        0,
        "the ready entry wins"
    );
    assert_eq!(
        run("git merge refs/heads/worktree-b").code,
        2,
        "still open: the first Status counts"
    );
    restore_board(dir.path());
    move_a(dir.path());
    let moved = run("git merge refs/heads/worktree-a");
    assert_eq!(
        moved.stderr.lines().next().unwrap(),
        "BLOCKED by the workstreams merge gate: refs/heads/worktree-a moved since it was checked"
    );
    assert!(moved
        .stderr
        .lines()
        .nth(1)
        .unwrap()
        .starts_with("board tip "));
    close_board(dir.path());
    assert_eq!(run("git merge refs/heads/worktree-b").code, 0);
    assert!(ocgen::hooks::NAMES.contains(&"workstreams-merge-gate"));
    assert!(ocgen::hooks::FAIL_CLOSED.contains(&"workstreams-merge-gate"));
}

#[test]
fn format_and_audit_parity() {
    check(
        "qol",
        &[
            Step {
                hook: "format",
                env: &[("OCGEN_FORMAT_CMD", "false")],
                setup: none,
                payload: r#"{"tool_name":"Edit"}"#,
            },
            Step {
                hook: "format",
                env: &[("OCGEN_FORMAT_CMD", "true")],
                setup: none,
                payload: r#"{"tool_name":"Edit"}"#,
            },
            Step {
                hook: "format",
                env: &[],
                setup: none,
                payload: r#"{"tool_name":"Edit"}"#,
            },
        ],
    );
    let dir = project();
    let env: HashMap<String, String> = [(
        "CLAUDE_PROJECT_DIR".to_string(),
        ocgen::paths::for_shell(dir.path()),
    )]
    .into();
    let o = ocgen::hooks::run(
        "config-audit",
        r#"{"source":"project_settings","file_path":"x.json"}"#,
        &env,
    );
    assert_eq!(o.code, 0);
    let log = fs::read_to_string(dir.path().join(".claude/audit/config-changes.log")).unwrap();
    assert!(log.contains("project_settings x.json"), "{log}");
}

#[test]
fn unknown_hook_is_an_error_not_a_block() {
    let o = ocgen::hooks::run("nope", "{}", &HashMap::new());
    assert_eq!(o.code, 1, "exit 1 is non-blocking in Claude Code");
    assert!(o.stderr.contains("unknown hook"));
}

// ------------------------------------------------------ objective check gate --

const CHECK_FAIL: &[(&str, &str)] = &[
    ("SUBAGENT_CONFIDENCE_THRESHOLD", "96"),
    ("OCGEN_CHECK_CMD", "echo 2 tests failed; exit 1"),
    ("LOOP_GUARD_MAX_BLOCKS", "3"),
];
const CHECK_PASS: &[(&str, &str)] = &[
    ("SUBAGENT_CONFIDENCE_THRESHOLD", "96"),
    ("OCGEN_CHECK_CMD", "test -f new.rs"),
    ("LOOP_GUARD_MAX_BLOCKS", "3"),
];
const CHECK_ONLY: &[(&str, &str)] = &[
    ("OCGEN_CHECK_CMD", "exit 1"),
    ("LOOP_GUARD_MAX_BLOCKS", "3"),
];

#[test]
fn a_failing_check_blocks_even_a_confident_worker() {
    let confident = r#"{"session_id":"s","agent_id":"w1","cwd":"{dir}/wt","last_assistant_message":"done. Confidence: 99%"}"#;
    check(
        "check-fail",
        &[
            // Confidence alone is not enough: the check must pass.
            Step {
                hook: "subagent-confidence-gate",
                env: CHECK_FAIL,
                setup: dirty_repo,
                payload: confident,
            },
            Step {
                hook: "subagent-confidence-gate",
                env: CHECK_FAIL,
                setup: none,
                payload: confident,
            },
            // Budget spent → released as UNRESOLVED rather than looping.
            Step {
                hook: "subagent-confidence-gate",
                env: CHECK_FAIL,
                setup: none,
                payload: confident,
            },
        ],
    );
    check(
        "check-pass",
        &[
            // The check runs in the worker's own directory (new.rs exists there).
            Step {
                hook: "subagent-confidence-gate",
                env: CHECK_PASS,
                setup: dirty_repo,
                payload: confident,
            },
            // A passing check still needs the stated confidence.
            Step {
                hook: "subagent-confidence-gate",
                env: CHECK_PASS,
                setup: none,
                payload: r#"{"session_id":"s","agent_id":"w2","cwd":"{dir}/wt","last_assistant_message":"done"}"#,
            },
            // With no confidence bar at all, the check alone gates.
            Step {
                hook: "subagent-confidence-gate",
                env: CHECK_ONLY,
                setup: none,
                payload: confident,
            },
            // A read-only worker (clean tree) is never checked.
        ],
    );
    check(
        "check-task",
        &[
            Step {
                hook: "team-task-completed",
                env: &[
                    ("TEAM_CONFIDENCE_THRESHOLD", "96"),
                    ("OCGEN_CHECK_CMD", "exit 1"),
                    ("LOOP_GUARD_MAX_BLOCKS", "3"),
                ],
                setup: none,
                payload: r#"{"session_id":"s","task_id":"t1","summary":"Confidence: 99%"}"#,
            },
            Step {
                hook: "team-task-completed",
                env: &[
                    ("TEAM_CONFIDENCE_THRESHOLD", "96"),
                    ("OCGEN_CHECK_CMD", "true"),
                    ("LOOP_GUARD_MAX_BLOCKS", "3"),
                ],
                setup: none,
                payload: r#"{"session_id":"s","task_id":"t2","summary":"Confidence: 99%"}"#,
            },
        ],
    );
}

#[test]
fn check_failure_shows_the_tail_of_its_output() {
    let dir = project();
    dirty_repo(dir.path());
    let env: HashMap<String, String> = [
        ("CLAUDE_PROJECT_DIR", ocgen::paths::for_shell(dir.path())),
        ("SUBAGENT_CONFIDENCE_THRESHOLD", "96".to_string()),
        (
            "OCGEN_CHECK_CMD",
            "echo 'test auth::login ... FAILED'; exit 3".to_string(),
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    let payload = format!(
        r#"{{"session_id":"s","agent_id":"w","cwd":"{}/wt","last_assistant_message":"Confidence: 99%"}}"#,
        ocgen::paths::for_shell(dir.path())
    );
    for (code, _, err) in [
        {
            let o = ocgen::hooks::run("subagent-confidence-gate", &payload, &env);
            (o.code, o.stdout, o.stderr)
        },
        sh(dir.path(), "subagent-confidence-gate", &env, &payload),
    ] {
        assert_eq!(code, 2);
        assert!(
            err.contains("Check failed") && err.contains("exit 3"),
            "{err}"
        );
        assert!(
            err.contains("auth::login ... FAILED"),
            "the worker sees why: {err}"
        );
    }
}

// ------------------------------------------------------ https-only WebFetch --

const TRUSTED: &[(&str, &str)] = &[("OCGEN_WEBFETCH_DOMAINS", "docs.rs *.amazon.com")];
const NO_SITES: &[(&str, &str)] = &[("OCGEN_WEBFETCH_DOMAINS", "")];
const TRUSTED_NO_JQ: &[(&str, &str)] = &[
    ("OCGEN_WEBFETCH_DOMAINS", "docs.rs *.amazon.com"),
    ("OCGEN_NO_JQ", "1"),
];
const NO_SITES_NO_JQ: &[(&str, &str)] = &[("OCGEN_WEBFETCH_DOMAINS", ""), ("OCGEN_NO_JQ", "1")];
const UNSET_NO_JQ: &[(&str, &str)] = &[("OCGEN_NO_JQ", "1")];

/// The WebFetch guard scenario, for a given trusted / empty / unset environment.
fn webfetch_steps(
    trusted: &'static [(&'static str, &'static str)],
    no_sites: &'static [(&'static str, &'static str)],
    unset: &'static [(&'static str, &'static str)],
) -> Vec<Step> {
    let step = |env: &'static [(&'static str, &'static str)], url: &'static str| Step {
        hook: "https-only-fetch",
        env,
        setup: none,
        payload: url,
    };
    let t = |payload| step(trusted, payload);
    vec![
        // Trusted hosts over https:// pass — exact host, any case, with a port,
        // JSON-escaped slashes, and any subdomain of a `*.` entry.
        t(r#"{"tool_name":"WebFetch","tool_input":{"url":"https://docs.rs/serde","prompt":"x"}}"#),
        t(r#"{"tool_name":"WebFetch","tool_input":{"url":"https://DOCS.RS/","prompt":"x"}}"#),
        t(
            r#"{"tool_name":"WebFetch","tool_input":{"url":"https://docs.rs:443/x?q=1#f","prompt":"x"}}"#,
        ),
        t(
            r#"{"tool_name":"WebFetch","tool_input":{"url":"https:\/\/docs.rs\/serde","prompt":"x"}}"#,
        ),
        t(
            r#"{"tool_name":"WebFetch","tool_input":{"url":"https://docs.aws.amazon.com/s3/","prompt":"x"}}"#,
        ),
        // Everything else is blocked: plain http (any case or escaping)…
        t(r#"{"tool_name":"WebFetch","tool_input":{"url":"http://docs.rs/serde","prompt":"x"}}"#),
        t(r#"{"tool_name":"WebFetch","tool_input":{"url":"HTTP://Docs.RS/","prompt":"x"}}"#),
        t(r#"{"tool_name":"WebFetch","tool_input":{"url":"http:\/\/docs.rs\/","prompt":"x"}}"#),
        t(r#"{"tool_name":"WebFetch","tool_input":{"url":"  http://docs.rs","prompt":"x"}}"#),
        // …untrusted hosts, look-alikes, and the bare domain of a `*.` entry…
        t(r#"{"tool_name":"WebFetch","tool_input":{"url":"https://example.com/","prompt":"x"}}"#),
        t(
            r#"{"tool_name":"WebFetch","tool_input":{"url":"https://docs.rs.evil.com/","prompt":"x"}}"#,
        ),
        t(r#"{"tool_name":"WebFetch","tool_input":{"url":"https://evildocs.rs/","prompt":"x"}}"#),
        t(r#"{"tool_name":"WebFetch","tool_input":{"url":"https://amazon.com/","prompt":"x"}}"#),
        t(
            r#"{"tool_name":"WebFetch","tool_input":{"url":"https://evil.com/?docs.rs","prompt":"x"}}"#,
        ),
        // …a host part a URL parser could read differently: a user part (either
        // side), a backslash (a path separator to WHATWG parsers, so the real
        // host is evil.com), %-escapes and whitespace…
        t(
            r#"{"tool_name":"WebFetch","tool_input":{"url":"https://docs.rs@evil.com/","prompt":"x"}}"#,
        ),
        t(
            r#"{"tool_name":"WebFetch","tool_input":{"url":"https://u@docs.rs:443/x?q=1#f","prompt":"x"}}"#,
        ),
        t(
            r#"{"tool_name":"WebFetch","tool_input":{"url":"https://evil.com\\@docs.rs/","prompt":"x"}}"#,
        ),
        t(
            r#"{"tool_name":"WebFetch","tool_input":{"url":"https://evil.com\u005c@docs.rs/","prompt":"x"}}"#,
        ),
        t(
            r#"{"tool_name":"WebFetch","tool_input":{"url":"https://evil.com\\.docs.aws.amazon.com/","prompt":"x"}}"#,
        ),
        t(r#"{"tool_name":"WebFetch","tool_input":{"url":"https://docs.rs%2e/","prompt":"x"}}"#),
        t(r#"{"tool_name":"WebFetch","tool_input":{"url":"https://docs.rs\t/","prompt":"x"}}"#),
        t(r#"{"tool_name":"WebFetch","tool_input":{"url":"https://docs.rs:/","prompt":"x"}}"#),
        // …a URL it can't read (fail closed)…
        t(r#"{"tool_name":"WebFetch","tool_input":{"prompt":"x"}}"#),
        t("not json"),
        // …and with no trusted sites (empty or unset), every fetch.
        step(
            no_sites,
            r#"{"tool_name":"WebFetch","tool_input":{"url":"https://docs.rs/","prompt":"x"}}"#,
        ),
        step(
            unset,
            r#"{"tool_name":"WebFetch","tool_input":{"url":"https://docs.rs/","prompt":"x"}}"#,
        ),
    ]
}

#[test]
fn webfetch_guard_parity() {
    check("webfetch", &webfetch_steps(TRUSTED, NO_SITES, &[]));
}

/// Without jq the script reads the URL with grep/sed — same verdicts.
#[test]
fn webfetch_guard_parity_without_jq() {
    check(
        "webfetch (no jq)",
        &webfetch_steps(TRUSTED_NO_JQ, NO_SITES_NO_JQ, UNSET_NO_JQ),
    );
}

#[test]
fn webfetch_guard_messages() {
    let env = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    let run = |pairs: &[(&str, &str)], url: &str| {
        let payload = serde_json::json!({ "tool_name": "WebFetch", "tool_input": { "url": url } });
        ocgen::hooks::run("https-only-fetch", &payload.to_string(), &env(pairs))
    };
    assert_eq!(run(TRUSTED, "https://docs.rs/").code, 0);
    let http = run(TRUSTED, "http://docs.rs/serde");
    assert_eq!(http.code, 2, "exit 2 blocks the call");
    assert!(
        http.stderr.contains("https://docs.rs/serde"),
        "suggests https: {}",
        http.stderr
    );
    let untrusted = run(TRUSTED, "https://example.com/x");
    assert_eq!(untrusted.code, 2);
    assert!(
        untrusted.stderr.contains("example.com")
            && untrusted
                .stderr
                .contains("ocgen edit docs --trust example.com"),
        "{}",
        untrusted.stderr
    );
    let none = run(NO_SITES, "https://docs.rs/");
    assert_eq!(none.code, 2);
    assert!(
        none.stderr.contains("no documentation sites are trusted"),
        "{}",
        none.stderr
    );
    // Parity pins sh to Rust; these pin Rust to the right verdicts.
    for url in [
        "https://docs.rs/",
        "https://DOCS.RS:443/x?q=1#f",
        "https://docs.rs./",
        "https://docs.aws.amazon.com/",
    ] {
        assert_eq!(run(TRUSTED, url).code, 0, "{url} is trusted");
    }
    for url in [
        "https://badgithub.com/",
        "https://evildocs.rs/",
        "https://docs.rs.evil.com/",
        "https://docs.rs@evil.com/",
        "https://u@docs.rs/",
        "https://evil.com\\@docs.rs/",
        "https://evil.com\\.docs.aws.amazon.com/",
        "https://evil.com\t@docs.rs/",
        "https://docs.rs%2e/",
        "https://docs.rs:/",
        "https://docs.rs:x/",
        "https://[::1]/",
        "https://\u{ff44}ocs.rs/",
    ] {
        assert_eq!(run(TRUSTED, url).code, 2, "{url:?} must be blocked");
    }
    let bypass = run(TRUSTED, "https://evil.com\\@docs.rs/");
    assert_eq!(
        bypass.code, 2,
        "a backslash is a path separator to the fetcher"
    );
    assert!(
        bypass.stderr.contains("plain host name"),
        "{}",
        bypass.stderr
    );
    assert!(ocgen::hooks::NAMES.contains(&"https-only-fetch"));
}

// ------------------------------------------------------ /inquire notes view --

const NO_BROWSER: &[(&str, &str)] = &[("OCGEN_NOTES_OPEN", "0")];
const FLOW_LEDGER: &str = "Topic: Request flow\nUpdated: 2026-10-01   Commit: abc1234\n## Q&A log\n### Q1 · Flow · Verified\nQ: How?\nA: Like this.\nCites: src/main.rs:1\n";

fn write_ledger(dir: &Path) {
    let notes = dir.join(".claude/notes");
    fs::create_dir_all(&notes).unwrap();
    fs::write(notes.join("flow.md"), FLOW_LEDGER).unwrap();
}

fn write_open_board(dir: &Path) {
    write_board(
        dir,
        "0123456789abcdef0123456789abcdef01234567",
        "APPROVED session=s",
    );
}

#[test]
fn inquire_notes_parity() {
    let step = |payload: &'static str, setup: fn(&Path)| Step {
        hook: "inquire-notes",
        env: NO_BROWSER,
        setup,
        payload,
    };
    check(
        "inquire-notes",
        &[
            // Never blocks and never prints, whatever was written.
            step(
                r#"{"tool_name":"Write","tool_input":{"file_path":"{dir}/src/main.rs"}}"#,
                none,
            ),
            step(
                r#"{"tool_name":"Write","tool_input":{"file_path":"{dir}/.claude/notes/flow.md"}}"#,
                write_ledger,
            ),
            step(
                r#"{"tool_name":"Edit","tool_input":{"file_path":"{dir}/.claude/notes/flow.html"}}"#,
                none,
            ),
            // The /workstreams board gets its page the same way: silently.
            step(
                r#"{"tool_name":"Write","tool_input":{"file_path":"{dir}/.claude/workstreams/board.md"}}"#,
                write_open_board,
            ),
            // A prompt that isn't the word passes untouched.
            step(
                r#"{"hook_event_name":"UserPromptSubmit","session_id":"s-1","prompt":"notes please"}"#,
                write_ledger,
            ),
            step(
                r#"{"hook_event_name":"UserPromptSubmit","session_id":"s-1","prompt":""}"#,
                none,
            ),
            // A turn's end, with nothing owed (one language): let go, silently.
            step(
                r#"{"hook_event_name":"Stop","session_id":"s-1","stop_hook_active":false}"#,
                write_ledger,
            ),
            step(
                r#"{"hook_event_name":"SubagentStop","session_id":"s-1","agent_id":"a1","stop_hook_active":false}"#,
                none,
            ),
            step("not json", none),
        ],
    );
}

/// A document's other language version is asked for through the binary only:
/// the script stays a harmless no-op, after a write and at a turn's end.
#[test]
fn the_version_check_reaches_claude_through_the_binary_only() {
    let mut env: HashMap<String, String> = NO_BROWSER
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let mut p = Project::from_manifest(&Manifest::load().unwrap(), "English");
    p.target = Target::ClaudeCode;
    p.project_name = "bi".into();
    p.providers.clear();
    p.response_language = "Ukrainian".into();
    p.agents = agent::claude_default_pipeline("English").unwrap();
    p.scaffold(dir.path(), false).unwrap();
    env.insert(
        "CLAUDE_PROJECT_DIR".into(),
        ocgen::paths::for_shell(dir.path()),
    );
    write_ledger(dir.path());
    let wrote = serde_json::json!({
        "hook_event_name": "PostToolUse", "session_id": "s-1", "tool_name": "Write",
        "tool_input": { "file_path": ocgen::paths::for_shell(&dir.path().join(".claude/notes/flow.md")) }
    })
    .to_string();
    let stop = r#"{"hook_event_name":"Stop","session_id":"s-1","stop_hook_active":false}"#;
    for (payload, says) in [
        (wrote.as_str(), "additionalContext"),
        (stop, "\"decision\":\"block\""),
    ] {
        let (code, out, _) = sh(dir.path(), "inquire-notes", &env, payload);
        assert_eq!((code, out.as_str()), (0, ""), "{payload}");
        let o = ocgen::hooks::run("inquire-notes", payload, &env);
        assert_eq!(o.code, 0, "{o:?}");
        assert!(o.stdout.contains(says), "{payload}: {o:?}");
    }
}

const INTENT_FILE: &str = "# ADR-0001: Cache\n\nStatus: Proposed\n\n## Context\nCold.\n";

fn write_intent(dir: &Path) {
    let adr = dir.join("docs/adr");
    fs::create_dir_all(&adr).unwrap();
    fs::write(adr.join("ADR-0001-cache.md"), INTENT_FILE).unwrap();
}

/// `note` and the intent word reach Claude through the binary only: the
/// scripts keep the hooks harmless and say nothing, as they do for `draft`.
#[test]
fn the_words_open_documents_through_the_binary_and_the_scripts_are_no_ops() {
    let mut env: HashMap<String, String> = NO_BROWSER
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let dir = project();
    env.insert(
        "CLAUDE_PROJECT_DIR".into(),
        ocgen::paths::for_shell(dir.path()),
    );
    write_ledger(dir.path());
    write_intent(dir.path());
    for (hook, word, says) in [
        ("inquire-notes", "note", ".claude/notes/flow.md"),
        ("intent-draft", "adr", "docs/adr/ADR-0001-cache.md"),
    ] {
        let payload = serde_json::json!({
            "hook_event_name": "UserPromptSubmit", "session_id": "s-1", "prompt": word
        })
        .to_string();
        let ctx = draft_context(&ocgen::hooks::run(hook, &payload, &env));
        assert!(
            ctx.contains(says) && ctx.contains("OCGEN_NOTES_OPEN=0"),
            "{hook}: {ctx}"
        );
        let (code, out, _) = sh(dir.path(), hook, &env, &payload);
        assert_eq!((code, out.as_str()), (0, ""), "{hook}");
    }
}

#[test]
fn inquire_notes_renders_the_view_and_the_script_is_a_no_op() {
    let env: HashMap<String, String> = NO_BROWSER
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let (rs, sh_dir) = (project(), project());
    for d in [rs.path(), sh_dir.path()] {
        write_ledger(d);
    }
    let payload = |d: &Path| {
        serde_json::json!({
            "tool_name": "Write",
            "tool_input": { "file_path": format!("{}/.claude/notes/flow.md", ocgen::paths::for_shell(d)) }
        })
        .to_string()
    };
    let o = ocgen::hooks::run("inquire-notes", &payload(rs.path()), &env);
    assert_eq!((o.code, o.stdout.as_str()), (0, ""), "{o:?}");
    let page = fs::read_to_string(rs.path().join(".claude/notes/flow.html")).unwrap();
    assert!(page.contains("Request flow") && page.contains("ev verified"));

    let (code, out, _) = sh(
        sh_dir.path(),
        "inquire-notes",
        &env,
        &payload(sh_dir.path()),
    );
    assert_eq!((code, out.as_str()), (0, ""));
    assert!(
        !sh_dir.path().join(".claude/notes/flow.html").exists(),
        "rendering needs the binary; the script only keeps the hook harmless"
    );

    // A badly named ledger gets a one-line explanation, never a block.
    let bad = rs.path().join(".claude/notes/Bad Name.md");
    fs::write(&bad, FLOW_LEDGER).unwrap();
    let o = ocgen::hooks::run(
        "inquire-notes",
        &serde_json::json!({ "tool_name": "Write", "tool_input": { "file_path": ocgen::paths::for_shell(&bad) } }).to_string(),
        &env,
    );
    assert_eq!(o.code, 0);
    assert!(o.stderr.starts_with("inquire-notes:"), "{o:?}");
    assert!(ocgen::hooks::NAMES.contains(&"inquire-notes"));
    assert_eq!(ocgen::hooks::PROTOCOL, "ocgen-hooks 31");
}

// ---------------------------------------------------------- intent-draft --

const ISSUE_DRAFT: &str = "## Intent\nThe cache is invalidated on deploy.\n";

fn write_draft(dir: &Path) {
    let drafts = dir.join(".claude/intent/drafts");
    fs::create_dir_all(&drafts).unwrap();
    fs::write(drafts.join("adr-0001-cache.md"), ISSUE_DRAFT).unwrap();
}

#[test]
fn intent_draft_parity() {
    let step = |payload: &'static str, setup: fn(&Path)| Step {
        hook: "intent-draft",
        env: NO_BROWSER,
        setup,
        payload,
    };
    check(
        "intent-draft",
        &[
            // Any other prompt passes untouched, whether or not a draft exists.
            step(r#"{"prompt":"fix the cache"}"#, none),
            step(r#"{"prompt":"draft the issue"}"#, write_draft),
            step(r#"{"prompt":"adr please"}"#, write_intent),
            step(r#"{"prompt":""}"#, none),
            step("not json", none),
            // A write is remembered silently (the binary) or not at all (the script).
            step(
                r#"{"hook_event_name":"PostToolUse","session_id":"s-1","tool_name":"Write","tool_input":{"file_path":"{dir}/.claude/intent/drafts/adr-0001-cache.md"}}"#,
                write_draft,
            ),
            step(
                r#"{"hook_event_name":"PostToolUse","session_id":"s-1","tool_name":"Write","tool_input":{"file_path":"{dir}/src/main.rs"}}"#,
                none,
            ),
            // A change Claude Code's file watcher saw: silent too.
            step(
                r#"{"hook_event_name":"FileChanged","session_id":"s-1","file_path":"{dir}/.claude/intent/drafts/adr-0001-cache.md","event":"add"}"#,
                write_draft,
            ),
            step(
                r#"{"hook_event_name":"FileChanged","session_id":"s-1","file_path":"{dir}/.claude/intent/drafts/adr-0001-cache.md","event":"unlink"}"#,
                none,
            ),
        ],
    );
}

#[test]
fn intent_approvers_parity() {
    let step = |payload: &'static str, setup: fn(&Path)| Step {
        hook: "intent-approvers",
        env: &[],
        setup,
        payload,
    };
    // The parity projects have no approvers: every write passes untouched.
    check(
        "intent-approvers",
        &[
            step(
                r#"{"tool_name":"Write","tool_input":{"file_path":"{dir}/src/main.rs"}}"#,
                none,
            ),
            step(
                r#"{"tool_name":"Write","tool_input":{"file_path":"{dir}/.claude/intent/drafts/adr-0001-cache.md"}}"#,
                write_draft,
            ),
            step("not json", none),
        ],
    );
}

// ---------------------------------------------------------- recap-github --

fn write_recap_state(dir: &Path) {
    let notes = dir.join(".claude/notes/recap");
    fs::create_dir_all(&notes).unwrap();
    fs::write(notes.join("state.json"), r#"{"version":1}"#).unwrap();
}

#[test]
fn recap_github_parity() {
    let step = |payload: &'static str, setup: fn(&Path)| Step {
        hook: "recap-github",
        env: &[],
        setup,
        payload,
    };
    // Only writes the hook ignores: answering a request needs the binary, and
    // the script then does nothing (/recap reports GitHub as not checked).
    check(
        "recap-github",
        &[
            step(
                r#"{"tool_name":"Write","tool_input":{"file_path":"{dir}/src/main.rs"}}"#,
                none,
            ),
            step(
                r#"{"tool_name":"Write","tool_input":{"file_path":"{dir}/.claude/notes/recap/state.json"}}"#,
                write_recap_state,
            ),
            step(
                r#"{"tool_name":"Write","tool_input":{"file_path":"{dir}/sub/.claude/notes/recap/github-request.json"}}"#,
                none,
            ),
            step("not json", none),
        ],
    );
}

#[test]
fn recap_github_script_is_a_no_op() {
    let dir = project();
    let file = dir.path().join(ocgen::recap::REQUEST);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, r#"{"branches":["feat/x"]}"#).unwrap();
    let mut env = HashMap::new();
    env.insert(
        "CLAUDE_PROJECT_DIR".to_string(),
        ocgen::paths::for_shell(dir.path()),
    );
    let payload = serde_json::json!({
        "tool_name": "Write",
        "tool_input": { "file_path": ocgen::paths::for_shell(&file) }
    })
    .to_string();
    let (code, out, _) = sh(dir.path(), "recap-github", &env, &payload);
    assert_eq!((code, out.as_str()), (0, ""));
    assert!(!dir.path().join(ocgen::recap::RESULT).exists());
    assert!(ocgen::hooks::NAMES.contains(&"recap-github"));
}

// ----------------------------------------------------------- github-read --

#[test]
fn github_read_parity() {
    let step = |payload: &'static str| Step {
        hook: "github-read",
        env: &[],
        setup: none,
        payload,
    };
    // Only writes the hook ignores: answering a request needs the binary, and
    // the script then does nothing (Claude asks the user to run gh instead).
    check(
        "github-read",
        &[
            step(r#"{"tool_name":"Write","tool_input":{"file_path":"{dir}/src/main.rs"}}"#),
            step(
                r#"{"tool_name":"Write","tool_input":{"file_path":"{dir}/.claude/notes/github/answer.json"}}"#,
            ),
            step(
                r#"{"tool_name":"Write","tool_input":{"file_path":"{dir}/sub/.claude/notes/github/request.json"}}"#,
            ),
            step("not json"),
        ],
    );
}

#[test]
fn github_read_script_is_a_no_op() {
    let dir = project();
    let file = dir.path().join(ocgen::github::REQUEST);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, r#"{"requests":[{"get":"repos/acme/widgets"}]}"#).unwrap();
    let mut env = HashMap::new();
    env.insert(
        "CLAUDE_PROJECT_DIR".to_string(),
        ocgen::paths::for_shell(dir.path()),
    );
    let payload = serde_json::json!({
        "tool_name": "Write",
        "tool_input": { "file_path": ocgen::paths::for_shell(&file) }
    })
    .to_string();
    let (code, out, _) = sh(dir.path(), "github-read", &env, &payload);
    assert_eq!((code, out.as_str()), (0, ""));
    assert!(!dir.path().join(ocgen::github::ANSWER).exists());
    assert!(ocgen::hooks::NAMES.contains(&"github-read"));
}

/// What the hook answers the user's word with, if anything: the prompt itself
/// goes no further, so no turn is spent on it.
fn draft_context(o: &ocgen::hooks::Outcome) -> String {
    assert_eq!(o.code, 0, "never fails: {o:?}");
    if o.stdout.is_empty() {
        return String::new();
    }
    let v: serde_json::Value = serde_json::from_str(o.stdout.trim()).unwrap();
    assert_eq!(v["decision"], "block", "{o:?}");
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
    assert_eq!(v["hookSpecificOutput"]["suppressOriginalPrompt"], true);
    v["reason"].as_str().unwrap().to_string()
}

#[test]
fn intent_draft_opens_on_the_one_word_and_the_script_is_a_no_op() {
    let mut env: HashMap<String, String> = NO_BROWSER
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let dir = project();
    let d = ocgen::paths::for_shell(dir.path());
    env.insert("CLAUDE_PROJECT_DIR".into(), d.clone());
    let run = |prompt: &str, env: &HashMap<String, String>| {
        let payload = serde_json::json!({ "prompt": prompt, "cwd": d }).to_string();
        ocgen::hooks::run("intent-draft", &payload, env)
    };

    // No draft yet: the model is told so, and nothing opens.
    let ctx = draft_context(&run("draft", &env));
    assert!(
        ctx.contains("no draft") && ctx.contains("pull request"),
        "{ctx}"
    );

    // A pull request's draft is named as one.
    let pr = dir.path().join(".claude/intent/drafts/pr-cache.md");
    fs::create_dir_all(pr.parent().unwrap()).unwrap();
    fs::write(&pr, ISSUE_DRAFT).unwrap();
    let ctx = draft_context(&run("draft", &env));
    assert!(
        ctx.contains("The pull request draft is .claude/intent/drafts/pr-cache.md"),
        "{ctx}"
    );
    fs::remove_file(&pr).unwrap();

    // One draft: the word (any case, surrounding space) opens it.
    write_draft(dir.path());
    for word in ["draft", " Draft \n", "DRAFT"] {
        let ctx = draft_context(&run(word, &env));
        assert!(
            ctx.contains(".claude/intent/drafts/adr-0001-cache.md"),
            "{word:?}: {ctx}"
        );
        // Opening is switched off here: the model hears why and the way round it.
        assert!(ctx.contains("ocgen draft"), "{ctx}");
    }
    // Several: the list to pick from.
    let newer = dir
        .path()
        .join(".claude/intent/drafts/issue-retry-budget.md");
    fs::write(&newer, ISSUE_DRAFT).unwrap();
    let ctx = draft_context(&run("draft", &env));
    assert!(
        ctx.contains("2 drafts") && ctx.contains("ocgen draft <name>"),
        "{ctx}"
    );
    // Only the word on its own.
    for other in ["draft it", "a draft", "drafts", "/draft"] {
        assert_eq!(draft_context(&run(other, &env)), "", "{other:?}");
    }

    // The script keeps the hook harmless when the binary can't run it.
    let payload = serde_json::json!({ "prompt": "draft" }).to_string();
    let (code, out, _) = sh(dir.path(), "intent-draft", &env, &payload);
    assert_eq!((code, out.as_str()), (0, ""));
    assert!(ocgen::hooks::NAMES.contains(&"intent-draft"));
}

#[test]
fn intent_draft_remembers_the_draft_a_session_writes_and_names_it() {
    let dir = project();
    let d = ocgen::paths::for_shell(dir.path());
    let mut env: HashMap<String, String> = NO_BROWSER
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    env.insert("CLAUDE_PROJECT_DIR".into(), d.clone());
    let drafts = dir.path().join(".claude/intent/drafts");
    write_draft(dir.path());
    fs::write(drafts.join("issue-retry-budget.md"), ISSUE_DRAFT).unwrap();
    let wrote = |sid: &str, path: &str, env: &HashMap<String, String>| {
        let payload = serde_json::json!({
            "hook_event_name": "PostToolUse", "session_id": sid, "tool_name": "Edit",
            "tool_input": { "file_path": path }
        });
        let o = ocgen::hooks::run("intent-draft", &payload.to_string(), env);
        assert_eq!(
            (o.code, o.stdout.as_str(), o.stderr.as_str()),
            (0, "", ""),
            "{o:?}"
        );
    };
    let said = |sid: &str| {
        let payload = serde_json::json!({
            "hook_event_name": "UserPromptSubmit", "session_id": sid, "prompt": "draft"
        });
        draft_context(&ocgen::hooks::run(
            "intent-draft",
            &payload.to_string(),
            &env,
        ))
    };

    // A write to a draft, by absolute or project-relative path, is remembered.
    wrote(
        "s-1",
        &format!("{d}/.claude/intent/drafts/adr-0001-cache.md"),
        &env,
    );
    wrote("s-2", ".claude/intent/drafts/issue-retry-budget.md", &env);
    let rec = |sid| ocgen::notes::draft::session_draft(&drafts, sid);
    assert_eq!(rec("s-1").as_deref(), Some("adr-0001-cache"));
    assert_eq!(rec("s-2").as_deref(), Some("issue-retry-budget"));
    // Anything else, or a probe, is not.
    wrote("s-3", &format!("{d}/src/main.rs"), &env);
    wrote(
        "s-3",
        &format!("{d}/.claude/intent/view/adr-0001-cache.md"),
        &env,
    );
    let mut probe = env.clone();
    probe.insert("OCGEN_HOOK_PROBE".into(), "1".into());
    wrote(
        "s-3",
        &format!("{d}/.claude/intent/drafts/adr-0001-cache.md"),
        &probe,
    );
    assert_eq!(rec("s-3"), None);

    // A draft a Bash call writes (`cp`, `mv`, `sed -i`) is the session's once
    // Claude Code's file watcher sees it change.
    let changed = |env: &HashMap<String, String>| {
        let payload = serde_json::json!({
            "hook_event_name": "FileChanged", "session_id": "s-4",
            "file_path": format!("{d}/.claude/intent/drafts/issue-from-bash.md"), "event": "add"
        });
        let o = ocgen::hooks::run("intent-draft", &payload.to_string(), env);
        assert_eq!(
            (o.code, o.stdout.as_str(), o.stderr.as_str()),
            (0, "", ""),
            "{o:?}"
        );
    };
    fs::write(drafts.join("issue-from-bash.md"), ISSUE_DRAFT).unwrap();
    changed(&probe);
    assert_eq!(rec("s-4"), None, "a probe writes nothing");
    changed(&env);
    assert_eq!(rec("s-4").as_deref(), Some("issue-from-bash"));
    fs::remove_file(drafts.join("issue-from-bash.md")).unwrap();

    // `draft` names the session's own draft, whichever is newest.
    let ctx = said("s-1");
    assert!(
        ctx.contains("2 drafts") && ctx.contains(".claude/intent/drafts/adr-0001-cache.md"),
        "{ctx}"
    );
    let ctx = said("s-2");
    assert!(ctx.contains("issue-retry-budget.md"), "{ctx}");
    // A session that wrote none: the list, nothing named.
    let ctx = said("s-9");
    assert!(ctx.contains("2 drafts") && !ctx.contains(".md"), "{ctx}");
}

#[test]
fn intent_draft_names_the_files_it_cannot_open() {
    let dir = project();
    let d = ocgen::paths::for_shell(dir.path());
    let mut env: HashMap<String, String> = NO_BROWSER
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    env.insert("CLAUDE_PROJECT_DIR".into(), d);
    let drafts = dir.path().join(".claude/intent/drafts");
    fs::create_dir_all(&drafts).unwrap();
    fs::write(drafts.join("My Draft.md"), ISSUE_DRAFT).unwrap();
    let said = || {
        let payload = r#"{"hook_event_name":"UserPromptSubmit","session_id":"s","prompt":"draft"}"#;
        draft_context(&ocgen::hooks::run("intent-draft", payload, &env))
    };
    // Nothing it can open, but the file is named, with the way out.
    let ctx = said();
    assert!(
        ctx.contains("no draft") && ctx.contains("My Draft.md") && ctx.contains("rename"),
        "{ctx}"
    );
    // Beside a draft it opens, too.
    write_draft(dir.path());
    let ctx = said();
    assert!(
        ctx.contains("adr-0001-cache.md") && ctx.contains("My Draft.md"),
        "{ctx}"
    );
}

// ---------------------------------------------------------- drop-noop-cd --

fn has_jq() -> bool {
    Command::new("jq")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// The rewritten command, or `None` when the hook left the call alone. A hook
/// that rewrites must keep every other `tool_input` field and never decide.
fn rewritten(o: &(i32, String, String), input: &serde_json::Value) -> Option<String> {
    assert_eq!(o.0, 0, "never blocks: {o:?}");
    if o.1.trim().is_empty() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(o.1.trim()).expect("JSON on stdout");
    let h = &v["hookSpecificOutput"];
    assert_eq!(h["hookEventName"], "PreToolUse", "{v}");
    assert!(h.get("permissionDecision").is_none(), "never decides: {v}");
    let mut up = h["updatedInput"].clone();
    let cmd = up["command"].as_str().unwrap().to_string();
    up["command"] = input["command"].clone();
    assert_eq!(&up, input, "other fields kept: {v}");
    Some(cmd)
}

#[test]
fn drop_noop_cd_strips_only_a_cd_into_the_current_folder() {
    let (a, b) = (project(), project());
    let jq = has_jq();
    // (command, cwd — None = the project dir, expected rewrite). `{dir}` is the
    // project dir as the shell writes it; `{real}` its resolved path.
    let cases: &[(&str, Option<&str>, Option<&str>)] = &[
        // Stripped: the folder Claude is already in, however it's spelled.
        ("cd {dir} && ls", None, Some("ls")),
        ("cd {dir}; git status", None, Some("git status")),
        (
            "  cd \"{dir}\" && grep -n x ./a",
            None,
            Some("grep -n x ./a"),
        ),
        ("cd '{dir}'/ ; ls", None, None), // quote then slash: not one word we parse
        ("cd {dir}/ ; ls", None, Some("ls")),
        ("cd {dir}//&&ls", None, Some("ls")),
        ("cd . && ls", None, Some("ls")),
        ("cd ./ ; ls", None, Some("ls")),
        ("cd {dir} && ls\n", None, Some("ls\n")),
        (
            "cd {dir} &&\n  git log -1\n  git status",
            None,
            Some("git log -1\n  git status"),
        ),
        ("cd {real} && ls", None, Some("ls")),
        // Windows spellings of the same folder.
        (
            "cd C:/Users/x/proj && ls",
            Some("C:\\Users\\x\\proj"),
            Some("ls"),
        ),
        (
            "cd /c/Users/x/proj; ls",
            Some("C:\\Users\\x\\proj"),
            Some("ls"),
        ),
        (
            "cd c:/users/X/Proj/ && ls",
            Some("C:\\Users\\x\\proj"),
            Some("ls"),
        ),
        (
            "cd \"C:\\Users\\x\\proj\" && ls",
            Some("C:/Users/x/proj"),
            Some("ls"),
        ),
        // Left alone: another folder, a relative one, options, no follow-up,
        // a cd that isn't first, look-alikes, odd separators.
        ("cd / && ls", None, None),
        ("cd {dir}/sub && ls", None, None),
        ("cd {dir}x && ls", None, None),
        ("cd sub && ls", None, None),
        ("cd -P {dir} && ls", None, None),
        ("cd -- {dir} && ls", None, None),
        ("cd {dir}", None, None),
        ("cd {dir} && ", None, None),
        ("cd {dir};; ls", None, None),
        ("cd {dir} & ls", None, None),
        ("cd {dir} || ls", None, None),
        ("ls && cd {dir}", None, None),
        ("cd $HOME && ls", None, None),
        ("cd ~ && ls", None, None),
        ("cd \"{dir}$x\" && ls", None, None),
        (
            "cd \"C:\\\\Users\\\\x\\\\proj\" && ls",
            Some("C:/Users/x/proj"),
            None,
        ),
        ("cd C:\\Users\\x\\proj && ls", Some("C:/Users/x/proj"), None),
        ("cd D:/Users/x/proj && ls", Some("C:/Users/x/proj"), None),
        (
            "cd /c/Users/x/proj/sub && ls",
            Some("C:\\Users\\x\\proj"),
            None,
        ),
        ("echo cd {dir} && ls", None, None),
    ];
    for (cmd, cwd, want) in cases {
        for (dir, rust) in [(a.path(), true), (b.path(), false)] {
            let d = ocgen::paths::for_shell(dir);
            let real = ocgen::paths::for_shell(&dir.canonicalize().unwrap());
            let command = cmd.replace("{dir}", &d).replace("{real}", &real);
            let input = serde_json::json!({
                "command": command, "description": "d", "run_in_background": false
            });
            let payload = serde_json::json!({
                "tool_name": "Bash", "tool_input": input,
                "cwd": cwd.map(String::from).unwrap_or(d.clone()),
            })
            .to_string();
            let mut env: HashMap<String, String> =
                [("CLAUDE_PROJECT_DIR".to_string(), d.clone())].into();
            if cwd.is_some() {
                // Windows spellings are one folder only under Git Bash / on Windows.
                env.insert("MSYSTEM".into(), "MINGW64".into());
            }
            let o = if rust {
                let o = ocgen::hooks::run("drop-noop-cd", &payload, &env);
                (o.code, o.stdout, o.stderr)
            } else if jq && !(cfg!(windows) && cmd.contains("{real}")) {
                sh(dir, "drop-noop-cd", &env, &payload)
            } else {
                continue; // without jq the script never rewrites (tested below)
            };
            assert_eq!(
                rewritten(&o, &input).as_deref(),
                want.map(|w| w.replace("{dir}", &d)).as_deref(),
                "{} on {command:?} (cwd {cwd:?})",
                if rust { "rust" } else { "sh" }
            );
        }
    }
    assert!(ocgen::hooks::NAMES.contains(&"drop-noop-cd"));
}

/// Without jq the script can't rebuild `tool_input`, so it leaves every call alone.
#[test]
fn drop_noop_cd_without_jq_never_rewrites() {
    let dir = project();
    let d = ocgen::paths::for_shell(dir.path());
    let payload = serde_json::json!({
        "tool_name": "Bash", "tool_input": { "command": format!("cd {d} && ls") }, "cwd": d
    })
    .to_string();
    let env: HashMap<String, String> = [("OCGEN_NO_JQ".to_string(), "1".to_string())].into();
    assert_eq!(
        sh(dir.path(), "drop-noop-cd", &env, &payload),
        (0, String::new(), String::new())
    );
    assert!(!ocgen::hooks::run("drop-noop-cd", &payload, &env)
        .stdout
        .is_empty());
}

/// The script and the Rust hook parse `cd` with the same regex.
#[test]
fn drop_noop_cd_script_uses_the_rust_regex() {
    let script = fs::read_to_string("templates/claude/hooks/drop-noop-cd.sh").unwrap();
    assert!(
        script.contains(&format!(
            "re='{}'",
            ocgen::hooks::NOOP_CD_RE.replace('\'', "'\\''")
        )),
        "the regex in drop-noop-cd.sh drifted from hooks::NOOP_CD_RE"
    );
}

// ---------------------------------------------------------------- notify --

/// A folder of programs for `PATH`: the tools the scripts use, linked from the
/// system, plus `extra` — scripts that log their arguments to `<dir>/<name>.log`.
#[cfg(unix)]
fn bin_dir(extra: &[&str]) -> TempDir {
    let bin = tempfile::tempdir().unwrap();
    for tool in [
        "sh", "grep", "sed", "tr", "cut", "head", "cat", "rm", "dirname",
    ] {
        let found = ["/usr/bin", "/bin"]
            .iter()
            .map(|d| Path::new(d).join(tool))
            .find(|p| p.is_file())
            .unwrap_or_else(|| panic!("no {tool}"));
        std::os::unix::fs::symlink(found, bin.path().join(tool)).unwrap();
    }
    for name in extra {
        let log = bin.path().join(format!("{name}.log"));
        let script = bin.path().join(name);
        fs::write(
            &script,
            format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n", log.display()),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    bin
}

/// A desktop notifier when there is one; else the terminal bell — which a hook
/// can't ring itself (it has no terminal), so Claude Code rings it for the hook.
#[cfg(unix)]
#[test]
fn notify_shows_a_notification_or_has_claude_code_ring_the_bell() {
    let payload = r#"{"hook_event_name":"Notification","message":"Claude needs your permission"}"#;
    let bell = |out: &str| {
        let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
        v["terminalSequence"] == "\u{7}" && v.as_object().unwrap().len() == 1
    };
    for rust in [false, true] {
        let who = if rust { "rust" } else { "sh" };
        let dir = project();
        let run = |bin: &TempDir| {
            let env: HashMap<String, String> = [(
                "PATH".to_string(),
                bin.path().to_string_lossy().into_owned(),
            )]
            .into();
            if rust {
                let o = ocgen::hooks::run("notify", payload, &env);
                (o.code, o.stdout, o.stderr)
            } else {
                sh(dir.path(), "notify", &env, payload)
            }
        };
        // No notifier on PATH: the bell, through Claude Code.
        let none = bin_dir(&[]);
        let (code, out, err) = run(&none);
        assert_eq!((code, err.as_str()), (0, ""), "{who}");
        assert!(bell(&out), "{who}: {out:?}");
        // A notifier: the message there, and no bell.
        for notifier in ["osascript", "notify-send"] {
            let bin = bin_dir(&[notifier]);
            let (code, out, err) = run(&bin);
            assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""), "{who}");
            let log = fs::read_to_string(bin.path().join(format!("{notifier}.log"))).unwrap();
            assert!(log.contains("Claude needs your permission"), "{who}: {log}");
        }
    }
}

/// The shell-sandbox hook acts on native Windows only (Claude Code's own
/// sandbox covers macOS, Linux and WSL2): there, with the project's sandbox
/// on, it refuses every command Claude runs, since ocgen's sandbox can't run
/// there either — the script and the binary alike, in the same words.
#[cfg(unix)]
#[test]
fn shell_sandbox_refuses_on_native_windows_only() {
    let dir = project();
    let payload = r#"{"tool_name":"PowerShell","tool_input":{"command":"git status"},"cwd":"."}"#;
    let env = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    let blocked = format!("Blocked: {}.\n", ocgen::sandbox::NATIVE_WINDOWS);
    for (pairs, want) in [
        (&[("OCGEN_SANDBOX", "1")][..], (0, "")),
        (
            &[("OCGEN_SANDBOX", "1"), ("OS", "Windows_NT")][..],
            (2, blocked.as_str()),
        ),
        (
            &[("OCGEN_SANDBOX", "1"), ("MSYSTEM", "MINGW64")][..],
            (2, blocked.as_str()),
        ),
        (&[("OS", "Windows_NT")][..], (0, "")),
    ] {
        let e = env(pairs);
        let o = ocgen::hooks::run("shell-sandbox", payload, &e);
        assert_eq!(
            (o.code, o.stdout.as_str(), o.stderr.as_str()),
            (want.0, "", want.1),
            "rust, {pairs:?}"
        );
        let (code, out, err) = sh(dir.path(), "shell-sandbox", &e, payload);
        assert_eq!(
            (code, out.as_str(), err.as_str()),
            (want.0, "", want.1),
            "sh, {pairs:?}"
        );
    }
    assert!(ocgen::sandbox::NATIVE_WINDOWS.contains("WSL2"));
    assert!(ocgen::hooks::NAMES.contains(&"shell-sandbox"));
}

// ----------------------------------------------------------- session-end --

/// The loop guard's state for a session goes when the session ends — not
/// another session's, nor the escalations a human reads.
#[test]
fn session_end_drops_the_ended_sessions_loop_guard_state() {
    for rust in [false, true] {
        let who = if rust { "rust" } else { "sh" };
        let dir = project();
        let lg = dir.path().join(".claude/loop-guard");
        for sid in ["s-1", "s-2"] {
            fs::create_dir_all(lg.join(sid)).unwrap();
            fs::write(lg.join(sid).join("subagent-confidence-w.count"), "2\n").unwrap();
        }
        fs::write(lg.join("escalations.md"), "- x\n").unwrap();
        fs::write(lg.join(".gitignore"), "*\n").unwrap();
        let run = |sid: &str, extra: &[(&str, &str)]| {
            let mut env: HashMap<String, String> = extra
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            env.insert(
                "CLAUDE_PROJECT_DIR".into(),
                ocgen::paths::for_shell(dir.path()),
            );
            let payload = serde_json::json!({
                "hook_event_name": "SessionEnd", "session_id": sid, "reason": "prompt_input_exit"
            })
            .to_string();
            let o = if rust {
                let o = ocgen::hooks::run("session-end", &payload, &env);
                (o.code, o.stdout, o.stderr)
            } else {
                sh(dir.path(), "session-end", &env, &payload)
            };
            assert_eq!(o, (0, String::new(), String::new()), "{who} {sid}");
        };
        // `ocgen verify`'s probe changes nothing.
        run("s-1", &[("OCGEN_HOOK_PROBE", "1")]);
        assert!(lg.join("s-1").is_dir(), "{who}");
        // Ids that would name the folder itself, or nothing, are left alone.
        for odd in [".", "..", "", "s-9"] {
            run(odd, &[]);
        }
        run("s-1", &[]);
        assert!(!lg.join("s-1").exists(), "{who}");
        assert!(lg.join("s-2").is_dir(), "{who}");
        assert!(lg.join("escalations.md").is_file() && lg.join(".gitignore").is_file());
        // No loop guard folder at all: nothing to do.
        fs::remove_dir_all(&lg).unwrap();
        run("s-2", &[]);
    }
    assert!(ocgen::hooks::NAMES.contains(&"session-end"));
}

// ---------------------------------------------------------- check budget --

/// Claude Code lets a change through when it times a gate out, so the check's
/// budget stops short of the gates' own timeout, whatever OCGEN_CHECK_TIMEOUT
/// says — in the scripts as in the binary.
#[test]
fn the_check_budget_stops_short_of_the_gate_timeout() {
    let max = ocgen::hooks::CHECK_TIMEOUT_MAX;
    assert!(max + 60 <= ocgen::hooks::CHECK_GATE_TIMEOUT);
    for script in ["subagent-confidence-gate", "team-task-completed"] {
        let body = fs::read_to_string(format!("templates/claude/hooks/{script}.sh")).unwrap();
        assert!(
            body.contains(&format!("[ \"$lim\" -le {max} ] || lim={max}")),
            "{script}.sh doesn't cap the check at hooks::CHECK_TIMEOUT_MAX ({max})"
        );
    }
}

// ------------------------------------------------------------ agent-model --

/// What the lead's `Agent` call hands the PostToolUse hook: the subagent type,
/// the model the call asks for (if any), and the model the launch got
/// (`resolvedModel` in the tool's result).
fn launch(kind: &str, asked: Option<&str>, got: Option<&str>) -> String {
    let mut input = serde_json::json!({ "subagent_type": kind, "description": "d", "prompt": "p" });
    if let Some(m) = asked {
        input["model"] = serde_json::json!(m);
    }
    let mut response = serde_json::json!({ "status": "completed", "agentId": "a1" });
    if let Some(m) = got {
        response["resolvedModel"] = serde_json::json!(m);
    }
    serde_json::json!({
        "session_id": "s", "hook_event_name": "PostToolUse", "tool_name": "Agent",
        "tool_input": input, "tool_response": response
    })
    .to_string()
}

fn agent_file(dir: &Path, name: &str, model: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join(format!("{name}.md")),
        format!("---\nname: {name}\ndescription: d\nmodel: {model}\n---\nbody\n"),
    )
    .unwrap();
}

/// A fallback, an organisation's model list or a provider's mapping can start a
/// subagent on another model than its file sets, and the lead never hears of
/// it: a review meant for opus counts as one. The hook tells the lead, as
/// context after the call; it never blocks. Its script is a stand-in that says
/// nothing (a note, not a gate).
#[test]
fn the_lead_hears_when_a_subagent_runs_on_another_model() {
    let dir = project();
    let agents = dir.path().join(".claude/agents");
    agent_file(&agents, "pinned", "claude-opus-5-5");
    agent_file(&agents, "quoted", "\"sonnet\"");
    agent_file(&agents, "inh", "inherit");
    let d = ocgen::paths::for_shell(dir.path());
    let env: HashMap<String, String> = [("CLAUDE_PROJECT_DIR".to_string(), d)]
        .into_iter()
        .collect();
    let note_in =
        |env: &HashMap<String, String>, kind: &str, asked: Option<&str>, got: Option<&str>| {
            let o = ocgen::hooks::run("agent-model", &launch(kind, asked, got), env);
            assert_eq!(o.code, 0, "{o:?}");
            assert!(o.stderr.is_empty(), "{o:?}");
            (!o.stdout.trim().is_empty()).then(|| {
                let v: serde_json::Value = serde_json::from_str(o.stdout.trim()).unwrap();
                assert_eq!(
                    v["hookSpecificOutput"]["hookEventName"], "PostToolUse",
                    "{v}"
                );
                v["hookSpecificOutput"]["additionalContext"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
        };
    let note = |kind: &str, asked: Option<&str>, got: Option<&str>| note_in(&env, kind, asked, got);

    // The default reviewer is on opus: any opus passes, however the provider spells it.
    for got in [
        "claude-opus-5-5",
        "claude-opus-5-5[1m]",
        "us.anthropic.claude-opus-5-5-v1:0",
        "claude-opus-5",
    ] {
        assert_eq!(note("reviewer", None, Some(got)), None, "{got}");
    }
    let n = note("reviewer", None, Some("claude-sonnet-5-5")).expect("a note");
    for part in [
        "reviewer",
        "claude-sonnet-5-5",
        "opus",
        ".claude/agents/reviewer.md",
    ] {
        assert!(n.contains(part), "missing {part:?} in {n}");
    }
    // A model the call names is the one expected.
    assert_eq!(
        note("reviewer", Some("haiku"), Some("claude-haiku-5-5")),
        None
    );
    let n = note("reviewer", Some("haiku"), Some("claude-opus-5-5")).expect("a note");
    assert!(n.contains("haiku") && n.contains("this call"), "{n}");
    // A full ID is that model: a dated or provider form passes, an older one doesn't.
    for got in [
        "claude-opus-5-5",
        "claude-opus-5-5-20261001",
        "claude-opus-5-5@20261001",
        "us.anthropic.claude-opus-5-5-v1:0",
    ] {
        assert_eq!(note("pinned", None, Some(got)), None, "{got}");
    }
    assert!(note("pinned", None, Some("claude-opus-5")).is_some());
    // A quoted value is read as YAML reads it.
    assert!(note("quoted", None, Some("claude-opus-5-5")).is_some());
    // Nothing to compare: inherit, a built-in or unknown agent, no model in the
    // result, a name that isn't one, another plugin's agent.
    assert_eq!(note("inh", None, Some("claude-haiku-5-5")), None);
    assert_eq!(note("Explore", None, Some("claude-haiku-5-5")), None);
    assert_eq!(note("reviewer", None, None), None);
    assert_eq!(
        note("../agents/reviewer", None, Some("claude-sonnet-5-5")),
        None
    );
    assert_eq!(
        note("other:reviewer", None, Some("claude-sonnet-5-5")),
        None
    );

    // From a plugin: its own agents, by the plugin's name.
    let root = dir.path().join("plug");
    agent_file(&root.join("agents"), "reviewer", "opus");
    let mut plugin = env.clone();
    plugin.insert("OCGEN_AGENT_PLUGIN".into(), "team".into());
    plugin.insert("CLAUDE_PLUGIN_ROOT".into(), ocgen::paths::for_shell(&root));
    let n = note_in(&plugin, "team:reviewer", None, Some("claude-sonnet-5-5")).expect("a note");
    assert!(n.contains("the plugin's agents/reviewer.md"), "{n}");
    assert_eq!(
        note_in(&plugin, "team:reviewer", None, Some("claude-opus-5-5")),
        None
    );
    assert_eq!(
        note_in(&plugin, "reviewer", None, Some("claude-sonnet-5-5")),
        None
    );

    // The script stand-in says nothing.
    let (code, out, err) = sh(
        dir.path(),
        "agent-model",
        &env,
        &launch("reviewer", None, Some("claude-sonnet-5-5")),
    );
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
}
