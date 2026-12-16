# Stage 9 prompt: plan release 2's first milestone

This is the prompt for the next piece of work, and the state that stage 8 left behind. Paste the section "Prompt" into a new session on any machine. The section "State after stage 8" carries the facts from the stage 8 session that the repository does not record elsewhere.

## Prompt

Use poteto stack to plan R2.1, the first milestone of release 2, and answer the three questions that [the release 2 outline](../release-2-outline.md#answer-three-questions-before-the-first-full-history-job) says come before the first full-history job. Work on a branch `stage-09` from `master`. Read [the state after stage 8](#state-after-stage-8) first.

### The work

1. **Measure the price era.** Against the node, time the per-subnet price calls of specs 290 to 390 at a few blocks across the era, at the permits and rate cap that `config/default.toml` sets. Report the calls per second, the blocks per second, and the projected backfill time, and say what limits the number. Keep the raw timings in a scratch directory, not in the repository.
2. **Decide the prices for specs 290 to 390.** Per-subnet runtime API, or the `Swap.AlphaSqrtPrice` math, with the measurement as evidence. Record it as the next decisions entry in `docs/decisions.md` (the last one is D93).
3. **Check values translated in place.** For every storage item and event that R2.1 reads, check each upgrade block that changes its type, and record whether a migration rewrote a value in place. Use the `chain-specs` probe as the worked reference. Record the result as a decisions entry, or as a section of `docs/shape-changes.md` if no value was rewritten.
4. **Decide `stake_at_epoch` before spec 261.** A nullable column or no row. Record it as a decisions entry.
5. **Write the step plan.** `docs/plan/09-events.md`, steps 62 onward, in the format of stages 1 to 8: a commit title per step, then **Goal**, **Files**, **Brief for the agent**, **Who writes what**, **Concepts**, and **Check**, ending with a "Stop here" section. Cover every item of R2.1 in [the roadmap](../../design/10-roadmap.md#r21-index-events) and the outline. Each step ends with a command and its expected output. Order the riskiest unknown first. Then run `docs/plan/gen-tables.py` to refresh `learning-map.md`, and add stage 9 to the tables of `docs/plan/README.md` and the outline.

Commit as you go, one commit per unit above, with a conventional commit title, like a human engineer would. A fix that a check forces is its own commit. Plan R2.2 and R2.3 only as far as the outline already does. Implement nothing in `crates/`.

### Rules

- **No AI attribution anywhere.** No `Co-Authored-By`, no "Generated with" line, in commits, the PR, comments or docs. This overrides any default attribution setting.
- **Node URL.** Read it from the environment as `$BT_CHAIN__URLS`. Never write its value into a commit, a doc, a log you commit, or the PR. Do not open or print `.env`.
- **Live stack: do not touch.** The compose project `bt-indexer` and its volumes (`bt-indexer_db-data`, `bt-indexer_prometheus-data`, `bt-indexer_grafana-data`) hold the live database. Never start, migrate or remove it unless I say so. Run any compose check under another project name, with other host ports and an env file in your scratch directory, outside the repository.
- **No literal passwords** in a commit, not even a throwaway one. Generate them when a check runs (`openssl rand -hex 24`), as `scripts/smoke.sh` does.
- **Private sources.** tao-data-api and bittensor-squid are private, and this repository is public. Copy nothing from them.
- **Numbers.** Every number you write is measured in this run, or already in the repository with its machine named. Invent nothing. If a number cannot be produced, leave a visible gap and tell me.
- **Standing checks before every commit:** `cargo fmt --all --check`, `SQLX_OFFLINE=true cargo clippy --workspace --all-targets -- -D warnings`, `SQLX_OFFLINE=true cargo test --workspace`, and `scripts/check-runbook.sh`. Refresh `.sqlx` when a query changes.
- **Decision trail.** Keep it at `.audit/stage-09.tsv`, local and uncommitted.
- **Delegates.** Run each check yourself and read every delegate's diff yourself.
- **Pushing.** Push over SSH: `git push git@github.com:UrbanWill/rust-bittensor-indexer.git stage-09:stage-09`. Never force-push, rewrite history, or push to `master` without asking me first.
- **Disk.** Stop and tell me if free space falls below 20 GiB. When you finish, remove the containers, volumes, images, scratch clones and build cache you made.

When the units are done, open one PR against `master`.

### After the PR is open

1. Use poteto stack to review the PR: run `/unslop` and `/technical-writing` on every changed document, `/deslop` and `/no-comments` on any changed code, then the thermos review (both thermo-nuclear reviewers) on the full diff against `master`.
2. Judge each finding yourself. Fix every confirmed one. Dismiss the rest with a concrete reason.
3. Give each fix its own commit with a human commit message, and run the standing checks again.
4. Push the fixes to the same PR as new commits. Do not open a second PR and do not force-push.
5. Update the PR description if a fix changes what it says, and wait until CI is green on the new head.

### Final report

Each unit's result with its real output, what passed and what did not, each decisions entry with its choice and evidence, each review finding with whether you fixed or dismissed it and why, and every decision you made for me.

## State after stage 8

Recorded on 2026-12-15, when [PR #18](https://github.com/UrbanWill/rust-bittensor-indexer/pull/18) merged into `master` as `1667e91`.

### Release 1 is merged and not yet tagged

- Steps 56 to 60 are done. Step 61's files are merged: `cliff.toml`, `CHANGELOG.md`, and `.github/workflows/release.yml`. No `v0.1.0` tag, release or image exists yet.
- **Tag `1667e91`**, the merge of PR #18, not a later commit of `master`. Its `CHANGELOG.md` has the `## 0.1.0 - ` section that the release workflow requires, and it lacks only one line, the commit that regenerated it. A tag on a later commit would put this prompt's commits in the 0.1.0 notes. The workflow writes the release notes with `git cliff --current`, so the notes are complete either way. Follow "Cut a release" in `docs/operations.md`.
- After the first release, check that the ghcr package `rust-bittensor-indexer` is public. GitHub can create it private.
- `git cliff` skips 9 old commits whose titles do not parse as conventional commits. This is expected.

### The live stack

- The compose project `bt-indexer` is stopped, and its database is at migration 0006. It predates the two database roles.
- To bring it up to date, follow "Update a stack from before the two roles" and then "Move `ingest` and `serve` from the host into the stack" in `docs/operations.md`. The first was rehearsed on a scratch copy at 0006 in stage 8 and worked.

### Measured in stage 8

- **First start (M5).** A fresh clone in its own compose project reached `/readyz` 200 in 50 min 38 s. `docker compose up` returned in 2 min 52 s. Starts: `prices`, `epochs` and `baskets` at `window:6h`, `validators` and `identities` at `head`. The README's "Measured first start" has the details.
- **The node limits the rate.** At 20 requests a second about half came back for a retry, and `prices` read 0.4 to 1.5 blocks a second. Expect the same when you measure the price era, and report what limited each number.
- **Load test.** With the response cache on (the default), every route passes at 200 requests a second with p99 near 4 ms. With the cache off, the three stake routes miss p99 below 100 ms (133 to 217 ms) and shed up to 29% of their requests. No load test has run on an indexed database. The README lists this as a known limit.
- **Image.** 161 MB, distroless, `nonroot`, no shell. A first build took 229 s, and a one-file change 73 s.
- **Coverage.** About 91% of regions and 94% of lines locally.

### Open work that stage 8 left

- `docs/improvements.md` lists two new items from the stage 8 review: the five Progress panels of the dashboard are near-identical copies, and alert rules are read line by line in two places (`scripts/check-runbook.sh` and `crates/indexer/src/observability_test.rs`).
- `docs/plan/gen-tables.py` drops the "History" note at the top of `learning-map.md` when it regenerates the file. Put the note back, or fix the generator in its own commit.
- GitGuardian flagged literal passwords in PR #8. Mark those incidents as resolved in the GitGuardian dashboard. No commit since holds a literal password.

### Stage 8 choices to keep

- `scripts/smoke.sh` builds its image as `bt-indexer-smoke` and removes only that image. Never use `docker compose down --rmi all` on this machine: it deletes images that the live stack shares.
- `deploy/compose.yaml` takes the image from `${BT_IMAGE:-bt-indexer}`, and the README builds it with `BT_GIT_COMMIT=$(git rev-parse --short=12 HEAD)`, so that `ETag`s change with the commit ([D89](../../decisions.md#d89-hash-the-build-commit-into-every-etag)).
- Prometheus scrapes only the compose services ([D93](../../decisions.md#d93-run-the-indexer-in-compose-and-scrape-it-there)). A host-run `ingest` or `serve` is not scraped.
- CI checks that the Rust version in `Dockerfile` and `Cargo.toml` matches `rust-toolchain.toml`. Bump all three together.
- The stage 8 decision trail stays on the machine that ran it, in `.audit/stage-08.tsv`. Its rows are summarized in PR #18's description.
