//! Claude Code–specific project configuration and the Skill data model.
//!
//! These fields live on [`crate::render::Project`] and are only meaningful when
//! its `target` is [`crate::target::Target::ClaudeCode`]. Everything is
//! `#[serde(default)]` so OpenCode state files (which omit them) still load.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::archetype::pick;
use crate::templates;

/// Built-in Claude Code tools that can appear in a skill's `allowed-tools`.
pub const CLAUDE_TOOLS: [&str; 12] = [
    "Read",
    "Write",
    "Edit",
    "Grep",
    "Glob",
    "Bash",
    "WebFetch",
    "WebSearch",
    "TodoWrite",
    "Task",
    "NotebookEdit",
    "Skill",
];

/// Entries in a comma-separated tool list that are not a known built-in, a
/// `Bash(...)`/`Tool(...)` pattern on a known tool, or an `mcp__…` server tool.
/// Used to *warn* (not reject) on likely typos.
pub fn unknown_tools(list: &str) -> Vec<String> {
    list.split(',')
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .filter(|t| {
            !t.starts_with("mcp__")
                && !CLAUDE_TOOLS.contains(&t.split('(').next().unwrap_or(t).trim())
        })
        .map(|t| t.to_string())
        .collect()
}

/// A reusable skill preset (`claude/skill-presets.toml`) that seeds a [`Skill`]
/// with sensible frontmatter and a numbered-step body.
#[derive(Debug, Clone, Deserialize)]
pub struct SkillPreset {
    pub name: String,
    /// When to pick this preset — shown in the `ocgen add skill` menu.
    #[serde(default)]
    pub choose_when: String,
    /// The seeded SKILL.md description (the skill's trigger).
    pub description: String,
    #[serde(default)]
    pub allowed_tools: String,
    #[serde(default)]
    pub disable_model_invocation: bool,
    #[serde(default)]
    pub context_fork: bool,
    #[serde(default)]
    pub agent: String,
    /// A research skill: it runs on the project's research model.
    #[serde(default)]
    pub research: bool,
    /// The skill's `effort` (empty = the session's).
    #[serde(default)]
    pub effort: String,
    /// Language-keyed numbered-step body.
    pub body: HashMap<String, String>,
}

impl SkillPreset {
    /// Turn this preset into a seed [`Skill`] with the given name and language.
    pub fn to_skill(&self, name: &str, lang: &str) -> Skill {
        Skill {
            name: name.to_string(),
            description: self.description.clone(),
            allowed_tools: self.allowed_tools.clone(),
            body: pick(&self.body, lang),
            disable_model_invocation: self.disable_model_invocation,
            context_fork: self.context_fork,
            agent: self.agent.clone(),
            effort: self.effort.clone(),
            ..Default::default()
        }
    }
}

/// Load the skill presets (embedded, override-able).
pub fn skill_presets() -> Result<Vec<SkillPreset>> {
    #[derive(Deserialize)]
    struct Presets {
        #[serde(default, rename = "preset")]
        presets: Vec<SkillPreset>,
    }
    let src = templates::load("claude/skill-presets.toml")?;
    Ok(toml::from_str::<Presets>(&src)?.presets)
}

/// Claude Code generation settings: the global default model alias, the editable
/// `CLAUDE.md` body, what to emit, which power-user defaults to include, which
/// workflow assets to bake in, and plugin/marketplace metadata.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClaudeConfig {
    /// Global default model alias written to settings.json (opus/sonnet/haiku/…).
    pub model: String,
    /// The CLAUDE.md body (project instructions), editable in the wizard.
    pub instructions: String,
    pub output: Output,
    pub powerups: Powerups,
    pub workflow: Workflow,
    pub plugin: PluginMeta,
    pub team: Team,
    /// Project MCP servers, written to `.mcp.json`.
    pub mcp_servers: Vec<McpServer>,
    /// Optional quality-of-life hooks beyond the gates.
    pub hooks_extra: HooksExtra,
    /// Opt-in OS-level sandbox for shell commands.
    pub sandbox: SandboxProfile,
    /// The user's own permission rules, added to the generated ones in
    /// settings.json (`ocgen edit permissions`).
    pub permissions: PermissionRules,
    /// How `/intent` numbers intent files and sizes the GitHub issue draft.
    pub intent: IntentSettings,
    /// The model research runs on: the research roles' model and the one the
    /// skills name when they hand research to a subagent (empty = `opus`).
    pub research_model: String,
    /// The opt-in read-only check against the project's AWS dev account
    /// (`ocgen edit aws`).
    pub aws: AwsSettings,
    /// Keys this ocgen doesn't know (written by a newer one), kept as they are.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// The research model a Claude project gets when it names none: an alias,
/// which follows the newest model of its family.
pub const DEFAULT_RESEARCH_MODEL: &str = "opus";

/// The read-only check of claims against the project's AWS dev account
/// (`ocgen edit aws`). Off unless the project opts in and names the profile and
/// the account; then the agents read AWS through the `aws-read` hook.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AwsSettings {
    pub enabled: bool,
    /// The AWS CLI profile of the dev account (in the user's `~/.aws`).
    pub profile: String,
    /// The region the calls use (empty = the profile's own).
    pub region: String,
    /// The dev account's 12-digit ID: every answer first checks it.
    pub account_id: String,
    /// Let the agents fetch logs into `.claude/aws-logs/` for local analysis
    /// (`ocgen edit aws --logs`). Off by default: it copies log contents to this
    /// machine, which the guidance otherwise forbids.
    pub logs: bool,
    /// The S3 prefixes log fetches may read (`s3://bucket/prefix/`). A bucket can
    /// hold anything, so none is readable until it is named here.
    pub log_prefixes: Vec<String>,
}

impl AwsSettings {
    /// Whether the check renders: switched on, with a profile and a valid account.
    pub fn active(&self) -> bool {
        self.enabled
            && crate::validate::aws_profile(&self.profile).is_ok()
            && crate::validate::aws_account_id(&self.account_id).is_ok()
            && (self.region.is_empty() || crate::validate::aws_region(&self.region).is_ok())
    }

    /// Whether the agents may fetch logs: the check is on, and so are log fetches.
    pub fn fetches_logs(&self) -> bool {
        self.active() && self.logs
    }
}

/// Where the `/intent` templates live in a project. Written once with ocgen's
/// default and then owned by the user (never overwritten).
pub const INTENT_ISSUE_TEMPLATE: &str = ".claude/intent/issue-template.md";
pub const INTENT_FILE_TEMPLATE: &str = ".claude/intent/intent-template.md";

/// /intent's text that /review-intent shares, one template each
/// (`templates/claude/intent/<name>.md.j2`), included by both skills.
pub const INTENT_PARTIALS: [&str; 5] = [
    "reading-copy",
    "writing-standard",
    "numbering",
    "tone-check",
    "browser-review",
];

/// Where GitHub reads a CODEOWNERS file, in its search order (the first one found
/// is used). ocgen links an existing one; it never creates one.
pub const CODEOWNERS_PATHS: [&str; 3] = [".github/CODEOWNERS", "CODEOWNERS", "docs/CODEOWNERS"];

/// Where ocgen 0.7.1 and older kept a symbolic link to the linked CODEOWNERS;
/// the next run removes it.
pub const OLD_CODEOWNERS_LINK: &str = ".claude/CODEOWNERS";

/// What ocgen's CODEOWNERS block makes the /intent approvers required reviewers
/// of (once branch protection requires a review from code owners).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum CodeownersScope {
    /// Every file (`*`): no pull request merges without their review.
    #[default]
    All,
    /// The intent directory.
    Intents,
    /// No block.
    Off,
}

impl CodeownersScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Intents => "intents",
            Self::All => "all",
            Self::Off => "off",
        }
    }
}

