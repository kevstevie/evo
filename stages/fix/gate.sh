#!/usr/bin/env bash
# Gate for stage: fix
# 1. fix_log.md exists with required sections.
# 2. If there are staged changes, commit them — the pre-commit hook runs
#    build/test/lint, so a hook-rejected commit fails the gate (and fix retries).
# 3. If no changes are staged, the reviewer's verdict was APPROVE with no
#    findings; the gate passes without a commit.
set -euo pipefail

LOG="artifacts/fix_log.md"

for section in "## Findings Addressed" "## Files Changed" "## Findings Deferred" "## Commit Subject"; do
  if ! grep -q "^$section" "$LOG"; then
    echo "missing '$section' in fix_log.md" >&2
    exit 1
  fi
done

# LLM-authored subject — empty is allowed (means "nothing to patch this iteration").
SUBJECT=$(awk '/^## Commit Subject/{flag=1; next} /^## /{flag=0} flag' "$LOG" \
  | sed -E 's/^[[:space:]]+|[[:space:]]+$//g' \
  | grep -m1 -E '\S' \
  || true)

git add -A
if git diff --cached --quiet; then
  if [ -n "${SUBJECT:-}" ]; then
    echo "warning: '## Commit Subject' is set but no files changed; skipping commit" >&2
  fi
  echo "fix gate ok (no changes — review had no findings to patch)"
  exit 0
fi

if [ -z "${SUBJECT:-}" ]; then
  echo "files changed but '## Commit Subject' is empty in $LOG" >&2
  exit 1
fi

if ! git commit -m "evo: fix: $SUBJECT"; then
  echo "commit rejected — pre-commit hook failed (build/test/lint not green)" >&2
  exit 1
fi

echo "fix gate ok"
