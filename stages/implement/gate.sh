#!/usr/bin/env bash
# Gate for stage: implement
# 1. implement_log.md has required sections + every Task from plan.md reported.
# 2. Stage all changes and commit. The git pre-commit hook (installed by the
#    harness on the worktree) runs build/test/lint. A hook-rejected commit means
#    the implementation is not green — the gate fails and implement retries.
set -euo pipefail

PLAN="artifacts/plan.md"
LOG="artifacts/implement_log.md"

for section in "## Final Test Run" "## Tasks Completed" "## Deviations" "## Test Defects" "## Commit Subject"; do
  if ! grep -q "^$section" "$LOG"; then
    echo "missing '$section' in implement_log.md" >&2
    exit 1
  fi
done

# Every T-N from plan.md must appear in "Tasks Completed".
tasks=$(grep -oE "T[0-9]+" "$PLAN" | sort -u)
done_section=$(awk '/^## Tasks Completed/{flag=1; next} /^## /{flag=0} flag' "$LOG")
missing=()
for t in $tasks; do
  if ! grep -qE "(^|[^A-Za-z])$t([^0-9A-Za-z]|$)" <<<"$done_section"; then
    missing+=("$t")
  fi
done
if [ "${#missing[@]}" -gt 0 ]; then
  echo "Task(s) not reported as completed: ${missing[*]}" >&2
  exit 1
fi

# Pull the LLM-authored one-line subject out of "## Commit Subject" so the
# resulting git commit actually says what changed instead of "evo: implement".
SUBJECT=$(awk '/^## Commit Subject/{flag=1; next} /^## /{flag=0} flag' "$LOG" \
  | sed -E 's/^[[:space:]]+|[[:space:]]+$//g' \
  | grep -m1 -E '\S' \
  || true)
if [ -z "${SUBJECT:-}" ]; then
  echo "'## Commit Subject' section is empty in $LOG" >&2
  exit 1
fi

# Trigger the pre-commit hook (build/test/lint) by attempting a commit.
git add -A
if git diff --cached --quiet; then
  echo "no changes staged for commit" >&2
  exit 1
fi

if ! git commit -m "evo: implement: $SUBJECT"; then
  echo "commit rejected — pre-commit hook failed (build/test/lint not green)" >&2
  exit 1
fi

echo "implement gate ok"