/// `/intent` settings (`ocgen edit intent`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntentSettings {
    /// File-name prefix of an intent file, e.g. `ADR` → `ADR-0007-slug.md`.
    pub prefix: String,
    /// Width of the zero-padded number.
    pub digits: u8,
    /// Directory (relative to the project root) that holds the intent files.
    pub dir: String,
    /// Word limit for the GitHub issue description.
    pub max_words: u16,
    /// Remote branch checked for numbers already taken; empty = the remote's default.
    pub branch: String,
    /// Who must sign off before work starts: GitHub handles (`@login`,
    /// `@org/team`), notified by the @mentions in the issue.
    pub approvers: Vec<String>,
    /// The project's existing CODEOWNERS file ocgen keeps its approvers block in
    /// (relative to the project root; empty = not linked).
    pub codeowners: String,
    /// What that block covers.
    pub codeowners_scope: CodeownersScope,
}

/// Read-only tools /intent may use without asking while it runs (skill
/// `allowed-tools`), on top of `WebFetch` for the trusted domains. Nothing here
/// writes, and `gh issue create` stays denied.
pub const INTENT_READ_TOOLS: [&str; 19] = [
    "Read",
    "Grep",
    "Glob",
    "Bash(git log:*)",
    "Bash(git show:*)",
    "Bash(git blame:*)",
    "Bash(git grep:*)",
    "Bash(git diff:*)",
    "Bash(git rev-parse:*)",
    "Bash(git fetch:*)",
    "Bash(git ls-tree:*)",
    "Bash(git ls-remote:*)",
    "Bash(gh issue list:*)",
    "Bash(gh issue view:*)",
    "Bash(gh pr list:*)",
    "Bash(gh pr view:*)",
    "Bash(gh pr diff:*)",
    "Bash(gh search issues:*)",
    "Bash(gh search prs:*)",
];

/// What /review-intent may also run without asking: the reads a diff needs.
/// Like /intent's, nothing here writes, files an issue or posts on a pull
/// request (`gh pr comment` and `gh pr review` ask first: [`PR_POST_ASK`]).
pub const REVIEW_EXTRA_TOOLS: [&str; 4] = [
    "Bash(git merge-base:*)",
    "Bash(git status:*)",
    "Bash(git ls-files:*)",
    "Bash(git rev-list:*)",
];

/// /review-intent's `allowed-tools`: /intent's reads and the diff reads. No
/// WebFetch: the reviewers read the code, and the trusted sites are allowed
/// project-wide anyway.
pub fn review_read_tools() -> Vec<&'static str> {
    INTENT_READ_TOOLS
        .iter()
        .chain(REVIEW_EXTRA_TOOLS.iter())
        .copied()
        .collect()
}

/// Asked while /intent is on: posting on a pull request. /review-intent
/// never posts — its findings reach a pull request only through the issue the
/// user files — and an ask rule puts a human in front of a post even in auto
/// mode. Not a deny: the user's own requests, and Claude Code's
/// `/code-review --comment`, still post once confirmed.
pub const PR_POST_ASK: [&str; 2] = ["Bash(gh pr comment*)", "Bash(gh pr review*)"];

impl Default for IntentSettings {
    fn default() -> Self {
        Self {
            prefix: "ADR".into(),
            digits: 4,
            dir: "docs/adr".into(),
            max_words: 250,
            branch: String::new(),
            approvers: Vec::new(),
            codeowners: String::new(),
            codeowners_scope: CodeownersScope::All,
        }
    }
}

impl IntentSettings {
    /// The skill's `allowed-tools`: the read-only tools plus `WebFetch` scoped to
    /// each of the project's trusted documentation sites. settings.json allows
    /// those too, but a plugin can't set permissions, so the skill keeps them.
    pub fn allowed_tools(&self, trusted: &crate::docs::TrustedDocs) -> String {
        INTENT_READ_TOOLS
            .iter()
            .map(|t| t.to_string())
            .chain(trusted.webfetch_rules())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The first file name, e.g. `ADR-0001` (no slug).
    pub fn first_id(&self) -> String {
        format!(
            "{}-{:0width$}",
            self.prefix,
            1,
            width = self.digits as usize
        )
    }

    /// Check every field; the error names the field.
    pub fn validate(&self) -> Result<()> {
        use crate::validate as v;
        let checks = [
            ("prefix", v::intent_prefix(&self.prefix)),
            ("digits", v::intent_digits(&self.digits.to_string())),
            ("dir", v::intent_dir(&self.dir)),
            (
                "max words",
                v::intent_max_words(&self.max_words.to_string()),
            ),
            ("branch", v::git_branch(&self.branch)),
        ];
        for (field, r) in checks {
            if let Err(e) = r {
                anyhow::bail!("intent {field}: {e}");
            }
        }
        for a in &self.approvers {
            v::approver(a).map_err(|e| anyhow::anyhow!("intent approver: {e}"))?;
        }
        if !self.codeowners.is_empty() && !CODEOWNERS_PATHS.contains(&self.codeowners.as_str()) {
            anyhow::bail!(
                "intent CODEOWNERS: {} isn't a file GitHub reads — use one of {}",
                self.codeowners,
                CODEOWNERS_PATHS.join(", ")
            );
        }
        Ok(())
    }

    /// Add an approver as typed (`alice`, `@org/team`), normalized; one already
    /// there (in any letter case) isn't added twice.
    pub fn add_approver(&mut self, typed: &str) -> Result<()> {
        let a = crate::validate::approver(typed)
            .map_err(|e| anyhow::anyhow!("intent approver: {e}"))?;
        if !self.approvers.iter().any(|x| x.eq_ignore_ascii_case(&a)) {
            self.approvers.push(a);
        }
        Ok(())
    }

    /// Remove an approver, whatever form or letter case it is typed in.
    pub fn remove_approver(&mut self, typed: &str) {
        let t = typed.trim();
        let a = format!("@{}", t.strip_prefix('@').unwrap_or(t));
        self.approvers.retain(|x| !x.eq_ignore_ascii_case(&a));
    }

    /// ocgen's CODEOWNERS block for these settings (without its markers), or
    /// `None` when there is none: no linked file, scope off, or no approvers.
    pub fn codeowners_rule(&self) -> Option<String> {
        if self.codeowners.is_empty() || self.approvers.is_empty() {
            return None;
        }
        let pattern = match self.codeowners_scope {
            CodeownersScope::Off => return None,
            CodeownersScope::All => "*".to_string(),
            CodeownersScope::Intents => format!("/{}/", self.dir.trim_matches('/')),
        };
        Some(format!("{pattern} {}", self.approvers.join(" ")))
    }
}

/// One of settings.json's permission lists. Claude Code checks deny first, then
/// ask, then allow — so a rule in an earlier list wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleList {
    Allow,
    Ask,
    Deny,
}

impl RuleList {
    pub const ALL: [RuleList; 3] = [RuleList::Allow, RuleList::Ask, RuleList::Deny];

    /// The settings.json key.
    pub fn key(self) -> &'static str {
        match self {
            RuleList::Allow => "allow",
            RuleList::Ask => "ask",
            RuleList::Deny => "deny",
        }
    }

    /// Whether this list wins over `other` for the same rule: deny beats ask
    /// beats allow, the order Claude Code checks them in.
    pub fn stricter_than(self, other: RuleList) -> bool {
        let rank = |l: RuleList| match l {
            RuleList::Allow => 0,
            RuleList::Ask => 1,
            RuleList::Deny => 2,
        };
        rank(self) > rank(other)
    }
}

/// Permission rules by list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionRules {
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
}

impl PermissionRules {
    pub fn list(&self, l: RuleList) -> &Vec<String> {
        match l {
            RuleList::Allow => &self.allow,
            RuleList::Ask => &self.ask,
            RuleList::Deny => &self.deny,
        }
    }

