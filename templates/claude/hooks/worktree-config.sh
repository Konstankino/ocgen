#!/bin/sh
# Claude Code — PostToolUse (Bash) hook, run for a command that names a worktree:
# give a worktree made with a plain `git worktree add` this project's config. Git
# checks out committed files only, and Claude Code copies `.worktreeinclude` only
# into the worktrees it makes itself, so while `.claude/` is kept out of git, a
# session or worker there would run with no settings, hooks, rules, agents or
# skills. A worktree with none of those files gets the copy Claude Code would
# have made; one with any of them is left as it is.
#
# This needs the ocgen binary (`ocgen hook worktree-config`, used whenever a
# compatible ocgen is on PATH). Without one this script does nothing: such a
# worktree stays without the config.
cat >/dev/null
exit 0
