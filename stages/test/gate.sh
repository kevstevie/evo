#!/usr/bin/env bash
# Gate for stage: test
# - test_plan.md has required sections
# - every AC-N from requirement.md is covered by at least one test
# - tests/ directory has at least one file
# - test_plan.md's "RED Confirmation" section is non-empty (LLM ran tests)
set -euo pipefail

REQ="artifacts/requirement.md"
PLAN="artifacts/test_plan.md"

for section in "## Stack & Test Command" "## Test Inventory" "## RED Confirmation"; do
  if ! grep -q "^$section" "$PLAN"; then
    echo "missing '$section' in test_plan.md" >&2
    exit 1
  fi
done

if [ -z "$(find tests -type f 2>/dev/null | head -n1)" ]; then
  echo "tests/ has no files" >&2
  exit 1
fi

# Every AC-N referenced in any test inventory line.
acs=$(grep -oE "AC-[0-9]+" "$REQ" | sort -u)
inventory=$(awk '/^## Test Inventory/{flag=1; next} /^## /{flag=0} flag' "$PLAN")
missing=()
for ac in $acs; do
  if ! grep -q "$ac" <<<"$inventory"; then
    missing+=("$ac")
  fi
done
if [ "${#missing[@]}" -gt 0 ]; then
  echo "AC(s) not covered by any test: ${missing[*]}" >&2
  exit 1
fi

# RED confirmation must contain at least one line of output (heuristic: >3 non-empty lines).
red=$(awk '/^## RED Confirmation/{flag=1; next} /^## /{flag=0} flag' "$PLAN" | grep -cE '\S' || true)
if [ "$red" -lt 3 ]; then
  echo "RED Confirmation section looks empty (need actual test output)" >&2
  exit 1
fi

echo "test gate ok"