    fn list_mut(&mut self, l: RuleList) -> &mut Vec<String> {
        match l {
            RuleList::Allow => &mut self.allow,
            RuleList::Ask => &mut self.ask,
            RuleList::Deny => &mut self.deny,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.ask.is_empty() && self.deny.is_empty()
    }

    /// Every rule with its list, in list order.
    pub fn entries(&self) -> Vec<(RuleList, String)> {
        RuleList::ALL
            .iter()
            .flat_map(|l| self.list(*l).iter().map(|r| (*l, r.clone())))
            .collect()
    }

    /// Add `rule` to list `l`. `Ok(false)` when it is already there; an error when
    /// it is malformed or already in another list (a rule lives in one list).
    pub fn add(&mut self, l: RuleList, rule: &str) -> Result<bool> {
        let rule = rule.trim();
        crate::validate::permission_rule(rule).map_err(anyhow::Error::msg)?;
        if let Some(other) = RuleList::ALL
            .into_iter()
            .find(|o| *o != l && self.list(*o).iter().any(|r| r == rule))
        {
            anyhow::bail!(
                "{rule} is already in the {} list — remove it first",
                other.key()
            );
        }
        let list = self.list_mut(l);
        if list.iter().any(|r| r == rule) {
            return Ok(false);
        }
        list.push(rule.to_string());
        Ok(true)
    }

    /// The list that holds `rule`, if any (the strictest, should several).
    pub fn list_of(&self, rule: &str) -> Option<RuleList> {
        let rule = rule.trim();
        [RuleList::Deny, RuleList::Ask, RuleList::Allow]
            .into_iter()
            .find(|l| self.list(*l).iter().any(|r| r == rule))
    }

    /// Put `rule` in list `l` unless a list at least as strict already holds it;
    /// a looser copy moves out, so the rule still lives in one list. Returns the
    /// list that holds it afterwards. Unlike [`Self::add`], never fails: this is
    /// how settings.json combines ocgen's rules with the user's.
    pub fn tighten(&mut self, l: RuleList, rule: &str) -> RuleList {
        let rule = rule.trim();
        match self.list_of(rule) {
            Some(held) if !l.stricter_than(held) => return held,
            Some(held) => self.list_mut(held).retain(|r| r != rule),
            None => {}
        }
        self.list_mut(l).push(rule.to_string());
        l
    }

    /// Remove `rule` from whichever list holds it. `false` when none does.
    pub fn remove(&mut self, rule: &str) -> bool {
        let rule = rule.trim();
        let mut found = false;
        for l in RuleList::ALL {
            let list = self.list_mut(l);
            let before = list.len();
            list.retain(|r| r != rule);
            found |= list.len() != before;
        }
        found
    }
}

/// Sandbox profile: OS-level containment of Bash (Seatbelt on macOS, bubblewrap
/// on Linux/WSL2), a starter network allowlist, and no unsandboxed retries. The
/// wizard turns it on by default with the approval gate, which is advisory
/// without it. Secret read-denies need no repeat here — permission rules feed
/// the sandbox. Claude Code runs hooks outside its sandbox, so the hooks run
/// the project code they start themselves (the check, the formatter) in an OS
/// sandbox of their own ([`HOOK_DENY_WRITE`]). Native Windows has neither
/// ([`crate::sandbox::NATIVE_WINDOWS`]): there, with it on, a hook refuses the
/// commands Claude runs, and the hooks' check and formatter don't run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxProfile {
    pub enabled: bool,
    /// Domains allowed on top of [`SANDBOX_DOMAINS`].
    pub extra_domains: Vec<String>,
    /// Let sandboxed commands use your push/deploy credentials. Off by default:
    /// the credentials ocgen knows about ([`CREDENTIAL_PATHS`],
    /// [`CREDENTIAL_ENV`]) are withheld, so a push or publish that needs them
    /// fails however the command is phrased. One an OS keychain holds is out of
    /// the sandbox's reach; git starts with no credential helper to ask it
    /// ([`GIT_HELPER_RESET`]), but a command can name one itself.
    pub allow_credentials: bool,
    /// The user was asked and said no, so "chose off" reads apart from "never
    /// asked" (states written before ocgen asked load as `false`).
    pub declined: bool,
    /// Let the check and the formatter the hooks run reach the network. Off by
    /// default: the hooks' own sandbox denies it (all of it — it can't limit it
    /// to some hosts the way Claude Code's can).
    pub hook_network: bool,
    /// More paths the hooks' sandbox lets the check and the formatter read,
    /// on top of [`HOOK_ALLOW_READ`]: `~/…` or absolute. A credential inside
    /// one stays hidden where the sandbox can hide it, else the command is
    /// refused.
    pub hook_read: Vec<String>,
    /// More paths they may read and run programs from ([`HOOK_ALLOW_EXEC`]).
    pub hook_exec: Vec<String>,
    /// More paths they may write ([`HOOK_ALLOW_WRITE`]).
    pub hook_write: Vec<String>,
}

/// Whether the commands Claude runs can be sandboxed here: by Claude Code on
/// macOS (Seatbelt) and Linux/WSL2 (bubblewrap). Not on native Windows
/// ([`crate::sandbox::NATIVE_WINDOWS`]).
pub fn sandbox_supported() -> bool {
    cfg!(any(target_os = "macos", target_os = "linux"))
}

/// Credential files withheld from sandboxed commands: SSH keys, cloud and
/// cluster logins, and the tokens git, GitHub and the package registries in
/// [`SANDBOX_DOMAINS`] push and publish with.
pub const CREDENTIAL_PATHS: [&str; 18] = [
    "~/.ssh",
    "~/.aws",
    "~/.config/gh",
    "~/.netrc",
    "~/.docker/config.json",
    "~/.kube",
    "~/.config/gcloud",
    "~/.azure",
    "~/.git-credentials",
    "~/.config/git/credentials",
    "~/.npmrc",
    "~/.yarnrc.yml",
    "~/.cargo/credentials",
    "~/.cargo/credentials.toml",
    "~/.pypirc",
    "~/.gem/credentials",
    "~/.terraform.d/credentials.tfrc.json",
    "~/.pulumi/credentials.json",
];

/// Credential environment variables withheld from sandboxed commands.
pub const CREDENTIAL_ENV: [&str; 23] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "GITLAB_TOKEN",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AZURE_CLIENT_SECRET",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "NPM_TOKEN",
    "NODE_AUTH_TOKEN",
    "YARN_NPM_AUTH_TOKEN",
    "CARGO_REGISTRY_TOKEN",
    "TWINE_USERNAME",
    "TWINE_PASSWORD",
    "PYPI_TOKEN",
    "UV_PUBLISH_TOKEN",
    "POETRY_PYPI_TOKEN_PYPI",
    "GEM_HOST_API_KEY",
    "DOCKER_PASSWORD",
    "KUBECONFIG",
    "PULUMI_ACCESS_TOKEN",
];

/// Git config set in the environment of Claude Code's shells and hooks while
/// credentials are withheld. The sandbox hides credential files and variables,
/// not an OS keychain: git asks one through a credential helper (osxkeychain,
/// Git Credential Manager, `gh auth git-credential`), and the keychain answers
/// through a system service no file rule covers. An empty `credential.helper`,
/// read after every config file, resets all the helpers git read before it —
/// the per-URL ones too. An agent can still name a helper in its own command
/// (`git -c credential.helper=…`): a guard-rail, like the approval gate's text
/// match. `ocgen verify` warns when one is configured.
pub const GIT_HELPER_RESET: [(&str, &str); 3] = [
    ("GIT_CONFIG_COUNT", "1"),
    ("GIT_CONFIG_KEY_0", "credential.helper"),
    ("GIT_CONFIG_VALUE_0", ""),
];

/// What a hook's own sandbox write-protects when it runs project code (the
/// check, the formatter) — Claude Code doesn't sandbox hooks. Written as the
/// sandbox settings write paths: `~/` the home folder, `./` the project (and
/// the folder the command runs in). The approval store and Claude Code's own
/// settings; what the user's shell, git and ssh run by themselves; and in the
/// project what Claude Code's sandbox protects there, plus the status line,
/// ocgen's state and git's hooks and config. Rendered into the hook env, so the
/// `sh` twin needs no copy.
pub const HOOK_DENY_WRITE: [&str; 24] = [
    "~/.claude",
    "~/.claude.json",
    "~/.bashrc",
    "~/.bash_profile",
    "~/.profile",
    "~/.zshrc",
    "~/.zshenv",
    "~/.zprofile",
    "~/.gitconfig",
    "~/.config/git",
    "~/.ssh",
    "~/.local/bin",
    "~/.cargo/bin",
    "./.claude/settings.json",
    "./.claude/settings.local.json",
    "./.claude/hooks",
    "./.claude/skills",
    "./.claude/agents",
    "./.claude/commands",
    "./.claude/statusline.sh",
    "./.claude/.ocgen-state.json",
    "./.mcp.json",
    "./.git/hooks",
    "./.git/config",
];

