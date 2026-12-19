//! Git checks about how a generated project's Claude config reaches worktrees.
//!
//! A Claude Code worktree (`claude --worktree`, desktop worktree sessions,
//! `isolation: worktree` subagents) is a fresh checkout of *committed* files, and
//! `.worktreeinclude` copies only *git-ignored* ones into it. So config that is
//! neither — untracked, not ignored — never reaches a worktree, and its sessions
//! start without their settings, hooks, rules and skills. Committing `.claude/` is
//! optional: while nothing under it is committed, ocgen keeps its config out of
//! git in this clone ([`sync_exclude`], `.git/info/exclude`), so the copy picks it
//! up.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

/// What a worktree must find in its checkout, committed or copied by
/// `.worktreeinclude` (which lists each of these). Agents, commands and skills
/// are copied too: Claude Code can fall back to the main checkout's, but the
/// model can't — a user-run skill such as /deliver is never in its skills list,
/// so with no `.claude/skills/` in the worktree it decides the skill is missing.
pub const WORKTREE_COPIES: [&str; 13] = [
    "CLAUDE.md",
    ".mcp.json",
    ".claude/settings.json",
    ".claude/rules/*.md",
    ".claude/hooks/*.sh",
    ".claude/output-styles/*.md",
    ".claude/statusline.sh",
    ".claude/.ocgen-state.json",
    ".claude/intent/*.md",
    ".claude/agents/**",
    ".claude/commands/**",
    ".claude/skills/**",
    ".claude/workflows/*.js",
];

/// Kept out of git along with [`WORKTREE_COPIES`], but never a gap: the agents'
/// memory, project and local, which the lead keeps in the main checkout and
/// `.worktreeinclude` copies into each new worktree when it exists, and the
/// worktrees themselves, never copied.
const ALSO_EXCLUDED: [&str; 3] = [
    ".claude/agent-memory/",
    ".claude/agent-memory-local/",
    ".claude/worktrees/",
];

/// Opens ocgen's block in `.git/info/exclude`, followed by the project's folder
/// from the repository's top (`.` at the top), so projects in one repository
/// each keep a block of their own.
const EXCLUDE_MARK: &str = "# ocgen:exclude ";
const EXCLUDE_END: &str = "# ocgen:end";

/// `git -C root <args>`'s stdout, or `None` when git can't run or fails (not a
/// repository).
fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(crate::paths::plain(root))
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Whether anything under `root/.claude/` is tracked (committed or staged).
fn claude_tracked(root: &Path) -> Option<bool> {
    git(root, &["ls-files", "-z", "--", ".claude"]).map(|o| !o.is_empty())
}

/// The config a worktree of the repository at `root` would start without.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gaps {
    /// Files of [`WORKTREE_COPIES`] that are neither tracked nor git-ignored,
    /// relative to `root`.
    pub missing: Vec<String>,
    /// Whether anything under `.claude/` is tracked: the project commits its
    /// config, so ocgen leaves the ignoring to the user.
    pub committed: bool,
}

/// What worktrees of `root`'s repository would miss. `None` when `root` isn't in a
/// git repository (or git can't be run).
pub fn worktree_gaps(root: &Path) -> Option<Gaps> {
    let mut args = vec!["ls-files", "-z", "--others", "--exclude-standard", "--"];
    args.extend(WORKTREE_COPIES);
    let missing = git(root, &args)?
        .split('\0')
        .filter(|f| !f.is_empty())
        .map(str::to_string)
        .collect();
    Some(Gaps {
        missing,
        committed: claude_tracked(root)?,
    })
}

/// The warning `verify`, `landscape` and `doctor` show for non-empty [`Gaps`].
pub fn gaps_warning(g: &Gaps) -> String {
    const SHOWN: usize = 4;
    let mut list = g
        .missing
        .iter()
        .take(SHOWN)
        .map(|f| format!("`{f}`"))
        .collect::<Vec<_>>()
        .join(", ");
    if g.missing.len() > SHOWN {
        list.push_str(&format!(" and {} more", g.missing.len() - SHOWN));
    }
    let fix = if g.committed {
        "Commit them, or git-ignore them so `.worktreeinclude` copies them."
    } else {
        "Run `ocgen doctor`: it keeps them out of git in this clone (`.git/info/exclude`), \
so `.worktreeinclude` copies them."
    };
    format!(
        "{} Claude config file(s) are neither committed nor git-ignored, so worktree sessions \
(`claude --worktree`, desktop) start without them — no settings, hooks, rules, agents or skills: {list}. {fix}",
        g.missing.len()
    )
}

