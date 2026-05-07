Run one iteration of the review-fix loop. Spawn the review subagent first to
produce artifacts/review.md, then spawn the fix subagent to consume it and
write artifacts/fix_log.md. The harness will commit the result; the
pre-commit hook runs build/test/lint. The orchestrator will loop this stage
a fixed number of iterations regardless of verdict.