/// What the hooks' sandbox lets the check and the formatter read and run, on
/// top of the system's own folders (built into ocgen, per OS): the toolchains.
/// Never writable. Only the ones that exist count; written like
/// [`HOOK_DENY_WRITE`]. Everything not granted here, in [`HOOK_ALLOW_READ`] or
/// [`HOOK_ALLOW_WRITE`] — or by the project's own folder — is denied.
pub const HOOK_ALLOW_EXEC: [&str; 18] = [
    "~/.cargo/bin",
    "~/.rustup",
    "~/.nvm",
    "~/.volta",
    "~/.bun/bin",
    "~/.deno/bin",
    "~/.pyenv",
    "~/.local/bin",
    "~/.local/share/uv",
    "~/.local/share/fnm",
    "~/.local/share/mise",
    "~/go/bin",
    "~/.sdkman",
    "~/AppData/Roaming/npm",
    "~/AppData/Local/Programs/Python",
    "~/AppData/Local/Programs/Git",
    "~/scoop/shims",
    "~/scoop/apps",
];

/// What the hooks' sandbox lets them read (not run): cargo's and git's own
/// configuration (a build fails on one it can see but not read), and packages
/// installed for the user.
pub const HOOK_ALLOW_READ: [&str; 8] = [
    "~/.cargo/config.toml",
    "~/.cargo/config",
    "~/.gitconfig",
    "~/.config/git/config",
    "~/.config/git/ignore",
    "~/.local/lib",
    "~/Library/Python",
    "~/AppData/Roaming/Python",
];

/// What the hooks' sandbox lets them write: the dependency caches (and
/// cargo's lock files beside them). None holds a credential: those live next
/// to them (`~/.cargo/credentials.toml`, `~/.npmrc`), never inside.
pub const HOOK_ALLOW_WRITE: [&str; 22] = [
    "~/.cargo/registry",
    "~/.cargo/git",
    "~/.cargo/.package-cache",
    "~/.cargo/.package-cache-mutate",
    "~/.cargo/.global-cache",
    "~/.npm",
    "~/.cache/pip",
    "~/.cache/uv",
    "~/.cache/go-build",
    "~/.cache/yarn",
    "~/.cache/pre-commit",
    "~/go/pkg/mod",
    "~/.m2/repository",
    "~/.gradle/caches",
    "~/Library/Caches/go-build",
    "~/Library/Caches/pip",
    "~/Library/Caches/Yarn",
    "~/AppData/Local/npm-cache",
    "~/AppData/Local/pip",
    "~/AppData/Local/uv",
    "~/AppData/Local/go-build",
    "~/AppData/Local/Yarn",
];

/// Denied everywhere (with the power-user permissions): reading credentials, and
/// editing or running anything that could self-approve execution. The approval
/// store stays readable: an approval is only an expiry time, and the pre-push
/// hook, which runs inside the sandbox, has to read it (Claude Code turns Read
/// deny rules into sandbox read-denies).
pub const GUARD_DENY: [&str; 9] = [
    "Read(~/.ssh/**)",
    "Read(~/.aws/**)",
    "Read(~/.config/gh/**)",
    "Read(~/.netrc)",
    "Read(~/.docker/config.json)",
    "Read(~/.kube/**)",
    "Read(~/.config/gcloud/**)",
    "Edit(~/.claude/ocgen/**)",
    "Bash(ocgen approve*)",
];

/// Denied whenever the approval gate is on, with or without the permission
/// defaults: the sandbox contains Bash, not the file tools, so file-tool access
/// to the approval store needs rules of its own. An `Edit` rule covers every
/// built-in tool that edits files (Write included; Claude Code never consults a
/// `Write(path)` rule). `ocgen approve` is for a human in their own terminal.
pub const GATE_DENY: [&str; 2] = ["Edit(~/.claude/ocgen/**)", "Bash(ocgen approve*)"];

/// Asked whenever the approval gate is on: edits to what the gate trusts — its
/// hook scripts, the settings that register them, ocgen's state file (which
/// regenerates both), the status line Claude Code runs outside the sandbox, and
/// git hooks. Claude Code protects `.claude` and `.git` on its own, but auto
/// mode hands those writes to its classifier; an ask rule puts a human in front
/// of them. `/path` is the project root and `//**/` any directory (a monorepo's
/// `.git` sits above the project). The same goes for `ocgen edit …` and
/// `ocgen doctor`, which rewrite all of these.
pub const GATE_ASK: [&str; 8] = [
    "Edit(/.claude/hooks/**)",
    "Edit(/.claude/settings.json)",
    "Edit(/.claude/settings.local.json)",
    "Edit(/.claude/.ocgen-state.json)",
    "Edit(/.claude/statusline.sh)",
    "Edit(//**/.git/hooks/**)",
    "Bash(ocgen edit*)",
    "Bash(ocgen doctor*)",
];

/// Asked while ocgen's block in the linked CODEOWNERS makes the /intent
/// approvers code owners: edits to every CODEOWNERS GitHub reads (one it reads
/// earlier than the linked file hides it), and Bash commands that name one — a
/// redirect's target is checked against Edit allow and deny rules, not ask
/// rules. A text match, not a boundary: GitHub's review of the change is.
pub const CODEOWNERS_ASK: [&str; 4] = [
    "Edit(/.github/CODEOWNERS)",
    "Edit(/CODEOWNERS)",
    "Edit(/docs/CODEOWNERS)",
    "Bash(*CODEOWNERS*)",
];

/// Starter network allowlist: source hosting and the common package registries.
pub const SANDBOX_DOMAINS: [&str; 13] = [
    "github.com",
    "api.github.com",
    "*.githubusercontent.com",
    "registry.npmjs.org",
    "crates.io",
    "static.crates.io",
    "index.crates.io",
    "pypi.org",
    "files.pythonhosted.org",
    "proxy.golang.org",
    "registry.terraform.io",
    "releases.hashicorp.com",
    "api.anthropic.com",
];

/// Reads denied everywhere: secrets. Example files (.env.example, example.tfvars)
/// are deliberately not matched.
pub const SECRET_READ_DENY: [&str; 6] = [
    "Read(./.env)",
    "Read(./.env.local)",
    "Read(./**/*.pem)",
    "Read(./**/*.key)",
    "Read(./**/*.tfstate)",
    "Read(./**/*.tfstate.*)",
];

/// High-impact commands Claude Code always asks about (even in auto mode) — a
/// second line behind the approval gate's pattern match. A `*` before the
/// subcommand also covers options there (`pnpm -r publish`, `cargo +nightly
/// publish`, `docker image push`).
pub const HIGH_IMPACT_ASK: [&str; 41] = [
    "Bash(git push:*)",
    "Bash(git commit:*)",
    // A commit made inside another worktree (/workstreams seals a subagent's).
    "Bash(git -C * commit*)",
    "Bash(git -c alias*)",
    "Bash(gh pr merge*)",
    "Bash(gh release*)",
    "Bash(gh workflow run*)",
    "Bash(terraform apply*)",
    "Bash(terraform destroy*)",
    "Bash(pulumi up*)",
    "Bash(pulumi destroy*)",
    "Bash(kubectl apply*)",
    "Bash(kubectl delete*)",
    "Bash(kubectl rollout restart*)",
    "Bash(kubectl rollout undo*)",
    "Bash(kubectl set *)",
    "Bash(helm install*)",
    "Bash(helm upgrade*)",
    "Bash(helm uninstall*)",
    "Bash(npm publish*)",
    "Bash(npm * publish*)",
    "Bash(pnpm publish*)",
    "Bash(pnpm * publish*)",
    "Bash(yarn publish*)",
    "Bash(yarn * publish*)",
    "Bash(bun publish*)",
    "Bash(cargo publish*)",
    "Bash(cargo * publish*)",
    "Bash(docker push*)",
    "Bash(docker * push*)",
    "Bash(docker *--push*)",
    "Bash(curl *--data*)",
    "Bash(curl *--json*)",
    "Bash(curl *--upload-file*)",
    "Bash(curl *--form*)",
    "Bash(curl *-T *)",
    "Bash(curl *-F *)",
    "Bash(curl *-d *)",
    "Bash(ssh *)",
    "Bash(scp *)",
    "Bash(rsync *)",
];