/// Outcome of [`sync_exclude`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exclude {
    /// ocgen's block was added or refreshed in this file.
    Written(PathBuf),
    /// ocgen's block was removed from this file: `.claude/` is committed now.
    Removed(PathBuf),
    /// The file already says what it should.
    Unchanged,
    /// Not in a git repository.
    NotApplicable,
}

/// The repository's local exclude file and `root`'s folder from its top
/// (`svc/api/`, empty at the top).
fn exclude_location(root: &Path) -> Option<(PathBuf, String)> {
    let file = git(
        root,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "info/exclude",
        ],
    )?;
    let prefix = git(root, &["rev-parse", "--show-prefix"])?;
    Some((PathBuf::from(file.trim()), prefix.trim().replace('\\', "/")))
}

fn mark(prefix: &str) -> String {
    let key = if prefix.is_empty() { "." } else { prefix };
    format!("{EXCLUDE_MARK}{key}")
}

/// `s` with gitignore's special characters escaped, so a folder name is matched
/// as written.
fn literal(s: &str) -> String {
    s.chars().fold(String::new(), |mut out, c| {
        if matches!(c, '\\' | '*' | '?' | '[') {
            out.push('\\');
        }
        out.push(c);
        out
    })
}

/// ocgen's block for the project in `prefix`: its config, anchored to that folder.
fn exclude_block(prefix: &str) -> String {
    let base = format!("/{}", literal(prefix));
    let mut block = format!(
        "{}\n\
# Claude config kept out of git in this clone only, so .worktreeinclude copies it into\n\
# worktrees. To commit .claude/ instead, delete this block and commit it: ocgen stops\n\
# adding the block once anything under .claude/ is committed.\n",
        mark(prefix)
    );
    for p in WORKTREE_COPIES.iter().chain(&ALSO_EXCLUDED) {
        block.push_str(&format!("{base}{p}\n"));
    }
    block.push_str(EXCLUDE_END);
    block.push('\n');
    block
}

