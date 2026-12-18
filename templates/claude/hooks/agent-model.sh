#!/bin/sh
# Claude Code — PostToolUse (Agent|Task) hook: tell the lead when a subagent it
# started got another model than its agent file sets, or the call asks for. It
# runs in the ocgen binary (`ocgen hook agent-model`); this stand-in, used where
# no compatible ocgen is installed, says nothing. It's a note, not a gate: the
# subagent runs either way.
exit 0