/// A recommended organisation policy (`managed-settings.json`) that projects can't
/// override: no bypass mode, secrets unreadable, high-impact commands always ask,
/// strict sandbox.
pub fn managed_settings_json() -> String {
    let mut deny = vec!["Bash(rm -rf:*)"];
    deny.extend(SECRET_READ_DENY);
    deny.extend(GUARD_DENY);
    let v = serde_json::json!({
        "$schema": "https://json.schemastore.org/claude-code-settings.json",
        "permissions": {
            "disableBypassPermissionsMode": "disable",
            "deny": deny,
            "ask": &HIGH_IMPACT_ASK[..],
        },
        "sandbox": {
            "enabled": true,
            "allowUnsandboxedCommands": false,
            "network": { "allowedDomains": SANDBOX_DOMAINS },
        },
    });
    format!("{}\n", serde_json::to_string_pretty(&v).unwrap_or_default())
}

/// Opt-in hooks beyond the governance gates.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HooksExtra {
    /// After a compaction, re-point Claude at the rules and any `/inquire` ledger.
    pub compact_context: bool,
    /// Desktop notification when Claude needs you or a turn fails.
    pub notify: bool,
    /// Formatter command run after Claude edits a file (empty = off).
    pub format_cmd: String,
    /// Log settings/skills changes made during a session; while the approval gate
    /// or the WebFetch guard is on, also block a change that would weaken it.
    pub config_audit: bool,
    /// Drop a leading `cd` into the folder Claude is already in, so a read-only
    /// command after it isn't asked about under `blockReadsOutsideWorkingDirectories`.
    pub drop_noop_cd: bool,
}

impl Default for HooksExtra {
    fn default() -> Self {
        Self {
            compact_context: true,
            notify: false,
            format_cmd: String::new(),
            config_audit: false,
            drop_noop_cd: true,
        }
    }
}

/// The workflow skills ocgen generates (formerly `.claude/commands/`). A user
/// skill with one of these names would collide with the generated one.
pub const WORKFLOW_SKILLS: [&str; 16] = [
    "multi",
    "intake",
    "refine",
    "improve-prompt",
    "brief",
    "fanout",
    "workstreams",
    "deliver",
    "inquire",
    "intent",
    "review-intent",
    "recap",
    "chapter",
    "proposal",
    "team",
    "team-plan",
];

/// Claude Code's own review commands. No workflow skill may take one of these
/// names: `/review-intent` sits beside them, it doesn't replace them.
pub const CLAUDE_CODE_REVIEW_COMMANDS: [&str; 4] =
    ["review", "code-review", "security-review", "ultrareview"];

/// Workflow skills with side effects: only the user starts them (`/name`).
pub const USER_RUN_WORKFLOWS: [&str; 9] = [
    "multi",
    "fanout",
    "workstreams",
    "deliver",
    "intent",
    "review-intent",
    "recap",
    "team",
    "team-plan",
];

/// Most skills Claude Code preloads into one subagent (its `skills` field).
pub const PRELOAD_SKILLS_MAX: usize = 32;

/// Tools /recap may use without asking while it runs (skill `allowed-tools`).
/// The fetch and the current branch's fast-forward are pinned to one exact
/// command each, so no prefix can carry `+`, `--force` or `--upload-pack`. The
/// local fast-forward batch (`git fetch . …`) and new tracking branches are left
/// out on purpose: their permission prompt is the user's confirmation.
pub const RECAP_TOOLS: [&str; 16] = [
    "Read",
    "Grep",
    "Glob",
    "Edit(./.claude/notes/recap/**)",
    "Bash(git rev-parse:*)",
    "Bash(git for-each-ref:*)",
    "Bash(git rev-list:*)",
    "Bash(git log:*)",
    "Bash(git diff:*)",
    "Bash(git show:*)",
    "Bash(git range-diff:*)",
    "Bash(git status:*)",
    "Bash(git remote)",
    "Bash(git config --get-all remote.origin.fetch)",
    "Bash(git fetch --prune --no-tags --no-recurse-submodules origin)",
    "Bash(git merge --ff-only --no-overwrite-ignore @{u})",
];

/// Tools /workstreams may use without asking while it runs (skill
/// `allowed-tools`): reads of the repository from the main checkout, on full
/// refs, and the board folder. Creating, merging, sealing (`git -C <worktree>
/// add` and `commit`) and removing worktrees and branches are left out on
/// purpose: their permission prompt is the user's confirmation.
pub const WORKSTREAMS_TOOLS: [&str; 14] = [
    "Read",
    "Grep",
    "Glob",
    "Edit(./.claude/workstreams/**)",
    "Bash(git rev-parse:*)",
    "Bash(git worktree list:*)",
    "Bash(git for-each-ref:*)",
    "Bash(git log:*)",
    "Bash(git diff:*)",
    "Bash(git status:*)",
    "Bash(git rev-list:*)",
    "Bash(git merge-base:*)",
    "Bash(git show:*)",
    "Bash(git check-ignore:*)",
];

/// Tools /brief may use without asking while it runs (skill `allowed-tools`):
/// only `git rev-parse`, which the generated allow list doesn't carry (the
/// worktree check and the brief's `Commit:` line). The brief itself is written
/// with the Write tool under the project's own Write rule: no `Write` or `Edit`
/// here, which `skill_issues` flags on a model-invocable skill.
pub const BRIEF_TOOLS: [&str; 1] = ["Bash(git rev-parse:*)"];

/// Tools /chapter may use without asking while it runs (skill `allowed-tools`):
/// git's reads, a word count, and writes to its own book and the GitHub request
/// folder. Both `Edit` rules are scoped, so `skill_issues` doesn't flag them on
/// a model-invocable skill, and they work without the project's own Write rule.
/// `git remote` is pinned to its bare form: `git remote add` writes.
pub const CHAPTER_TOOLS: [&str; 10] = [
    "Bash(git rev-parse:*)",
    "Bash(git log:*)",
    "Bash(git show:*)",
    "Bash(git blame:*)",
    "Bash(git status:*)",
    "Bash(git diff:*)",
    "Bash(git remote)",
    "Bash(wc:*)",
    "Edit(./.claude/notes/book/**)",
    "Edit(./.claude/notes/github/**)",
];

/// Tools /proposal may use without asking while it runs (skill `allowed-tools`):
/// git's reads, listing and word-counting its own files, and writes to its own
/// folder. The `Edit` rule is scoped, so `skill_issues` doesn't flag it on a
/// model-invocable skill. Publishing the Artifact is left to the user's own
/// permission settings: that tool exists only in some sessions.
pub const PROPOSAL_TOOLS: [&str; 7] = [
    "Bash(git rev-parse:*)",
    "Bash(git log:*)",
    "Bash(git show:*)",
    "Bash(git status:*)",
    "Bash(ls:*)",
    "Bash(wc:*)",
    "Edit(./.claude/notes/proposals/**)",
];

