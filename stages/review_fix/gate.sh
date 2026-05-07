#!/usr/bin/env bash
# Gate for stage: review_fix
# 1. review.md exists with required sections, valid verdict, every AC audited
# 2. fix_log.md exists with required sections
# 3. If files were changed by the fix subagent: stage + commit. The
#    pre-commit hook (build/test/lint) runs; rejection fails the gate and
#    the stage retries. If no changes were staged the gate passes without a
#    commit (review verdict was APPROVE with no findings).
set -euo pipefail

REQ="artifacts/requirement.md"
REVIEW="artifacts/review.md"
LOG="artifacts/fix_log.md"

# --- review.md structural check ---
for section in "## Verdict" "## AC Coverage Audit" "## Security" "## Quality" "## Recommendations"; do
  if ! grep -q "^$section" "$REVIEW"; then
    echo "missing '$section' in review.md" >&2
    exit 1
  fi
done

verdict=$(grep -oE '\*\*(APPROVE|APPROVE_WITH_NITS|REQUEST_CHANGES)\*\*' "$REVIEW" | head -n1 | tr -d '*')
if [ -z "$verdict" ]; then
  echo "no valid Verdict line found in review.md (expected **APPROVE** | **APPROVE_WITH_NITS** | **REQUEST_CHANGES**)" >&2
  exit 1
fi

# Every AC-N from requirement.md must appear in AC Coverage Audit.
acs=$(grep -oE "AC-[0-9]+" "$REQ" | sort -u)
audit=$(awk '/^## AC Coverage Audit/{flag=1; next} /^## /{flag=0} flag' "$REVIEW")
missing=()
for ac in $acs; do
  if ! grep -q "$ac" <<<"$audit"; then
    missing+=("$ac")
  fi
done
if [ "${#missing[@]}" -gt 0 ]; then
  echo "AC(s) not audited in review.md: ${missing[*]}" >&2
  exit 1
fi

# --- fix_log.md structural check ---
for section in "## Findings Addressed" "## Files Changed" "## Findings Deferred" "## Commit Subject"; do
  if ! grep -q "^$section" "$LOG"; then
    echo "missing '$section' in fix_log.md" >&2
    exit 1
  fi
done

# Empty subject = "no changes this iteration" (APPROVE-with-no-findings path).
SUBJECT=$(awk '/^## Commit Subject/{flag=1; next} /^## /{flag=0} flag' "$LOG" \
  | sed -E 's/^[[:space:]]+|[[:space:]]+$//g' \
  | grep -m1 -E '\S' \
  || true)

git add -A
if git diff --cached --quiet; then
  if [ -n "${SUBJECT:-}" ]; then
    echo "warning: '## Commit Subject' is set but no files changed; skipping commit" >&2
  fi
  echo "review_fix gate ok (verdict=$verdict, no changes — review had no findings to patch)"
  exit 0
fi

if [ -z "${SUBJECT:-}" ]; then
  echo "files changed but '## Commit Subject' is empty in $LOG" >&2
  exit 1
fi

if ! git commit -m "evo: review_fix: $SUBJECT"; then
  echo "commit rejected — pre-commit hook failed (build/test/lint not green)" >&2
  exit 1
fi

echo "review_fix gate ok (verdict=$verdict, committed)"