/// `text` without the block that opens with `mark`, its trailing blank lines
/// trimmed. `None` when there's no such block.
fn without_block(text: &str, mark: &str) -> Option<String> {
    if !text.lines().any(|l| l == mark) {
        return None;
    }
    let mut out = String::new();
    let mut inside = false;
    for line in text.lines() {
        if line == mark {
            inside = true;
            if out.ends_with("\n\n") {
                out.pop(); // the blank line that set the block apart
            }
        } else if inside {
            inside = line != EXCLUDE_END;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    let kept = out.trim_end().len();
    out.truncate(kept);
    if !out.is_empty() {
        out.push('\n');
    }
    Some(out)
}

/// Keep `root`'s Claude config out of git in this clone while nothing under its
/// `.claude/` is committed — a block in the repository's `.git/info/exclude`
/// (shared by all its worktrees, never committed), so `.worktreeinclude` copies
/// the config into every new worktree. Once anything under `.claude/` is
/// tracked, the block is removed: the project commits its config. The rest of
/// the file, and other projects' blocks, are left as they are.
pub fn sync_exclude(root: &Path) -> Result<Exclude> {
    let Some((file, prefix)) = exclude_location(root) else {
        return Ok(Exclude::NotApplicable);
    };
    let Some(committed) = claude_tracked(root) else {
        return Ok(Exclude::NotApplicable);
    };
    let existing = match fs::read_to_string(&file) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    let stripped = without_block(&existing, &mark(&prefix));
    let (wanted, outcome) = if committed {
        match stripped {
            Some(s) => (s, Exclude::Removed(file.clone())),
            None => return Ok(Exclude::Unchanged),
        }
    } else {
        let rest = stripped.unwrap_or_else(|| existing.clone());
        let rest = rest.trim_end();
        let sep = if rest.is_empty() { "" } else { "\n\n" };
        (
            format!("{rest}{sep}{}", exclude_block(&prefix)),
            Exclude::Written(file.clone()),
        )
    };
    if wanted == existing {
        return Ok(Exclude::Unchanged);
    }
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(&file, wanted).with_context(|| format!("writing {}", file.display()))?;
    Ok(outcome)
}

/// The files Claude Code copies from `root` into a new worktree: untracked,
/// git-ignored and matched by `root`'s `.worktreeinclude` (gitignore syntax),
/// relative to `root`, sorted. A folder git ignores whole is looked into only
/// where a pattern names a path in it (`.claude/agents/**`), so `target/` or
/// `node_modules/` are never walked; a pattern with no folder in it, or one that
/// starts with a wildcard, matches what git lists by itself. `None` outside git
/// or without the file.
pub fn include_files(root: &Path) -> Option<Vec<String>> {
    let text = fs::read_to_string(root.join(".worktreeinclude")).ok()?;
    let prefix = git(root, &["rev-parse", "--show-prefix"])?
        .trim()
        .to_string();
    // The ignored files, and the folders an ignore pattern matches whole, from
    // the repository's top (porcelain paths always are).
    let status = git(
        root,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--ignored=matching",
            "--untracked-files=all",
            "--no-renames",
            "--",
            ".",
        ],
    )?;
    let ignored: Vec<&str> = status
        .split('\0')
        .filter_map(|e| e.strip_prefix("!! ")?.strip_prefix(prefix.as_str()))
        .filter(|p| !p.is_empty())
        .collect();
    // Each pattern's literal start (`.claude/rules/` of `.claude/rules/*.md`),
    // and whether a wildcard follows it.
    let places: Vec<(&str, bool)> = text
        .lines()
        .filter_map(|l| {
            let l = l.trim_end();
            if l.is_empty() || l.starts_with('#') {
                return None;
            }
            let l = l.strip_prefix('!').unwrap_or(l);
            let l = l.strip_prefix('\\').unwrap_or(l);
            let l = l.strip_prefix('/').unwrap_or(l);
            let end = l.find(['*', '?', '[', '\\']).unwrap_or(l.len());
            (l.trim_end_matches('/').contains('/') && end > 0).then(|| (&l[..end], end < l.len()))
        })
        .collect();
    let mut specs = std::collections::BTreeSet::new();
    for e in &ignored {
        if !e.ends_with('/') {
            specs.insert(e.to_string());
            continue;
        }
        for (lit, wild) in &places {
            if e.starts_with(lit) {
                specs.insert(e.to_string());
            } else if lit.starts_with(e) {
                // The deepest folder the pattern names, or the file itself.
                let spec = if *wild {
                    &lit[..lit.rfind('/').map_or(0, |i| i + 1)]
                } else {
                    lit
                };
                specs.insert(spec.to_string());
            }
        }
    }
    let specs: Vec<String> = specs.into_iter().collect();
    let mut files = std::collections::BTreeSet::new();
    // A few hundred at a time keeps each command line short (Windows).
    for chunk in specs.chunks(200) {
        let mut args = vec![
            "--literal-pathspecs",
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-per-directory=.worktreeinclude",
            "--",
        ];
        args.extend(chunk.iter().map(String::as_str));
        let out = git(root, &args)?;
        files.extend(
            out.split('\0')
                .filter(|f| !f.is_empty())
                .map(str::to_string),
        );
    }
    Some(files.into_iter().collect())
}

/// What [`fill_worktrees`] copied into one worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filled {
    /// The worktree's top folder, resolved.
    pub worktree: PathBuf,
    /// How many files were copied.
    pub copied: usize,
    /// The files that weren't, each with why.
    pub failed: Vec<String>,
}

/// Give every other worktree of `root`'s repository that has none of
/// [`include_files`] what Claude Code would have copied into it: a plain `git
/// worktree add` (by an agent, a script or a person) checks out committed files
/// only, so while the config is kept out of git, sessions there would run with
/// no settings, hooks, rules, agents or skills. A worktree with any of these
/// files already is left as it is: its config is its own from then on. Never
/// overwrites a file, never writes through a link out of the worktree, skips
/// links, and skips `.claude/settings.local.json`, which Claude Code reads from
/// the main checkout in every worktree. Into `root`'s folder of each worktree
/// (a project in a subfolder fills its own folder).
pub fn fill_worktrees(root: &Path) -> Vec<Filled> {
    let mut out = Vec::new();
    let Some(list) = git(root, &["worktree", "list", "--porcelain"]) else {
        return out;
    };
    let (Some(top), Some(prefix)) = (
        git(root, &["rev-parse", "--show-toplevel"]),
        git(root, &["rev-parse", "--show-prefix"]),
    ) else {
        return out;
    };
    let here = fs::canonicalize(top.trim()).ok();
    let prefix = prefix.trim().trim_end_matches('/');
    let mut files: Option<Vec<String>> = None;
    for block in list.replace('\r', "").split("\n\n") {
        let mut lines = block.lines();
        let Some(path) = lines.next().and_then(|l| l.strip_prefix("worktree ")) else {
            continue;
        };
        if lines.any(|l| l == "bare" || l.starts_with("prunable")) {
            continue;
        }
        let wt = PathBuf::from(path);
        let Ok(real) = fs::canonicalize(&wt) else {
            continue;
        };
        if here.as_ref() == Some(&real) {
            continue;
        }
        let dst = if prefix.is_empty() {
            wt.clone()
        } else {
            wt.join(prefix)
        };
        if !dst.is_dir() {
            continue;
        }
        let files = files.get_or_insert_with(|| include_files(root).unwrap_or_default());
        if files.is_empty() {
            break;
        }
        if files
            .iter()
            .any(|f| fs::symlink_metadata(dst.join(f)).is_ok())
        {
            continue;
        }
        let mut filled = Filled {
            worktree: real.clone(),
            copied: 0,
            failed: Vec::new(),
        };
        for f in files.iter() {
            if f == ".claude/settings.local.json" {
                continue;
            }
            match copy_new(&root.join(f), &dst.join(f), &real) {
                Ok(true) => filled.copied += 1,
                Ok(false) => {}
                Err(why) => filled.failed.push(format!("{f} ({why})")),
            }
        }
        if filled.copied > 0 || !filled.failed.is_empty() {
            out.push(filled);
        }
    }
    out
}