/// One project MCP server (`.mcp.json` entry).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServer {
    pub name: String,
    /// `stdio`, `http` or `sse`.
    pub transport: String,
    /// stdio: the program to run, its arguments and environment.
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// http/sse: the endpoint and request headers.
    pub url: String,
    pub headers: BTreeMap<String, String>,
    /// Pre-approve for the team via `enabledMcpjsonServers` (applies once the
    /// workspace is trusted).
    pub pre_approve: bool,
    /// `.mcp.json` fields ocgen doesn't model (e.g. on a server added by hand),
    /// written back as they are. Kept under a key of their own in the state, not
    /// flattened: a value ocgen can't read into one of its fields (an argument
    /// that isn't a string) is kept here under that field's name.
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl McpServer {
    /// The `.mcp.json` value for this server.
    pub fn to_json(&self) -> serde_json::Value {
        let mut v = serde_json::json!({ "type": self.transport });
        let o = v.as_object_mut().unwrap();
        if self.transport == "stdio" {
            o.insert("command".into(), self.command.clone().into());
            if !self.args.is_empty() {
                o.insert("args".into(), serde_json::json!(self.args));
            }
            if !self.env.is_empty() {
                o.insert("env".into(), serde_json::json!(self.env));
            }
        } else {
            o.insert("url".into(), self.url.clone().into());
            if !self.headers.is_empty() {
                o.insert("headers".into(), serde_json::json!(self.headers));
            }
        }
        for (k, x) in &self.extra {
            o.entry(k.clone()).or_insert_with(|| x.clone());
        }
        v
    }

    /// Where it runs, for listings: the command line or the URL.
    pub fn target(&self) -> String {
        if self.transport == "stdio" {
            std::iter::once(self.command.as_str())
                .chain(self.args.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            self.url.clone()
        }
    }

    /// Env/header entries that look like credentials but hold a literal value
    /// instead of a `${VAR}` reference.
    pub fn literal_secrets(&self) -> Vec<String> {
        const SECRETISH: [&str; 6] = ["TOKEN", "KEY", "SECRET", "PASSWORD", "AUTH", "CREDENTIAL"];
        self.env
            .iter()
            .chain(self.headers.iter())
            .filter(|(k, v)| {
                let k = k.to_uppercase();
                SECRETISH.iter().any(|s| k.contains(s)) && !v.trim().is_empty() && !v.contains("${")
            })
            .map(|(k, _)| k.clone())
            .collect()
    }
}

/// Parse `A=1, B=${B}` into a map (values may contain `=`). Empty input → empty map.
pub fn parse_kv_list(s: &str) -> Result<BTreeMap<String, String>, String> {
    let mut m = BTreeMap::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (k, v) = part
            .split_once('=')
            .ok_or_else(|| format!("'{part}' needs the form NAME=value"))?;
        let k = k.trim();
        if k.is_empty() {
            return Err(format!("'{part}' has an empty name"));
        }
        m.insert(k.to_string(), v.trim().to_string());
    }
    Ok(m)
}

/// Inverse of [`parse_kv_list`].
pub fn format_kv_list(m: &BTreeMap<String, String>) -> String {
    m.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Valid `effort` values for a subagent or skill.
pub const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// Valid subagent `permissionMode` values.
pub const PERMISSION_MODES: [&str; 7] = [
    "default",
    "acceptEdits",
    "plan",
    "auto",
    "dontAsk",
    "bypassPermissions",
    "manual",
];
/// Valid subagent `memory` scopes.
pub const MEMORY_SCOPES: [&str; 3] = ["project", "local", "user"];

/// Split a comma-separated list into trimmed, non-empty names.
pub fn split_list(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(String::from)
        .collect()
}

/// Claude Code Agent Teams settings (experimental, opt-in). When enabled, the
/// generated settings.json sets `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1` and a
/// `teammateMode`, and a `/team` command + CLAUDE.md guidance are emitted.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Team {
    pub enabled: bool,
    /// Teammate display mode: in-process (default) / auto / tmux / iterm2.
    pub mode: String,
    /// Emit commented TeammateIdle/TaskCreated/TaskCompleted hook stubs.
    pub hooks: bool,
    /// Emit the `/team-plan` command and gate task creation on an approved plan
    /// (`.claude/team/plan.md` must contain `Status: APPROVED`).
    pub plan_gate: bool,
    /// Minimum self-assessed confidence (0–100) a teammate must record before a
    /// task may be completed. `0` disables the gate. Defaults to 96 in the wizard.
    pub confidence_threshold: u8,
    /// Require a mitigation round for every risk in the plan's risk register
    /// before teammates may go idle.
    pub risk_rounds: bool,
    /// Gate high-impact external / substantial-side-effect actions (ssh, cloud
    /// mutations, git push/merge, deploys, publishes) behind a human-created
    /// approval marker, enforced deterministically by a PreToolUse hook. This is
    /// emitted independently of `hooks` so the safety line is never silently off.
    pub approval_gate: bool,
}

/// Which artifact trees to write.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Output {
    pub project: bool,
    pub plugin: bool,
}

impl Default for Output {
    fn default() -> Self {
        Self {
            project: true,
            plugin: false,
        }
    }
}

/// Power-user defaults to fold into the generated settings.json.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Powerups {
    pub permissions: bool,
    pub hooks: bool,
    pub output_style: bool,
    pub statusline: bool,
}

impl Default for Powerups {
    fn default() -> Self {
        Self {
            permissions: true,
            hooks: true,
            output_style: true,
            statusline: true,
        }
    }
}

/// Which reusable workflow commands to emit into the project.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Workflow {
    pub intake: bool,
    pub refine: bool,
    /// Emit the `/improve-prompt` command (improves a prompt in-session using
    /// Anthropic's prompt-engineering technique). The matching skill preset is
    /// available via `ocgen add skill`.
    pub improve_prompt: bool,
    /// Emit the `/brief` brief writer: an interview informed by the code, a dry
    /// run of the target skill for what it would still ask, a live page in the
    /// browser; the brief in `.claude/briefs/<slug>.md` ends with the command to
    /// type, and `/deliver`, `/inquire` and `/workstreams` read it first and skip
    /// what it settles. Rendered only when at least one of those targets is on.
    /// Model-invocable (with `when_to_use`), like `/inquire` and `/intake`.
    pub brief: bool,
    /// Emit the `/fanout` command + CLAUDE.md protocol for fanning work out to
    /// worktree-isolated subagents (`.worktreeinclude` is written either way).
    pub fanout: bool,
    /// Emit CLAUDE.md guidance to build self-checking/verification into the todo
    /// list for complex prompts (definition-of-done, per-task verify, self-review,
    /// confidence self-rating).
    pub verify_todos: bool,
    /// Route research to the generated, shell-free `explorer` subagent: deny
    /// Claude Code's built-in `Explore` agent (`Agent(Explore)`) and say so in the
    /// workflow rule. Explore ignores CLAUDE.md and reaches for shell one-liners
    /// (`cd …;`, `find -exec`, loops, sed scripts) that prompt every time under
    /// `blockReadsOutsideWorkingDirectories`. Only applies when the project has
    /// an `explorer` subagent.
    pub prefer_explorer: bool,
    /// Emit the `/deliver` end-to-end pipeline command + delivery/multi-session
    /// guidance.
    pub deliver: bool,
    /// Emit the `/workstreams` board command: one main session plans a goal into
    /// workstreams, each worked in its own worktree by a session or a subagent,
    /// collects their reports, checks each branch and merges them in order; the
    /// `workstreams-merge-gate` hook refuses a merge of a branch the board
    /// hasn't marked ready (or that moved since). User-run only.
    pub workstreams: bool,
    /// Emit the `/inquire` codebase-understanding loop (sharpen each question,
    /// answer with file:line evidence, end with one hint (not a question), keep a git-ignored
    /// ledger under `.claude/notes/`) and route `/deliver` "understand" goals to it.
    pub inquire: bool,
    /// Emit the `/intent` workflow: improve the prompt, investigate, agree a plan,
    /// optionally write a numbered intent file, and draft the GitHub issue (which
    /// the user files — `gh issue create` is denied). See [`IntentSettings`].
    pub intent: bool,
    /// Emit the `/recap` daily recap: sync branches with the remote (fast-forward
    /// only, new remote branches tracked locally), analyze each branch changed
    /// since the last recap, and report per branch, plus new GitHub comments and
    /// reviews on the related issues and PRs (fetched by the `recap-github` hook).
    /// User-run only — it moves refs.
    pub recap: bool,
    /// Emit the `/chapter` book writer: from the docs, code, git history and
    /// GitHub issues and pull requests, one plain-language chapter about a part of
    /// the system, as text to be read aloud, in `.claude/notes/book/`, with its
    /// evidence in a separate sources file and where to dig deeper. Model-invocable
    /// (with `when_to_use`): it writes only to its own git-ignored folder.
    pub chapter: bool,
    /// Emit the `/proposal` page writer: a short proposal for another team, with
    /// only the diagrams its readers need, built from working files in
    /// `.claude/notes/proposals/<slug>/` and published as a private Claude
    /// Artifact. Model-invocable (with `when_to_use`): it writes only to its own
    /// git-ignored folder, and an Artifact starts private.
    pub proposal: bool,
    /// Minimum confidence (0–100) a subagent that wrote files must state before it
    /// may stop, enforced by a `SubagentStop` hook. `0` disables. This pairs with
    /// worktree isolation to give isolated writes + enforced per-worker confidence.
    pub subagent_confidence: u8,
    /// How many times one gate may block the same agent on the same thing before
    /// the loop guard escalates (quality gates release the agent, marked
    /// UNRESOLVED; approval gates stay closed and halt it). `0` = unbounded.
    pub loop_guard_max: u8,
    /// A command that must pass (exit 0) before a worker that changed files may
    /// finish or a team task may complete — e.g. `cargo test`. An objective check
    /// next to the self-reported confidence. Empty = off.
    pub check_cmd: String,
}

