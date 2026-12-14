# Security policy

## Report a vulnerability

Report a vulnerability in private, through GitHub's private vulnerability reporting. Open the repository's **Security** tab and select **Report a vulnerability**. Do not open a public issue or pull request for it.

The repository owner must turn this feature on, under **Settings**, **Code security**, **Private vulnerability reporting**. Until it is on, the button does not appear. In that case, open an issue that asks for a private channel, and put no detail of the vulnerability in it.

Include:

- The commit or release you tested.
- The steps that show the problem, and what they let an attacker do.
- Any configuration that the steps need, with every secret removed.

## What is in scope

- The `bt-indexer` binary and the crates in `crates/`.
- `deploy/`, `scripts/` and `config/default.toml`, as the repository ships them.

The node, PostgreSQL, TimescaleDB, Prometheus and Grafana are other projects. Report a flaw in one of them to that project. A dependency with a RustSec advisory fails the `deny` job in CI, so an advisory alone needs no report.

## Supported versions

Only the newest commit of `master` receives fixes. No release is supported yet.
