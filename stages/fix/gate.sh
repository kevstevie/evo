#!/usr/bin/env bash
# Gate for stage: fix
# 1. fix_log.md exists with required sections.
# 2. If there are staged changes, commit them — the pre-commit hook runs
#    build/test/lint, so a hook-rejected commit fails the gate (and fix retries).
# 3. If no changes are staged, the reviewer's verdict was APPROVE with no
#    findings; the gate passes without a commit.
set -euo pipefail

LOG="artifacts/fix_log.md"

for section in "## Findings Addressed" "## Files Changed" "## Findings Deferred"; do
  if ! grep -q "^$section" "$LOG"; then
    echo "missing '$section' in fix_log.md" >&2
    exit 1
  fi
done

git add -A
if git diff --cached --quiet; then
  echo "fix gate ok (no changes — review had no findings to patch)"
  exit 0
fi

if ! git commit -m "evo: fix"; then
  echo "commit rejected — pre-commit hook failed (build/test/lint not green)" >&2
  exit 1
fi

echo "fix gate ok"
