#!/usr/bin/env bash
# Gate for stage: spec
# - structural sections present
# - every AC-N in requirement.md appears in spec.md's AC Coverage Map
set -euo pipefail

REQ="artifacts/requirement.md"
SPEC="artifacts/spec.md"

for section in "## Data Model" "## Interface" "## AC Coverage Map"; do
  if ! grep -q "^$section" "$SPEC"; then
    echo "missing '$section' in spec.md" >&2
    exit 1
  fi
done

# Pull the AC ids from requirement.md ("- AC-1:", "- AC-12:", ...)
acs=$(grep -oE "AC-[0-9]+" "$REQ" | sort -u)
if [ -z "$acs" ]; then
  echo "no AC-N found in requirement.md (upstream defect)" >&2
  exit 1
fi

# Coverage map section: between "## AC Coverage Map" and the next "## " header (or EOF).
coverage=$(awk '/^## AC Coverage Map/{flag=1; next} /^## /{flag=0} flag' "$SPEC")

missing=()
for ac in $acs; do
  if ! grep -q "$ac" <<<"$coverage"; then
    missing+=("$ac")
  fi
done

if [ "${#missing[@]}" -gt 0 ]; then
  echo "AC(s) not covered in spec.md: ${missing[*]}" >&2
  exit 1
fi

echo "spec gate ok"
