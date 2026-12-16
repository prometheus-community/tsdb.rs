# Contributing to tsdb.rs

Contributions are welcome. This repository incubates an experimental Rust crate (`prometheus-tsdb`) for reading and writing Prometheus TSDB data under the [Prometheus Code of Conduct](./CODE_OF_CONDUCT.md).

## Core rules

### Human understanding and AI accountability

- All code must be reviewed and understood by a human before opening a PR. No vibe coding.
- AI tools are welcome and expected, but human understanding has to stay. Humans are accountable for every line they submit.
- Slop PRs that dump unreviewed generated code waste maintainer time and cause loss of trust. They will be closed.
- Every bot or coding agent opening or updating a change must have a named human accountable for that change.

### Minimize dependencies

- Rust compilation is slow and dependency hell is real. Prefer rewriting small, focused code directly over adding a new crate dependency for a small functionality.
- Keep the core crate lean on dependencies so it acts as a reusable foundation. Many dependencies slow us down, given the low auditability and high maintenance cost every dependency carries. In this AI era we want to provide trust that our code can move fast and be dependable.
- Any new third-party dependency must be justified in the PR description.

### Optional integrations

- Keep the core `prometheus-tsdb` crate focused and lightweight.
- Heavier optional integrations (such as future Apache DataFusion pluggability) should live behind opt-in features or separate crates so core users do not pay their compile-time or dependency cost.

## Becoming a maintainer

If you want to help maintain this project, you are welcome.

We expect 1 to 2 months of active contributions (code, reviews, tests, or design discussions) to build trust. After that, an existing maintainer can propose you to join the team, following [Prometheus Community Roles](https://github.com/prometheus/governance/blob/main/ROLES.md) and [GOVERNANCE.md](https://github.com/prometheus/governance/blob/main/GOVERNANCE.md).

## Pull request checklist

- Sign off every commit with `git commit -s` for the Developer Certificate of Origin (DCO).
- Use `<area>: <summary>` for PR titles, for example `tsdb: add block reader skeleton`.
- Link the GitHub issue or proposal the PR addresses.
- Run the local checks before pushing (see [README.md](./README.md#development-and-testing) for `mise` setup):

```sh
mise run ci
```

- For hot-path or performance changes, include raw `benchstat` output comparing before and after commits using [`benchfmt.rs`](https://github.com/bwplotka/benchfmt.rs). See [AGENTS.md](./AGENTS.md) for details.