/// Copy the regular file `from` to `to`, a path inside the worktree whose
/// resolved top is `inside`, only if nothing is there: `Ok(false)` for a link
/// or anything but a file.
fn copy_new(from: &Path, to: &Path, inside: &Path) -> Result<bool, String> {
    let meta = fs::symlink_metadata(from).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Ok(false);
    }
    let parent = to.parent().ok_or("no folder")?;
    // The nearest folder that exists must resolve inside the worktree, so a
    // committed link (`.claude` → elsewhere) never takes the copy out of it.
    let mut near = parent;
    while fs::symlink_metadata(near).is_err() {
        near = near.parent().ok_or("no folder")?;
    }
    if !fs::canonicalize(near).is_ok_and(|n| n.starts_with(inside)) {
        return Err("its folder leads out of the worktree".into());
    }
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let mut src = fs::File::open(from).map_err(|e| e.to_string())?;
    let mut dst = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)
        .map_err(|e| e.to_string())?;
    std::io::copy(&mut src, &mut dst).map_err(|e| e.to_string())?;
    let _ = dst.set_permissions(meta.permissions());
    Ok(true)
}

/// Whether ocgen's block for `root` is in its repository's `.git/info/exclude`.
pub fn excluded_locally(root: &Path) -> bool {
    exclude_location(root)
        .and_then(|(file, prefix)| {
            let text = fs::read_to_string(file).ok()?;
            Some(text.lines().any(|l| l == mark(&prefix)))
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_block_is_removed_whole_and_only_its_own() {
        let mine = exclude_block("a/");
        let theirs = exclude_block("b/");
        let text = format!("*.log\n\n{mine}\n{theirs}");
        let out = without_block(&text, &mark("a/")).unwrap();
        assert_eq!(out, format!("*.log\n\n{theirs}"));
        assert!(without_block(&out, &mark("a/")).is_none());
    }

    #[test]
    fn the_top_of_the_repository_is_dot() {
        assert!(exclude_block("").starts_with("# ocgen:exclude .\n"));
        assert!(exclude_block("").contains("\n/.claude/settings.json\n"));
        assert!(exclude_block("svc/").contains("\n/svc/.claude/settings.json\n"));
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_stays_in_the_worktree_and_never_overwrites() {
        let t = tempfile::tempdir().unwrap();
        let (src, wt, out) = (
            t.path().join("src"),
            t.path().join("wt"),
            t.path().join("out"),
        );
        for d in [&src, &wt, &out] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(src.join("f"), "x\n").unwrap();
        std::os::unix::fs::symlink(src.join("f"), src.join("link")).unwrap();
        // A committed link that leads out of the worktree.
        std::os::unix::fs::symlink(&out, wt.join(".claude")).unwrap();
        let inside = fs::canonicalize(&wt).unwrap();

        assert!(copy_new(&src.join("f"), &wt.join(".claude/rules/f"), &inside).is_err());
        assert!(!out.join("rules").exists());
        assert_eq!(
            copy_new(&src.join("link"), &wt.join("l"), &inside),
            Ok(false)
        );
        assert!(!wt.join("l").exists());
        assert_eq!(copy_new(&src.join("f"), &wt.join("a/f"), &inside), Ok(true));
        fs::write(wt.join("a/f"), "mine\n").unwrap();
        assert!(copy_new(&src.join("f"), &wt.join("a/f"), &inside).is_err());
        assert_eq!(fs::read_to_string(wt.join("a/f")).unwrap(), "mine\n");
    }

    #[test]
    fn folder_names_are_matched_literally() {
        assert_eq!(literal("a[1]*/b?\\"), "a\\[1]\\*/b\\?\\\\");
    }
}