impl Default for Workflow {
    fn default() -> Self {
        Self {
            intake: true,
            refine: true,
            improve_prompt: true,
            brief: true,
            fanout: true,
            verify_todos: true,
            prefer_explorer: true,
            deliver: true,
            workstreams: true,
            inquire: true,
            intent: true,
            recap: true,
            chapter: true,
            proposal: true,
            subagent_confidence: 96,
            loop_guard_max: 3,
            check_cmd: String::new(),
        }
    }
}

/// Model aliases a subagent's `model` field accepts (besides a full model ID).
pub const AGENT_MODEL_ALIASES: [&str; 5] = ["opus", "sonnet", "haiku", "fable", "inherit"];

/// Whether `m` is a valid subagent model: an alias, or a full Claude model ID such
/// as `claude-opus-5-5` (optionally with the `[1m]` long-context suffix).
pub fn is_valid_agent_model(m: &str) -> bool {
    let m = m.trim();
    if AGENT_MODEL_ALIASES.contains(&m) {
        return true;
    }
    let id = m.strip_suffix("[1m]").unwrap_or(m);
    id.strip_prefix("claude-").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
    })
}

/// Longest skill name Claude Code accepts.
pub const SKILL_NAME_MAX: usize = 64;
/// Longest description the portable Agent Skills format (claude.ai / API upload) accepts.
pub const SKILL_DESCRIPTION_MAX: usize = 1024;
/// Claude Code truncates `description` + `when_to_use` beyond this in the skill listing.
pub const SKILL_LISTING_MAX: usize = 1536;

/// How much of an invoked skill Claude Code carries through compaction: its
/// first 5,000 tokens.
pub const SKILL_COMPACTION_TOKENS: usize = 5_000;
/// A rough token count: about 4 characters of English per token, and UTF-8's
/// 2 bytes per Cyrillic letter land near Ukrainian's rate too.
const BYTES_PER_TOKEN: usize = 4;

/// Skill names Claude Code keeps for skills synced from claude.ai: a project
/// skill with one of them never loads.
pub const RESERVED_SKILL_NAMES: [&str; 2] = ["synced", "anthropic-skills"];

/// The skill name Claude Code (2.1.332+) keeps for its own computer use on a
/// Mac where that is on: a skill or command of this name stops loading there,
/// so on a shared project it fails for whichever teammate turns computer use on.
pub const COMPUTER_USE_SKILL: &str = "computer-use";

/// Why Claude Code doesn't load a skill by this name, or `None` when it does.
pub fn reserved_skill_name(name: &str) -> Option<&'static str> {
    if RESERVED_SKILL_NAMES.contains(&name) {
        Some("is reserved for skills synced from claude.ai: Claude Code never loads a skill by that name")
    } else if name == COMPUTER_USE_SKILL {
        Some("is reserved on a Mac with computer use turned on: Claude Code doesn't load a skill or command by that name there")
    } else {
        None
    }
}

/// A frontmatter value as YAML reads it back unchanged: as typed when YAML
/// takes it as that text, otherwise double-quoted. Unquoted, ` #` starts a
/// comment that cuts the value short, `[issue]` is a list, `No` a boolean, `42`
/// a number, and `a: b` or `[a] [b]` don't parse (Claude Code then loads the
/// file only through its own fallback quoting). A value that is already one
/// quoted scalar is written as it is.
pub fn yaml_scalar(s: &str) -> String {
    if quoted_scalar(s) {
        return s.to_string();
    }
    let lower = s.to_ascii_lowercase();
    let reserved = matches!(
        lower.as_str(),
        "true" | "false" | "yes" | "no" | "y" | "n" | "on" | "off" | "null" | "~"
    );
    // Numbers, and what YAML 1.1 parsers also read as one or as a date
    // (`1_000`, `0b101`, `+1`, `.inf`, `2025-01-31`).
    let numeric = s.parse::<f64>().is_ok()
        || (!s.contains(char::is_whitespace)
            && s.starts_with(|c: char| c.is_ascii_digit() || c == '+' || c == '.'));
    let risky = s.is_empty()
        || reserved
        || numeric
        || s.starts_with(|c: char| c.is_whitespace() || "-?:,[]{}#&*!|>'\"%@`".contains(c))
        || s.ends_with(|c: char| c.is_whitespace() || c == ':')
        || s.contains(": ")
        || s.contains(" #")
        || s.chars().any(char::is_control);
    if risky {
        // A JSON string is a valid YAML double-quoted scalar.
        serde_json::Value::from(s).to_string()
    } else {
        s.to_string()
    }
}

/// Whether `s` is already one YAML-quoted scalar, such as a value typed as
/// `"[issue]"` before ocgen quoted: written as it is, YAML reads what was meant.
fn quoted_scalar(s: &str) -> bool {
    if s.len() < 2 || s.chars().any(char::is_control) {
        return false;
    }
    if let Some(inner) = s.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        // Every inner `"` is escaped, and no `\` escapes the closing quote.
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '"' || (c == '\\' && chars.next().is_none()) {
                return false;
            }
        }
        return true;
    }
    // Inside single quotes, a quote is written twice.
    s.strip_prefix('\'')
        .and_then(|r| r.strip_suffix('\''))
        .is_some_and(|inner| !inner.replace("''", "").contains('\''))
}

