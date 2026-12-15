# Roadmap

Each milestone ends with a check that someone else can run. A milestone is done when its check passes on `master`, not when its code is written. Release 1 comes first, because it reads only chain state and needs no event pipeline. Within each release, the riskiest unknown comes first.

| Milestone | Work | Check |
|---|---|---|
| M0 | Prove historic decoding and runtime API calls, including the parent-metadata rule | `cargo test -p bt-chain --offline` decodes the recorded fixtures for every era with no network, and `fixtures/specs.csv` holds the base row and every mainnet spec from 233 |
| M1 | The store, the runner, the checkpoint, `status`, `GET /status`, and the `prices` job live from the head | `bt-indexer status` shows the job live, with lag below 5 for 1 hour, and the same-blocks-twice and crash tests pass |
| M2 | History windows, then `validators`, `epochs`, `baskets`, and `identities` with backfill | `status` shows each job's backfill progress and each job reaching live, and the README records the backfill time per job |
| M3 | The five original routes | The route tests pass, a load test at 200 requests per second keeps p99 below 100 ms, and an overload run answers with 503 |
| M4 | The `/v1` API | Every `/v1` route answers with the conventions of [API](05-api.md#move-every-route-under-v1-planned), and its route tests check each body against `openapi.json`. The five original routes are gone |
| M5 | Ship release 1 | On a clean machine, `docker compose up` with a node URL starts every job, `bt-indexer status` shows their progress, and `/readyz` returns 200 once every job has caught up with the head |
| R2 | Events, positions, then the release 2 analytics | Each release 2 milestone below keeps its own check |

## Release 1

### M0. Prove historic decoding and runtime API calls

The design depends on reading old blocks with the right metadata. Storage and events of a block decode with the metadata of the spec that executed it, and runtime API results with the metadata of the block's own state ([D6](../decisions.md#d6-decode-storage-and-events-with-the-executing-spec-and-runtime-apis-with-the-blocks-own-spec)). With this rule the probes decode 35 of 35 recorded cases across every sampled era, including 8 upgrade blocks decoded with the executing spec's metadata. A spec that lived between two sampled points could still hide a shape change, and `metadata diff` rules that out. No item that release 1 reads changes shape across its 11 specs, 475 to 490. M0 builds the rule into the product.

- Create the workspace with the `bt-domain` and `bt-chain` packages ([D32](../decisions.md#d32-name-the-crates-bt-name)).
- Build `bt-indexer chain specs`, which finds each spec's upgrade block by bisection over `state_getStorageHash(":code")`, and run it with `--from 4920349` to write `fixtures/specs.csv`, the product's one committed spec file. Its first row is the base row, spec 219 at 4,920,349, so `executed_by(4920350)` is 219. Its other rows are the specs that the bisection finds ([D8](../decisions.md#d8-find-the-spec-table-by-bisection-over-code-and-persist-only-the-specs-a-job-window-touches)). `first_block` is each spec's upgrade block.
- Seed the spec table in memory from `fixtures/specs.csv`, and find specs past its last row by bisection. The table is persisted in M1.
- Fetch metadata with `Metadata_metadata_at_version`, at the parent hash for the executing spec and at the block's own hash for the state spec ([D7](../decisions.md#d7-fetch-metadata-with-metadata_metadata_at_version)).
- Decode storage values and runtime API results from raw bytes through `frame-decode`. Implement subxt's `Config` hooks from the in-memory table for events only.
- Read every storage item the five jobs need, at one block in each era.
- Call `SwapRuntimeApi.current_alpha_price_all`, `SwapRuntimeApi.current_alpha_price`, and `BetaBasketRuntimeApi.get_all_validator_baskets` at one block in each era where they exist.
- Decode `StakeAdded` from upgrade block 5,228,683, which spec 252 executed and whose state reports 257. It decodes with 252's metadata and fails with 257's. This is the parent-metadata rule that release 2 needs.
- Build `bt-indexer metadata diff` and `bt-indexer fixture record`. Run `metadata diff` over every spec from 219, which executed block 4,920,350, to the current one, and commit its output as `docs/shape-changes.md`.

Release 1 reads only specs 475 to 490, so its jobs exercise only the fixtures of those specs. M0 keeps the older eras, before 261, before 290, 290, 391, 423, and the 441 to 459 basket shape with `weights`, because release 2 needs them ([D3](../decisions.md#d3-set-the-milestone-scope-by-what-release-1-reads)).

**Check.** `cargo test -p bt-chain --offline`, run with no network (`unshare -rn`), decodes the recorded fixtures for every era. That covers the storage values, the runtime API results, and the upgrade-block events. `fixtures/specs.csv` holds the base row and one row per mainnet spec.

### M1. Run the `prices` job live

- The `bt-store` package, the migrations for `runtime_version`, `checkpoint`, `chain_head`, and `subnet_price`, and `bt-indexer migrate`.
- The spec table persisted in `runtime_version`, one row for each spec, with its metadata once a read has decoded with it ([D44](../decisions.md#d44-learn-a-runtime-upgrade-from-the-head-and-keep-the-one-spec-table-in-the-database), which replaced the rule of [D8](../decisions.md#d8-find-the-spec-table-by-bisection-over-code-and-persist-only-the-specs-a-job-window-touches)). M0's in-memory table becomes its cache, and `bt-ingest` stores each upgrade that `bt-chain` finds.
- The head tracker and the runner, with the writer, the bounded channel, the RPC permits, the timeouts, and graceful shutdown. [Ingestion](03-ingestion.md#run-every-job-on-one-runner) describes them.
- The `prices` job in live mode, started at the head. It has no history window yet.
- `bt-indexer status`.
- The `bt-api` package with `GET /status` only. M3 adds the data routes.
- The `bt-telemetry` package with the progress metrics and the progress log line.

**Check.** `bt-indexer status` shows `prices` live, with lag below 5 for 1 hour. The test that indexes the same blocks twice and the test that crashes in the middle of a batch both pass. The readiness rule still reports `prices` not ready, because its history starts at the head. That is expected until M2 adds the window.

### M2. Backfill the other four jobs

- `History` windows and the start block stored in the checkpoint. The retention policies ship with each hypertable's migration ([D16](../decisions.md#d16-set-the-stores-rules-for-migrations-writes-and-tests)). `prices` gains its 2-day window here.
- The `validators`, `epochs`, `baskets`, and `identities` jobs.
- The first M2 run starts from an empty database. `start_block` never moves once a checkpoint row exists, so `prices` would otherwise keep the head start from M1.
- Backfill settings and the switch to live mode per job.
- The indexer dashboard in `deploy/grafana/`, with the "Progress" row.

**Check.** `bt-indexer status` shows each job's backfill progress, with its block, percent done, rate, and ETA, and then shows each job reaching live. The README records the measured backfill time per job and the machine.

### M3. Serve the five original routes

- The five original routes, the other operational endpoints, the middleware stack, and OpenAPI, added to the `bt-api` package that M1 created.
- Router tests that pin each route's body on seeded rows. [Quality](09-quality.md#pin-each-routes-rules-with-a-router-test) describes them.

**Check.** The route tests pass. A load test with `oha` against the five routes at 200 requests per second keeps p99 below 100 ms on the README's machine, and an overload run answers with 503, not with queued requests. [API](05-api.md#do-not-cache-in-process) says what changes if this test fails.

### M4. Move the API to `/v1`

M4 was a 24-hour shadow run against the reference squid. [D38](../decisions.md#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal) drops compatibility with the squid, so a shadow run closes nothing. M4 is now the `/v1` API of [API](05-api.md#move-every-route-under-v1-planned). Section E of [improvements](../improvements.md) gives the work, from E5 to E9 and A5 and A6.

- The routes of the planned `/v1` table, which replace the five original routes.
- One envelope for every response, with `as_of`, units in the field names, `null` for a missing measurement, the yield object, and one problem type per kind of error.
- Route tests that check each body against its schema in `openapi.json`.

**Check.** The route tests pass, and each checks its body against `openapi.json`. None of the five original routes answers. The load test of M3 passes against the `/v1` routes.

### M5. Ship release 1

M5 starts once M4 is closed. It no longer waits for a shadow run.

The check passed on 2026-12-15, on a fresh clone in a compose project of its own, which stood in for a clean machine ([README](../README.md#measured-first-start)). M5 closes with the `v0.1.0` tag of [plan step 61](../plan/08-ship.md#step-61-chorerelease-tag-v010-with-a-generated-changelog).

- The Docker image and `deploy/compose.yaml`.
- CI with every job in [quality](09-quality.md).
- The dashboards, the alert rules, and a runbook section for each alert.
- A README that opens with `docker compose up` and shows the `bt-indexer status` output, a dashboard screenshot, the architecture diagram, the measured numbers, and the known limits.

**Check.** On a clean machine, `docker compose up` with a node URL starts every job. `bt-indexer status` shows their progress, and `/readyz` returns 200 once every job has caught up with the head.

## Release 2

Release 2 adds events, positions, and the analytics built on them. Each milestone ends with its own check.

### R2.1. Index events

- The `events` job on the runner, decoding each block's events with the parent block's metadata.
- The fact tables `staking_action`, `transfer`, and `basket_flow`.
- Every decoder struct that `docs/shape-changes.md` lists, each with a fixture test.
- `prices` switched to a `full` start.

**Check.** The test that indexes the same blocks twice passes. A backfill of `events` from block 4,920,350, whose events decode with spec 219's metadata, finishes with zero decode errors and zero gaps, and the README records the measured time, the blocks per second, and the machine. Run against a node, `events` follows the finalized head with lag below 5 for one hour.

### R2.2. Positions and reconciliation

- The position folder, `reconcile_request`, `position_settle`, and the reconciler, with the rules in [D13](../decisions.md#d13-correct-positions-from-chain-state-on-a-schedule).
- `subnet`, `subnet_snapshot`, and daily holder counts.

**Check.** Folded positions for 100 sampled coldkeys match `get_stake_info_for_coldkeys` at the head, within the drift since the last settle.

### R2.3. Release 2 analytics and routes

- The candle aggregates.
- The ported `Balancer` and its differential test against `sim_swap`.
- The release 2 routes under `/v1`, described in [API](05-api.md#add-the-release-2-routes-under-v1).

**Check.** The differential test passes for every recorded case. Candles for one subnet over one day match a candle computed by hand from `subnet_price`. A load test with `oha` against `/v1/subnets` at 200 requests per second keeps p99 below 100 ms. The endpoint list in [API](05-api.md#add-the-release-2-routes-under-v1) matches `openapi.json`.

## After release 2

Ordered by value to users of the data:

1. Registration cost and churn.
2. Yuma and Null consensus comparison.
3. Cost basis and PnL per position.
4. Weight-setting cadence and epoch timing.
5. A server-sent events stream of new staking actions per subnet.
6. Indexing unfinalized blocks, with rollback. [Decision D4](../decisions.md#d4-index-finalized-blocks-only) describes what that needs.
