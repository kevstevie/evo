#!/usr/bin/env bash
# Gate for stage: plan
# - all required sections
# - ≥1 numbered task ("1. T1:")
# - every AC-N from requirement.md appears somewhere in plan.md
set -euo pipefail

REQ="artifacts/requirement.md"
PLAN="artifacts/plan.md"

for section in "## Architecture" "## File Structure" "## Task Breakdown" "## Test Strategy" "## Risks"; do
  if ! grep -q "^$section" "$PLAN"; then
    echo "missing '$section' in plan.md" >&2
    exit 1
  fi
done

if ! grep -qE "^[0-9]+\. T[0-9]+:" "$PLAN"; then
  echo "no tasks found (expected '1. T1: ...' lines)" >&2
  exit 1
fi

acs=$(grep -oE "AC-[0-9]+" "$REQ" | sort -u)
missing=()
for ac in $acs; do
  if ! grep -q "$ac" "$PLAN"; then
    missing+=("$ac")
  fi
done
if [ "${#missing[@]}" -gt 0 ]; then
  echo "AC(s) not referenced by any task in plan.md: ${missing[*]}" >&2
  exit 1
fi

echo "plan gate ok"
