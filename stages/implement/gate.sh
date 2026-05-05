#!/usr/bin/env bash
# Gate for stage: implement
# - implement_log.md has required sections + every Task from plan.md
# - actually re-runs the test command extracted from test_plan.md
# - all tests must currently pass
set -euo pipefail

PLAN="artifacts/plan.md"
TEST_PLAN="artifacts/test_plan.md"
LOG="artifacts/implement_log.md"

for section in "## Final Test Run" "## Tasks Completed" "## Deviations" "## Test Defects"; do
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

# Extract the test command from test_plan.md's "Stack & Test Command" section.
# Convention: the section contains a backtick-quoted command on a line.
test_cmd=$(awk '/^## Stack & Test Command/{flag=1; next} /^## /{flag=0} flag' "$TEST_PLAN" \
  | grep -oE '`[^`]+`' | head -n1 | tr -d '`')

if [ -z "$test_cmd" ]; then
  echo "could not extract test command from '## Stack & Test Command' section of test_plan.md" >&2
  exit 1
fi

echo "running tests: $test_cmd" >&2
if ! eval "$test_cmd"; then
  echo "test command FAILED — implementation is not green" >&2
  exit 1
fi

echo "implement gate ok"
