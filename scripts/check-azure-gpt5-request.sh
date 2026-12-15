#!/usr/bin/env bash
# Fast regression check for Azure GPT-5 chat request construction.

set -euo pipefail

src="src/kernel/llm_remote.rs"

if [ ! -f "$src" ]; then
    echo "check-azure-gpt5-request: missing $src" >&2
    exit 1
fi

require() {
    local pattern="$1"
    local description="$2"
    if ! grep -Fq "$pattern" "$src"; then
        echo "check-azure-gpt5-request: missing $description" >&2
        exit 1
    fi
}

require 'starts_with_ignore_ascii_case(deployment, b"gpt-5")' 'GPT-5 deployment detection'
# 1536 matches CLI_PYTHON_SYNTH_MAX_TOKENS in src/kernel/cli.rs.  If you
# change the floor in llm_remote.rs::infer_diag_with_progress, update both
# this number AND the cli.rs constant in lock-step — the comment in
# llm_remote.rs documents the dependency.
require 'max_tokens.max(1536)' 'expanded GPT-5 completion budget (matches CLI_PYTHON_SYNTH_MAX_TOKENS)'
require '\"max_completion_tokens\":{},\"reasoning_effort\":\"minimal\"' 'GPT-5 reasoning controls'
# Legacy chat path now selects the field name dynamically via
# `completion_token_field(&cfg)`; assert the helper returns "max_tokens" for
# the OpenAI / non-GPT-5 case (the literal lives in that helper, not the
# `format!` template).
require '"max_tokens"' 'legacy chat model max_tokens field name (in completion_token_field)'
require 'response-empty-reasoning-budget' 'empty reasoning-budget diagnostic'

echo "check-azure-gpt5-request: PASS"
