# fleetd

Agent fleet manager in Rust. Read `docs/plan.md` and `docs/decisions/` before making design changes; record new decisions as new numbered files in `docs/decisions/`.

## Performance rule (non-negotiable)

- Benchmarks in CI are required and budgets are hard (see `docs/decisions/0014-performance-gate.md`).
- If a change regresses any benchmark: **stop, show the before/after numbers, and ask the user for approval.**
- Never edit `bench/baselines.toml` to accept a regression, never add a `Perf-Approved:` trailer, and never write `docs/perf-log.md` entries on your own. Only the user approves regressions.
- Before finishing any change, run `fleet-perf run --suite wall` and `fleet-perf compare` (see `bench/README.md`); if anything regresses, stop and ask the user.
- **Perf switch (ADR 0041):** while the repository variable `PERF_CI` is `off` (`gh variable get PERF_CI`), skip the wall and instr suites, locally and in CI: run tests, clippy and format only, and say "perf not measured (PERF_CI off)" in the PR. The baseline rules above still apply, and only the user sets or clears `PERF_CI`.
- This Mac is also the self-hosted `perf-wall` runner: do not run the wall suite locally while a `perf-wall` CI job is running (check `gh run list --workflow ci.yml --status in_progress`). Wall numbers from a local run are advisory; CI is authoritative.

## GUI screenshots

To see or screenshot the GUI, run `scripts/gui-shot.sh` (see `.claude/skills/gui-screenshot/SKILL.md`, ADR 0193); never `screencapture`. Screenshots stay outside the repo.
