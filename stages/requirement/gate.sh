#!/usr/bin/env bash
# Gate for stage: requirement
# - artifact existence is already checked by the harness
# - here we verify structural minimums (sections + ≥1 US + ≥1 AC)
set -euo pipefail

FILE="artifacts/requirement.md"

if ! grep -q "^## User Stories" "$FILE"; then
  echo "missing '## User Stories' section" >&2
  exit 1
fi
if ! grep -q "^## Acceptance Criteria" "$FILE"; then
  echo "missing '## Acceptance Criteria' section" >&2
  exit 1
fi
if ! grep -qE "^- US-[0-9]+:" "$FILE"; then
  echo "no User Story entries (expected '- US-N:' lines)" >&2
  exit 1
fi
if ! grep -qE "^- AC-[0-9]+:" "$FILE"; then
  echo "no Acceptance Criteria entries (expected '- AC-N:' lines)" >&2
  exit 1
fi

echo "requirement gate ok"
