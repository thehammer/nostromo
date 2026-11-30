# Flaky: classify-step fail-safe control test

## Seen
`tests/ci_policy/test_changes_job_classify_step.py`,
`ClassifyStepFailSafeTests.test_control_a_well_behaved_classifier_printing_both_false_skips_both_groups`
failed once in the "Python tooling tests" check on PR #596. It got
`('true','true')` where `('false','false')` was expected. The step printed
"Swift jobs needed: true / Rust and Python jobs needed: true" for `docs/a.md`.

## Same commit elsewhere
A re-run of the same commit passed with no change.

## Why it matters
"Run both" is the step's fail-safe answer, so something in the fake-classifier
path failed intermittently and the step fell back to it. Not investigated.

## Suggested next step
Reproduce in a loop (run the test a few hundred times, alone and under load).
Capture the step's stderr on a failure to see which path triggered the
fail-safe. Then harden the fake-classifier setup, or quarantine the test with a
note here until it is fixed.
