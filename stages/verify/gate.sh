#!/usr/bin/env bash
# Gate for stage: verify
# - all four sections present
# - each "Status:" line is PASS or SKIP (FAIL anywhere = gate fail)
set -euo pipefail

REPORT="artifacts/verify_report.md"

for section in "## Build" "## Tests" "## Lint" "## Type Check" "## Summary"; do
  if ! grep -q "^$section" "$REPORT"; then
    echo "missing '$section' in verify_report.md" >&2
    exit 1
  fi
done

# Extract every "**Status: ...**" line and ensure none are FAIL.
# Allowed: PASS, SKIP (case-insensitive).
# bash 3.2 compatible (no `mapfile`): macOS ships /bin/bash@3.2.
statuses=()
while IFS= read -r line; do
  statuses+=("$line")
done < <(grep -oE '\*\*Status: (PASS|FAIL|SKIP)\*\*' "$REPORT" || true)

count=${#statuses[@]}
if [ "$count" -lt 4 ]; then
  echo "expected at least 4 Status lines (Build/Tests/Lint/Type Check), found $count" >&2
  exit 1
fi

for s in "${statuses[@]}"; do
  if [[ "$s" == *FAIL* ]]; then
    echo "verify report contains FAIL: $s" >&2
    exit 1
  fi
done

echo "verify gate ok"
