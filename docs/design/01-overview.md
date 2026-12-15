# Overview

The indexer reads the Bittensor chain (subtensor) and stores chain state in PostgreSQL. Release 1 serves the current state of subnets and validators, with the yield of each stake, over an HTTP API. Release 2 adds the event pipeline, positions, and the analytics built on them. Grafana dashboards and `bt-indexer status` show the progress and health of every job.

## Goals

- **Correct numbers from the chain.** Every value we serve is defined from chain data in [analytics](08-analytics.md), and matches what the chain says at the block it was read from.
- **One consistent API.** Every data route moves under one `/v1` prefix, with one response envelope, units in field names, and `null` for a missing measurement ([API](05-api.md#the-data-routes)). The routes are under `/v1`, every list has the envelope, and the name of every amount ends in its unit.
- **Progress you can see.** An operator can see in one command which block every backfill is on, and which block live mode is on. The same numbers appear in `GET /status`, in the metrics, on the dashboard, and in the logs.
- **Restart at any point without damage.** A crash, a deploy, or a lost node connection leaves the database in a state the next run continues from. Every job commits its rows and its checkpoint in one transaction.
- **Every runtime version a job reads.** A job decodes a block's storage and events with the metadata of the runtime that executed the block, and a runtime API result with the metadata of the block's own state ([D6](../decisions.md#d6-decode-storage-and-events-with-the-executing-spec-and-runtime-apis-with-the-blocks-own-spec)). In release 1 the longest window is 31 days. At the head measured on 2026-11-12 it starts at block 9,260,462, so release 1 reads specs 475 to 490 only ([D3](../decisions.md#d3-set-the-milestone-scope-by-what-release-1-reads)). In release 2 the `prices` and `events` jobs reach back to block 4,920,350.

## Non-goals

- **Compatibility with the reference squid or with tao-data-api.** The first design made the squid's paths, shapes, and values a requirement, for tao-data-api as the one client. [D38](../decisions.md#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal) drops that goal.
- **GraphQL.** The API is HTTP with JSON, described by OpenAPI, in both releases.
- **A block explorer.** We store no extrinsics, no balances, and no accounts.
- **Blocks before dTAO.** Nothing starts before block 4,920,350, where dTAO started. That block is the upgrade block to spec 233. Its state holds spec 233, but spec 219 executed it, so its events need 219's metadata.
- **Writing to the chain.** The indexer reads only. It holds no keys.
- **Unfinalized blocks.** We index finalized blocks only. Decision [D4](../decisions.md#d4-index-finalized-blocks-only) explains why.

## Scope of release 1

Release 1 serves six data routes under `/v1`, plus the operational endpoints. It decodes no events. Five jobs read chain state and write it.

| Job | Schedule | History it keeps | Writes | Feeds |
|---|---|---|---|---|
| `prices` | every block | 2 days | `subnet_price` | `GET /v1/subnets` |
| `validators` | blocks where `n % 100 == 0` | latest only | `validator`, `validator_subnet` | `GET /v1/validators` and both stake routes |
| `epochs` | every block | 31 days | `subnet_epoch`, `epoch_dividend`, `subnet`, `stake_yield`, `yield_span` | the APYs in both stake routes, and the registration that bounds every read of a netuid |
| `baskets` | blocks where `n % 500 == 0`, from spec 441 | 31 days | `basket_snapshot` | the root APR in both stake routes |
| `identities` | blocks where `n % 100 == 0` | latest only | `subnet_identity` | `GET /v1/subnets` |

[Ingestion](03-ingestion.md#run-every-job-on-one-runner) lists what each job reads, and [storage](04-storage.md) gives each table. Release 1 leaves out everything that no release 1 route reads. That covers transfers, staking actions, positions, holder counts, candles, and validator history.

## Scope of release 2

Release 2 adds the event pipeline and the data built on it.

- An `events` job on the same runner. It decodes the events of each block with the metadata of the parent block.
- The position folder and the reconciler, which build current positions from staking events and correct them from chain state.
- Staking actions, transfers, basket flows, subnet snapshots, holder counts, and OHLCV candles.
- More routes under `/v1`, described in [API](05-api.md#add-the-release-2-routes-under-v1).
- `prices` keeps full history from spec 233, so candles cover all of dTAO.

The [roadmap](10-roadmap.md) orders the work.

## Tech stack

| Concern | Choice | Notes |
|---|---|---|
| Language | Rust, stable, edition 2024 | `rust-toolchain.toml` pins the version |
| Async runtime | `tokio` | Multi-threaded runtime |
| Chain client | `subxt` 0.50 | Makes the RPC calls, and in release 2 decodes events through a `Config` hook that answers the executing spec. See [chain data](02-chain-data.md#give-subxt-the-spec-and-metadata) |
| SCALE decoding | `frame-decode` and `scale-decode` with `#[derive(DecodeAsType)]` | `frame-decode` decodes raw storage bytes and runtime API results against a `subxt::Metadata` we pick, because one subxt hook cannot serve both metadata rules. `DecodeAsType` decodes values and event fields into our own structs |
| Fixed-point numbers | `fixed` | `U64F64`, `I96F32`, and `I64F64` from their raw bits |
| Database | PostgreSQL 17 with the TimescaleDB extension | One database. See [storage](04-storage.md) |
| Database access | `sqlx` with compile-time checked queries and the `bigdecimal` feature | `.sqlx/` offline data is committed, so CI builds without a database. `bigdecimal` maps the `NUMERIC(39,0)` columns |
| HTTP server | `axum` 0.8 on `tower` and `tower-http` | See [API](05-api.md) |
| OpenAPI | `utoipa`, `utoipa-axum`, and `utoipa-swagger-ui` | The specification is generated from the handler types |
| Errors | `thiserror` in library crates, `anyhow` in the binary only | See [error handling](06-error-handling.md) |
| Traces and logs | `tracing`, `tracing-subscriber`, and optionally `tracing-opentelemetry` | JSON logs in production, readable logs in development |
| Metrics | `metrics` and `metrics-exporter-prometheus` | Prometheus scrapes `/metrics` |
| Dashboards | Grafana | Dashboards are JSON files in `deploy/grafana/` |
| Command line | `clap` with derive | One binary with subcommands |
| Configuration | `figment` | Defaults, then a TOML file, then environment variables |
| Shutdown | `tokio-util` `CancellationToken` and `tokio::task::JoinSet` | One token stops every task |
| Tests | `cargo test`, `proptest`, `insta`, `testcontainers`, and `criterion` | See [quality](09-quality.md). CI also lints `openapi.json` with the Redocly CLI that `tools/openapi/` pins |

Release 1 has no rate limiter. [API](05-api.md#shed-load-instead-of-queueing) explains what the API does instead ([D25](../decisions.md#d25-shed-load-on-the-compat-routes-and-do-not-rate-limit-or-cache-in-process)), and finding E7 of [improvements](../improvements.md) revisits it. The API keeps the encoded bodies of its answers in the process, with no cache server beside it ([D50](../decisions.md#d50-tag-each-answer-with-the-commits-it-was-computed-from-and-keep-its-encoded-bodies)).

`Cargo.lock` is committed, and CI builds with `--locked`, so every build uses the versions it records. `Cargo.toml` pins 14 of its dependencies to an exact version with `=`, and gives the others a minimum. Among the pinned ones, `axum`, `tower`, `tower-http`, `utoipa`, `utoipa-axum` and `utoipa-swagger-ui` release in step, so upgrade them together. `deny.toml` holds the dependency policy that `cargo deny check` enforces in CI ([D84](../decisions.md#d84-build-the-release-for-a-long-running-service-and-check-every-dependency-in-ci)).

### Why we do not depend on subtensor crates

The subtensor repository has the real types, but its crates are a poor dependency for an indexer.

- Even `subtensor-runtime-common` depends on `frame-support`, `sp-runtime`, and `sp-io`.
- Every crate pins a fork of the Polkadot SDK (`RaoFoundation/polkadot-sdk` at a fixed revision) with `[patch]` overrides. The node's lock file has about 1,650 packages.
- The crates describe one runtime version, the current one. They cannot decode a block from spec 233.

We copy the few types we need instead. [Chain data](02-chain-data.md) lists them. The subtensor code is Apache-2.0. Each copied file keeps the license notice and names the source path.

We also rejected `bittensor-rs` from crates.io. It generates bindings from the latest metadata only, so it cannot decode old blocks either. `sdk/bittensor-core` in the subtensor repository decodes dynamically into JSON-like values shaped for the Python SDK. It is not published, and its default features pull in OpenSSL and timelock cryptography.

## Workspace layout

```
crates/
    domain/       Newtypes, domain types, the types several crates name, and pure math: prices, APY, root APR, progress. No I/O, no async.
    chain/        subxt client, metadata cache, and decoders from SCALE to domain types.
    ingest/       The runner, the head tracker, and one module per job. Release 2 adds the position folder and the reconciler.
    store/        sqlx repositories, batch writers, migrations, and every query the API runs.
    api/          Axum router. v1/ holds the data routes, and ops/ the operational endpoints.
    telemetry/    Tracing subscriber and metrics exporter setup.
    indexer/      The bt-indexer binary. It wires the other crates together.
    test-support/ Test helpers that the other crates' tests share. A dev-dependency only.
tools/
    openapi/      The pinned Redocly CLI that lints openapi.json in CI.
deploy/
    compose.yaml  The full stack: the database, migrate, ingest, api, postgres-exporter, Prometheus, and Grafana.
    roles.sql     The one-time setup of the writer and reader roles.
    initdb/       Runs roles.sql on the first start of the compose database.
    grafana/      Provisioned data sources and dashboards.
    prometheus/   Scrape configuration, alert rules, and their promtool tests.
    postgres-exporter/  The custom queries of the hypertable size and compression panels.
fixtures/
    state/        Recorded storage values and runtime API results, one <case>.json per test case.
    metadata/     <spec>.scale, one file per spec that a test uses.
    blocks/       Release 2. Recorded blocks with their events.
docs/
```

Each directory under `crates/` is one package named `bt-<name>`: `bt-domain`, `bt-chain`, `bt-ingest`, `bt-store`, `bt-api`, `bt-telemetry`, `bt-indexer`, and `bt-test-support`. `bt-indexer` is the only binary, and the others are libraries. `bt-test-support` is only a dev-dependency. Every command names the package, as in `cargo test -p bt-chain` ([D32](../decisions.md#d32-name-the-crates-bt-name)).

The fixture layout is the one in [quality](09-quality.md#test-the-decoders-against-recorded-blocks). Each state fixture is named for its test case, as in `fixtures/state/prices_head.json`, and holds its block number inside. Metadata files are committed only for the specs a test uses, and a validator snapshot is committed as a trimmed subset ([D34](../decisions.md#d34-keep-one-fixture-per-test-case-and-record-it-by-running-the-jobs-own-read)). Release 1 tests exercise the fixtures of specs 475 to 490. The older era fixtures exist for release 2.

The analytics queries live in `store`, so the compile-time checks of `sqlx` cover them. The analytics math lives in `domain`, so a test can call it without a database.

The dependency direction is fixed. `domain` depends on nothing in the workspace. `chain` and `store` depend on `domain`. `ingest` depends on `chain` and `store`. `api` depends on `store` and `domain`, never on `chain`, so the API keeps working when the node is down. `chain` may not depend on `store`, so when it finds a new spec it returns a `#[must_use] NewRuntime`, and `ingest` stores it in the `runtime_version` table ([D8](../decisions.md#d8-find-the-spec-table-by-bisection-over-code-and-persist-only-the-specs-a-job-window-touches)).

A type that two crates name lives in `domain`, so the direction above holds. These are `Head`, `StoredRuntime`, `Timestamp`, `BlockState`, and each job's rows struct ([D33](../decisions.md#d33-put-the-types-that-several-crates-name-in-bt-domain)).

### Subcommands

| Subcommand | What it does |
|---|---|
| `bt-indexer ingest` | Runs the head tracker and every job on the runner |
| `bt-indexer serve` | Runs the API |
| `bt-indexer migrate` | Applies the database migrations |
| `bt-indexer checkpoint` | `show` prints every job's checkpoint. `reset` and `set` change where a job goes on from, and refuse while `ingest` runs |
| `bt-indexer openapi` | Prints the OpenAPI document of the API |
| `bt-indexer status` | Prints one line per job from the `checkpoint` and `chain_head` tables. Works while the API is down. `--watch` refreshes every 2 seconds |
| `bt-indexer chain specs` | Finds each spec's upgrade block by bisection and writes `fixtures/specs.csv` ([D8](../decisions.md#d8-find-the-spec-table-by-bisection-over-code-and-persist-only-the-specs-a-job-window-touches)) |
| `bt-indexer metadata diff` | Compares the metadata of every spec and lists the storage items, runtime APIs, and events whose shape changed |
| `bt-indexer fixture record` | Runs one job's read at one block against a node through a recording source, and writes the requests and answers into `fixtures/` for offline tests ([D34](../decisions.md#d34-keep-one-fixture-per-test-case-and-record-it-by-running-the-jobs-own-read)) |

`ingest` and `serve` are two processes, so each restarts on its own. `chain`, `metadata` and `fixture` are for development.

## Architecture

```mermaid
flowchart LR
    node[(Subtensor<br/>archive node)]

    subgraph ingest[bt-indexer ingest]
        direction TB
        heads[Head tracker] --> runner
        subgraph runner[Runner]
            direction TB
            prices[prices]
            validators[validators]
            epochs[epochs]
            baskets[baskets]
            identities[identities]
            events[events<br/>release 2]
        end
        events -.-> folder[Position folder<br/>release 2]
        recon[Reconciler<br/>release 2]
    end

    subgraph pg[PostgreSQL + TimescaleDB]
        progress[(checkpoint,<br/>chain_head)]
        state[(Current state,<br/>hypertables)]
        r2[(Facts, positions,<br/>candles<br/>release 2)]
    end

    api[bt-indexer serve<br/>Axum]
    status[bt-indexer status]
    clients[API clients]
    prom[Prometheus] --> graf[Grafana]

    node -- finalized heads --> heads
    node -- storage, runtime APIs --> runner
    node -. stake info .-> recon
    runner --> state
    runner --> progress
    heads --> progress
    events -.-> r2
    folder -.-> r2
    recon -.-> r2
    pg --> api
    progress --> status
    api -- HTTP routes --> clients
    ingest -. /metrics .-> prom
    api -. /metrics .-> prom
```

Dotted lines are release 2.

The workers write to the database. One worker inserts the rows of each table, and no two workers write the same column.

- **The head tracker** polls `chain_getFinalizedHead` every 3 seconds and writes the head to `chain_head` ([D19](../decisions.md#d19-track-the-head-by-polling)). Every job plans its blocks from it.
- **The runner** runs every job the same way. It selects the blocks the job's schedule wants, reads them with bounded concurrency, and commits the rows and the job's checkpoint in one transaction. Each job has its own checkpoint, its own mode (`backfill` or `live`), and its own history window. A slow basket read therefore never delays price points. Release 1 runs `prices`, `validators`, `epochs`, `baskets`, and `identities`. Release 2 adds `events`, which writes staking actions, transfers, and basket flows as facts, and `subnets`, which writes subnet snapshots.
- **The position folder** (release 2) applies staking actions and settles in block order to build current positions. It is the only writer of the position tables.
- **The reconciler** (release 2) reads the true stake of chosen coldkeys from the chain and writes it as settles. [Ingestion](03-ingestion.md#correct-positions-from-chain-state) explains why positions built only from events drift.

[Ingestion](03-ingestion.md#run-every-job-on-one-runner) describes the runner, its backpressure, and its shutdown.

The `serve` subcommand reads from the database only. Clients call the data routes, and operators read `GET /status`.

### See progress

`bt-indexer status` answers "which block is each backfill on, and which block is live on" in one command. It prints each job's mode, block, the head, the lag, the percent done, the rate, and the ETA. [Ingestion](03-ingestion.md#see-where-every-job-is) shows its output and the other places the same numbers appear.

## Runtime requirements

- **An archive node for a backfill.** The jobs read storage and call runtime APIs at old blocks, 31 days back in release 1 and back to block 4,920,350 in release 2. A pruned node keeps only recent state, so a backfill fails on it. Name the node with `BT_CHAIN__URLS`. Once every job follows the head, the indexer reads state only at the head and its parent, which a pruned node serves. Two more cases need old state: a restart across a runtime upgrade, and a first start after an upgrade that `fixtures/specs.csv` lacks. [Chain data](02-chain-data.md#what-still-needs-the-state-of-old-blocks) lists them. A node without the state stops the run with a message that names the block.
- **A node fast enough for the backfill.** The release 1 backfill is about 757,672 calls at the measured head, and the indexer caps itself at 120 calls a second ([D23](../decisions.md#d23-cap-the-call-rate-with-a-one-token-bucket-not-only-the-calls-in-flight)). On 2026-11-12 the keyed archive node, a hosted endpoint that takes an API key, allowed 200 calls a second per key. The public archive node ran at about 9 calls a second at 4 in flight, with no rate-limit error. Run your own node or use a keyed endpoint for the backfills, and your own node for release 2.
- **PostgreSQL 17 with TimescaleDB 2.x.** The `deploy/compose.yaml` file starts both.
- **Disk.** [Storage](04-storage.md) estimates the size.