/// Whether `name` follows the skill naming rule: lowercase letters, digits and
/// hyphens, starting with a letter or digit, at most [`SKILL_NAME_MAX`] chars.
pub fn is_valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= SKILL_NAME_MAX
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// "What makes a skill good", as checks: each entry is one problem that makes a
/// skill fail to trigger, overreach, or bloat context. Empty = no problems found.
pub fn skill_issues(s: &Skill) -> Vec<String> {
    let mut w = Vec::new();
    if !is_valid_skill_name(&s.name) {
        w.push(format!(
            "name must be lowercase letters, digits and hyphens (≤ {SKILL_NAME_MAX} chars)"
        ));
    } else if let Some(why) = reserved_skill_name(&s.name) {
        w.push(format!("'{}' {why}; rename it", s.name));
    }

    // The description is the trigger: Claude loads a skill from it alone.
    let desc = s.description.trim();
    let auto = !s.disable_model_invocation;
    if desc.is_empty() {
        w.push("description is empty — Claude can't know when to use it".into());
    } else if desc.chars().count() < 40 && auto {
        w.push("description is too short to trigger reliably — say what it does and when".into());
    }
    let listed = desc.chars().count() + s.when_to_use.trim().chars().count();
    if listed > SKILL_LISTING_MAX {
        w.push(format!(
            "description + when_to_use is over {SKILL_LISTING_MAX} characters — Claude Code truncates the rest"
        ));
    } else if desc.chars().count() > SKILL_DESCRIPTION_MAX {
        w.push(format!(
            "description is over {SKILL_DESCRIPTION_MAX} characters — too long to upload to claude.ai or the API"
        ));
    }
    if auto && !desc.is_empty() {
        let text = format!("{} {}", desc, s.when_to_use).to_lowercase();
        let says_when = ["use when", "when ", "use for", "invoke", "use it"]
            .iter()
            .any(|k| text.contains(k));
        if !says_when {
            w.push("description doesn't say when to use it — add \"Use when …\" in the words you'd type".into());
        }
    }

    // Keep SKILL.md short; detail loads on demand from supporting files.
    if s.body.lines().count() > 500 {
        w.push("body is over 500 lines — move reference detail to reference.md".into());
    }
    let tokens = s.body.len() / BYTES_PER_TOKEN;
    if tokens > SKILL_COMPACTION_TOKENS {
        w.push(format!(
            "body is about {tokens} tokens — after compaction Claude Code keeps only a skill's first 5,000; put the rules that must always hold first, and move detail to reference.md"
        ));
    }

    // Fewest tools that work.
    let tools: Vec<&str> = s
        .allowed_tools
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    if tools.contains(&"Bash") {
        w.push(
            "allowed-tools pre-approves every shell command — scope it, e.g. Bash(git status:*)"
                .into(),
        );
    }
    // Claude runs a skill's script from the session's folder, never the skill's.
    if let Some(rule) = tools.iter().find(|t| {
        t.strip_prefix("Bash(").is_some_and(|cmd| {
            cmd.split_whitespace()
                .any(|w| w.starts_with("scripts/") || w.starts_with("./scripts/"))
        })
    }) {
        w.push(format!(
            "allowed-tools {rule} never matches: Claude runs the script from the session's folder — write Bash(${{CLAUDE_SKILL_DIR}}/scripts/…) and run it as ${{CLAUDE_SKILL_DIR}}/scripts/… in the body"
        ));
    }
    // Scoped Bash(cmd:*) patterns are the recommended least-privilege form; only
    // file edits and an unscoped Bash are broad side effects.
    let side_effects = tools
        .iter()
        .any(|t| matches!(*t, "Write" | "Edit" | "NotebookEdit" | "Bash"));
    if auto && side_effects {
        w.push("Claude may run it on its own with edits or any shell command pre-approved — make it user-run only, or drop those tools".into());
    }

    if s.disable_model_invocation && s.hidden_from_menu {
        w.push("user-run only AND hidden from the / menu — nobody can invoke it".into());
    }
    // `background: false` also keeps a skill that isn't forked in the
    // conversation (Claude Code 2.1.337+); `true` only means something for a fork.
    if s.background == Some(true) && !s.context_fork {
        w.push("background: true only applies to a forked skill (context: fork)".into());
    }
    let effort = s.effort.trim();
    if !effort.is_empty() && !EFFORT_LEVELS.contains(&effort) {
        w.push(format!(
            "unknown effort '{effort}' (use {})",
            EFFORT_LEVELS.join("/")
        ));
    }
    w
}

/// Claude often reads only about this many lines of a long file to decide
/// whether to read the rest, so a longer reference file starts with a contents list.
pub const REFERENCE_CONTENTS_AFTER: usize = 100;
/// How far from the top a contents list still counts.
const CONTENTS_WITHIN: usize = 30;
/// Words that show SKILL.md says what its scripts need (English, Ukrainian).
const INSTALL_WORDS: [&str; 7] = [
    "install",
    "require",
    "needs",
    "dependenc",
    "встанов",
    "потреб",
    "залежн",
];

/// The rules for a skill's own files on disk, in `dir` (`.claude/skills/<name>`):
/// a long reference file starts with a contents list, every reference file is
/// linked from SKILL.md itself (one level deep), and helpers in `scripts/` come
/// with a note on what they need. `body` is the SKILL.md text that links them.
/// The files are the user's, so these are reported, never fixed. Empty = no
/// problems found (or no folder).
pub fn skill_file_issues(dir: &Path, body: &str) -> Vec<String> {
    let mut files = Vec::new();
    collect_files(dir, dir, &mut files);
    files.sort();
    // Reference files: the Markdown beside SKILL.md, outside scripts/.
    let refs: Vec<(&String, String)> = files
        .iter()
        .filter(|rel| {
            rel.to_lowercase().ends_with(".md")
                && rel.as_str() != "SKILL.md"
                && !rel.starts_with("scripts/")
        })
        .filter_map(|rel| fs::read_to_string(dir.join(rel)).ok().map(|t| (rel, t)))
        .collect();

    let mut w = Vec::new();
    for (rel, text) in &refs {
        let n = text.lines().count();
        if n > REFERENCE_CONTENTS_AFTER && !has_contents_list(text) {
            w.push(format!(
                "{rel} is {n} lines with no contents list at the top — Claude may read only the first ~{REFERENCE_CONTENTS_AFTER} lines; list its sections first"
            ));
        }
    }
    for (rel, _) in &refs {
        if body.contains(rel.as_str()) {
            continue;
        }
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let via = refs
            .iter()
            .find(|(other, text)| other != rel && text.contains(name));
        w.push(match via {
            Some((via, _)) => format!(
                "{rel} is reached only through {via} — link it from SKILL.md (references stay one level deep)"
            ),
            None => format!("{rel} isn't linked from SKILL.md — Claude won't know to read it"),
        });
    }

    let helpers = files.iter().any(|rel| {
        rel.strip_prefix("scripts/").is_some_and(|f| {
            let name = f.rsplit('/').next().unwrap_or(f);
            !name.starts_with('.') && !name.eq_ignore_ascii_case("README.md")
        })
    });
    let lower = body.to_lowercase();
    if helpers && !INSTALL_WORDS.iter().any(|k| lower.contains(k)) {
        w.push("scripts/ has helpers, but SKILL.md never says what they need or how to install it — add it next to the step that runs them".into());
    }
    w
}

/// A `Contents` / `Table of contents` / `Зміст` heading (or bold line) near the top.
fn has_contents_list(text: &str) -> bool {
    text.lines().take(CONTENTS_WITHIN).any(|line| {
        let t = line.trim();
        if !(t.starts_with('#') || t.starts_with("**")) {
            return false;
        }
        let label = t
            .trim_matches(|c: char| c == '#' || c == '*' || c == ':' || c.is_whitespace())
            .to_lowercase();
        matches!(label.as_str(), "contents" | "table of contents" | "зміст")
    })
}

/// Every file under `dir`, as a path relative to `root` with `/` separators.
fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // Not followed through a symlink, so a link loop can't recurse forever.
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            collect_files(root, &path, out);
        } else if let Ok(rel) = path.strip_prefix(root) {
            let parts: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            out.push(parts.join("/"));
        }
    }
}

/// Plugin/marketplace metadata for the distributable output.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginMeta {
    pub repo_owner: String,
    pub repo_name: String,
    pub version: String,
    pub display_name: String,
}

/// A Claude Code skill (`.claude/skills/<name>/SKILL.md`). May be authored
/// standalone or derived from an agent role (`role` names the archetype).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// Comma-separated allow-list, e.g. `Read, Grep, Bash(git *)`.
    pub allowed_tools: String,
    pub body: String,
    /// The archetype this skill was derived from, if any.
    pub role: Option<String>,
    /// Extra trigger context appended to the description (`when_to_use`).
    pub when_to_use: String,
    /// Autocomplete hint for arguments (`argument-hint`).
    pub argument_hint: String,
    /// `disable-model-invocation: true` — a user-run-only task skill.
    pub disable_model_invocation: bool,
    /// Emit `user-invocable: false` (Claude-only background knowledge).
    pub hidden_from_menu: bool,
    /// Run in a forked subagent context (`context: fork`).
    pub context_fork: bool,
    /// Subagent type to fork into (`agent`, only with `context_fork`).
    pub agent: String,
    /// Model alias to pin for this skill's turn (empty = inherit).
    pub model: String,
    /// Globs (space-separated) that limit when the skill auto-activates.
    pub paths: String,
    /// Named positional arguments (space-separated) → `$name` in the body.
    pub arguments: String,
    /// Tools removed while the skill is active.
    pub disallowed_tools: String,
    /// Effort for the skill's turn (low/medium/high/xhigh/max; empty = inherit).
    pub effort: String,
    /// With `context: fork`: `Some(false)` waits for the fork's result in the
    /// invoking turn. Claude Code otherwise runs it in the background, with the
    /// smaller tool set background subagents get; `Some(true)` says so explicitly
    /// (what ocgen offered before), `None` leaves it to that default.
    /// Without a fork, `Some(false)` keeps the running skill in the conversation
    /// where Claude Code (2.1.337+) offers to move it to the background: Desktop,
    /// cloud and Remote Control sessions.
    pub background: Option<bool>,
}
