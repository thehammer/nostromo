# Client diagnostics fixtures

Schema and decisions: [`docs/client-diagnostics.md`](../../../docs/client-diagnostics.md).

Written by the Swift types (`ClientDiagSnapshot`, `ClientDiagnosticsReport` in NostromoKit) and decoded by the
Rust daemon (CD1). Compact JSON, sorted keys, integers only, no trailing newline.

- `snapshot-v1.json`: every field set, MetricKit present (one MetricKit field `null`).
- `snapshot-v1-minimal.json`: no keystrokes, `metrickit: null`, empty `renders`.
- `client-diagnostics-report.json`: the `client_diagnostics_report` frame wrapping the full snapshot (`seq` 7).

`DiagSnapshotGoldenTests` compares the Swift encoding to these files byte for byte. To regenerate after a
deliberate schema change, set `DIAG_WRITE_FIXTURES=1` and run that test class
(`make ci-remote ONLY=kit` does not write files; run the class from Xcode or `swift test --filter
DiagSnapshotGoldenTests` on a machine where that is allowed), then commit the changed files.
