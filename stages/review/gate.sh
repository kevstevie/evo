#!/usr/bin/env bash
# Gate for stage: review
# - all sections present
# - Verdict line is one of: APPROVE, APPROVE_WITH_NITS, REQUEST_CHANGES
# - REQUEST_CHANGES → fail (the policy will then escalate to human)
# - every AC-N from requirement.md appears in AC Coverage Audit
set -euo pipefail

REQ="artifacts/requirement.md"
REVIEW="artifacts/review.md"

for section in "## Verdict" "## AC Coverage Audit" "## Security" "## Quality" "## Recommendations"; do
  if ! grep -q "^$section" "$REVIEW"; then
    echo "missing '$section' in review.md" >&2
    exit 1
  fi
done

verdict=$(grep -oE '\*\*(APPROVE|APPROVE_WITH_NITS|REQUEST_CHANGES)\*\*' "$REVIEW" | head -n1 | tr -d '*')

if [ -z "$verdict" ]; then
  echo "no valid Verdict line found (expected **APPROVE** | **APPROVE_WITH_NITS** | **REQUEST_CHANGES**)" >&2
  exit 1
fi

if [ "$verdict" = "REQUEST_CHANGES" ]; then
  echo "review verdict is REQUEST_CHANGES — escalating per policy" >&2
  exit 1
fi

# Every AC-N covered?
acs=$(grep -oE "AC-[0-9]+" "$REQ" | sort -u)
audit=$(awk '/^## AC Coverage Audit/{flag=1; next} /^## /{flag=0} flag' "$REVIEW")
missing=()
for ac in $acs; do
  if ! grep -q "$ac" <<<"$audit"; then
    missing+=("$ac")
  fi
done
if [ "${#missing[@]}" -gt 0 ]; then
  echo "AC(s) not audited in review: ${missing[*]}" >&2
  exit 1
fi

echo "review gate ok (verdict=$verdict)"
