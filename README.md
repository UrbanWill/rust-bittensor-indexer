# Bittensor indexer

A Rust indexer for the Bittensor chain. `bt-indexer ingest` reads prices, validators, epoch
dividends, validator baskets, and subnet identities from a Subtensor node into TimescaleDB, and
`bt-indexer serve` answers them over HTTP under `/v1`.

## Run it with Docker Compose

You need Docker with Compose v2, and the URL of a Subtensor node. Copy `.env.example` to `.env`,
set `BT_CHAIN__URLS` and the four passwords (`openssl rand -hex 24` makes one), and run from the
repository root:

```sh
BT_GIT_COMMIT=$(git rev-parse --short=12 HEAD) docker compose --env-file .env -f deploy/compose.yaml up -d --wait
docker compose --env-file .env -f deploy/compose.yaml exec ingest bt-indexer status --watch
```

The first command builds the image, with the commit that `bt-indexer --version` prints, creates the database and its two roles, runs `migrate`, and
starts `ingest`, `api`, Prometheus, and Grafana. The second shows where each job is:

```console
HEAD 9,724,579 finalized 2m ago
WORKER      MODE      BLOCK      HEAD       LAG  DONE    RATE   ETA  COMMITTED
baskets     live      9,724,500  9,724,579  0    100.0%  0.3/s  -    16m ago
epochs      live      9,724,579  9,724,579  0    100.0%  0.1/s  -    1m ago
identities  live      9,724,500  9,724,579  0    100.0%  0.1/s  -    16m ago
prices      backfill  9,724,522  9,724,579  57   97.2%   1.5/s  38s  0s ago
validators  live      9,724,500  9,724,579  0    100.0%  0.1/s  -    16m ago
```

The API answers on `http://127.0.0.1:8080`, and `/readyz` answers 200 once every job follows
the head. Grafana is on `http://127.0.0.1:3000`, as `admin` with the password from `.env`.

![The Indexer dashboard in Grafana, one hour after a first start](docs/images/dashboard.png)

By default `prices` reads 2 days back, and `epochs` and `baskets` 31 days back, which needs an
archive node. [Choose where each job starts](#choose-where-each-job-starts) shows how to start
nearer the head. [docs/operations.md](docs/operations.md) gives the steps for an upgrade, each
alert, a gap, a new node, a backup, and the exit codes.

### Measured first start

On 2026-12-15, a fresh clone of commit `cbe31b4` went from `up` to `/readyz` 200 in 50 min 38 s,
on an Apple M1 Pro with 6 cores and 11.7 GB given to Docker Desktop. `prices`, `epochs` and
`baskets` started 6 hours back (`window:6h`), and `validators` and `identities` at the head.

| Step | Time from `up` |
|---|---|
| The image built, the database started, `migrate` ran, every service up | 2 min 52 s |
| `/readyz` answers 503 with `prices` and `epochs` 1,792 blocks behind, and no block of `validators` | 3 min 58 s |
| Every job committed, `prices` and `epochs` in backfill | at most 4 min 58 s, the next sample |
| `/readyz` answers 200 | 50 min 38 s |

The node set the time. It was a hosted node whose key limited the request rate. Over the backfill
the indexer sent about 20 requests a second, and about half came back with
`the node limited the request rate`, each retried after a wait. `prices` read 0.4 to 1.5 blocks a
second. With the defaults and an archive node without that limit, see
[Measured backfill](#measured-backfill).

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

Dotted lines are release 2. `ingest` and `serve` are two processes of one binary, and they share
nothing but the database. [The overview](docs/design/01-overview.md) explains each part, and
[docs/design](docs/design) holds the full design.

## Known limits

- **No events and no positions.** Release 1 indexes state, not events. Staking actions,
  transfers, positions, and candles are release 2
  ([roadmap](docs/design/10-roadmap.md#release-2)), and none is started.
- **One node.** `BT_CHAIN__URLS` takes one URL, and the indexer has no failover. A backfill, and a
  restart across a runtime upgrade, need an archive node.
- **The stake routes depend on the response cache under load.** With the cache on, the default,
  every data route kept a p99 near 4 ms at 200 requests a second on generated rows. With the cache
  off, the three stake routes missed the target of 100 ms and shed up to 29% of their requests
  ([Load test on generated rows](#load-test-on-generated-rows)). The cache holds an answer until
  the next commit of a job, so a stream of distinct pages or validators reaches the database.
- **A yield is `null` for the first 7 days** of a job's history.
- **No alert routing.** The bundled Prometheus evaluates the alert rules and shows them at
  `/alerts`. It sends them nowhere until you add an Alertmanager
  ([Respond to an alert](docs/operations.md#respond-to-an-alert)).
- **New runtime specs.** The decoders have fixtures up to spec 490. A chain upgrade past it needs
  `bt-indexer metadata diff` before the next deploy.
- [docs/improvements.md](docs/improvements.md#what-is-left) lists the smaller items left.

## Set up the database

The indexer connects as two roles. The writer owns the database and runs `migrate`, `ingest`
and `checkpoint` with `BT_DATABASE__URL`. The reader only reads, and runs `serve` and `status`
with `BT_DATABASE__READ_URL`. `deploy/compose.yaml` creates both on the first start of its
database. On a server of your own, run [deploy/roles.sql](deploy/roles.sql) once as a superuser,
and turn TimescaleDB's telemetry off
([storage](docs/design/04-storage.md#connect-as-a-writer-and-a-reader)).

```sh
read -rs DB_WRITER_PASSWORD && read -rs DB_READER_PASSWORD
export DB_WRITER_PASSWORD DB_READER_PASSWORD
psql --dbname postgres -v writer=bt_writer -v reader=bt_reader -v database=bt \
     -f deploy/roles.sql
bt-indexer migrate
```

## Choose where each job starts

Each job has a setting for where it starts the first time it runs, `jobs.<name>.start`, and one
for whether it runs, `jobs.<name>.enabled`. [config/default.toml](config/default.toml) lists
the defaults, and a `BT_` variable overrides one.

| Value | The job starts at |
|---|---|
| `head` | The newest block it reads at or below the finalized head |
| `block:<number>` | That block |
| `window:<duration>` | The first block whose chain time is at most that long before the head's, such as `window:31d` |
| `full` | The first block the job can read |

By default `prices` starts 2 days back, and `epochs` and `baskets` 31 days back. A window start
and the backfill after it read old state, so they need an archive node. To start at the head on
a node that keeps no old state:

```sh
export BT_JOBS__PRICES__START=head BT_JOBS__EPOCHS__START=head BT_JOBS__BASKETS__START=head
bt-indexer ingest
```

With Docker Compose, set the same variables in `.env`, not in the shell. Compose passes them on
to `ingest` from either place, so a later `up` from a shell without them would recreate `ingest`
with another start, and `ingest` refuses a start that differs from the stored one.

A yield is `null` until its job has 7 days of history, so a start at the head serves no yield
for the first 7 days. `/readyz` does not wait for that history. It answers 200 once every job
has committed a block and follows the head, and `GET /status` gives the `history_seconds` of
each job.

The setting is stored with the job's checkpoint. `ingest` refuses to start when the setting
differs from the stored one, and its error names both. These commands show and change the
stored state. `reset` and `set` need `ingest` to be stopped, and do nothing without `--yes`.

```sh
bt-indexer checkpoint show                      # every job's start setting, start block, and last block
bt-indexer checkpoint reset epochs --yes        # start epochs again from jobs.epochs.start
bt-indexer checkpoint set epochs 9400000 --yes  # read epochs again from block 9,400,001
```

`reset` keeps the rows the job stored. `set` only moves a job back, inside its history.
[Ingestion](docs/design/03-ingestion.md#start-each-job-where-its-setting-says) gives the rules.

## Run the tests

`cargo test --workspace` needs Docker, for the test databases. It needs no Node.js.

By default each test binary starts its own TimescaleDB container and removes it when it exits.
To share one server across a run, start it first. On 2026-12-12 a warm run of the 432 tests
took 31 s with a shared server and 58 to 78 s without one, on the same machine.

```sh
eval "$(scripts/test-db.sh)"   # exports BT_TEST_DATABASE_URL
cargo test --workspace
scripts/test-db.sh stop
```

`bt-indexer` ignores `BT_TEST_DATABASE_URL` and `BT_TEST_DB_NAME`, so it still runs in that
shell.

Every test container, in both modes, has a name that starts with `bt-test-` and the label
`bt-test=1`.

CI also lints the committed `openapi.json` with Redocly. To run the lint locally, install
Node.js and run:

```sh
npm ci --prefix tools/openapi
npm exec --prefix tools/openapi --no -- redocly lint openapi.json
```

## Measured backfill

The first full backfill of release 1 ran on 2026-12-08 from an empty database, with the
code of commit `bd409a2` and the default configuration. It started at the finalized head of 9,676,554. All five
jobs were live after 8 h 12 min 34 s. The log holds no warning and no error, and
`bt_gap_blocks{worker="prices"}` was 0 at the end.

| Job | Read | Time to live | Rate | Node calls |
|---|---|---|---|---|
| `identities` | 1 snapshot | 1 min 44 s | | 3 |
| `validators` | 1 snapshot | 7 min 18 s | | 155 |
| `baskets` | 461 snapshots over 230,000 blocks | 1 h 12 min 2 s | 53.2 blocks a second, one snapshot every 9.4 s | 1,383 |
| `prices` | 21,998 blocks | 1 h 21 min 13 s | 4.5 blocks a second | 88,184 |
| `epochs` | 232,849 blocks | 8 h 12 min 34 s | 7.9 blocks a second | 861,040 |

- **Times** count from the start of the process to the job's `switched mode` log line. The jobs
  ran at the same time and shared 16 permits and the cap of 120 calls a second.
- **Rates** are the blocks read divided by the time to live.
- **Calls** are `bt_rpc_request_seconds_count` for the job, sampled every 10 minutes. Each count is
  the first sample after the job went live, so the `prices` count holds up to 8 minutes of live
  reads, 48 blocks.
- **The first committed batch** landed 1 min 44 s after the start. That time includes fetching
  and storing the metadata of the 9 specs the windows touch, 488 to 498.
- The head tracker made 17,277 more calls over the run.

### Why it took longer than the estimate

The estimate was 1 h 30 min to 5 h 35 min, from each job's rate alone on 2026-11-12. `epochs` set
the time of this run, and the node set the rate of `epochs`.

- `epochs` cost 3.70 calls a block, not 3.0, and a call took 0.21 s on average. The job read 7.9
  blocks a second, against 15 to 22 in the estimate.
- The indexer's own limits were not the cause. An `epochs` call waited 12 ms for a permit on
  average. All jobs together made about 32 calls a second, far below the cap of 120.
- For the first 81 minutes `epochs` ran at 4 to 5 blocks a second beside `baskets` and `prices`.
  After both were live it ran at 7 to 8 for five and a half hours, and at 10 to 14 in the last
  hour.
- `prices` ran at 4.5 blocks a second beside the other jobs. In an earlier run on the same node,
  with no other job in backfill, it read the same window at 13.

### Basket calls

`baskets` reads at most 2 snapshots at once (`jobs.baskets.concurrency`). A
`get_all_validator_baskets` call took 17.3 s on average, and 21.7 s at most in the samples. The
job made 461 such calls for 461 snapshots, so none was retried and none reached the 90 s timeout.
An earlier run with 8 snapshots at once took 84 to 90 s a call and stalled every job.

### Sizes

`hypertable_detailed_size` at the end of the run:

| Table | Rows | Total | Table | Indexes |
|---|---|---|---|---|
| `subnet_price` | 3,226,216 | 456 MB | 287 MB | 169 MB |
| `epoch_dividend` | 5,216,204 | 1,095 MB | 503 MB | 591 MB |
| `basket_snapshot` | 89,006 | 18 MB | 9 MB | 9 MB |

The whole database is 1,588 MB. `validator` holds 3,761 rows, `validator_subnet` 13,449, and
`subnet_identity` 131. No chunk was compressed yet.

### Machine and node

- **Machine.** AMD Ryzen 5 5600X, 6 cores, 16 GB of memory, Linux. The indexer and the database
  ran on it. The database is TimescaleDB 2.31.0 on PostgreSQL 17 in Docker.
- **Node.** A hosted archive node that takes an API key, over one WebSocket.

These numbers replace the estimates in
[Estimate the backfill time](docs/design/03-ingestion.md#estimate-the-backfill-time) and
[Size the database](docs/design/04-storage.md#size-the-database).

## Load test on generated rows

`scripts/load.sh` sends 200 requests a second to each data route for 60 s. It then sets
`api.max_concurrent_requests` to 2 and sends 400 a second to one route.

### Run of 2026-12-15

Two runs of commit `583577e` with a release build, on generated rows. `scripts/load.sh seed`
filled `bt_load` with 1,017,728 `subnet_price` rows, 1,246,368 `epoch_dividend` rows, 86,271
`basket_snapshot` rows, 3,500 validators and 11,140 stakes. Subnet 1 holds 598,000
`epoch_dividend` rows in its 30 days. The seed writes no stored APY sums, so the stake rows off
root carry a `null` net yield. The first run used the default response cache of 64 MiB. The second
set `BT_API__RESPONSE_CACHE_BYTES=0`, so that each request read the database.

```sh
scripts/load.sh seed
scripts/load.sh
BT_API__RESPONSE_CACHE_BYTES=0 scripts/load.sh
scripts/load.sh drop
```

Latency in ms, from each request's scheduled start to its last byte. 12,000 requests went to each
route.

| Route | Cache | p50 | p95 | p99 | 503 | Items |
|---|---|---|---|---|---|---|
| `/v1/subnets` | on | 1.76 | 2.81 | 4.15 | 0 | 100 |
| | off | 6.62 | 12.06 | 26.41 | 0 | |
| `/v1/validators` | on | 1.76 | 2.77 | 4.20 | 0 | 100 |
| | off | 6.12 | 62.04 | 92.51 | 72 | |
| `/v1/subnets/1/stakes` | on | 1.79 | 2.87 | 4.42 | 0 | 100 |
| | off | 40.84 | 137.87 | 212.43 | 1,469 | |
| `/v1/subnets/0/stakes` | on | 1.78 | 2.85 | 4.14 | 0 | 100 |
| | off | 63.08 | 168.56 | 216.64 | 3,443 | |
| `/v1/validators/{rank 1}/stakes` | on | 1.78 | 2.88 | 4.32 | 0 | 129 |
| | off | 26.25 | 87.30 | 132.70 | 336 | |

- **With the cache on,** every route passed: every request got 200 with items, and every p99 was
  below 100 ms. After the first request each answer came from memory, so this run measured HTTP
  and the cache. The database container used 4% to 7% of a core.
- **With the cache off,** the script failed four routes. Each 503 was `server overloaded`: a
  request over `api.max_concurrent_requests` (20) was shed at once. The three stake routes also
  missed the p99 of 100 ms. `/v1/subnets/0/stakes` is the slowest, as in the
  [route benchmark](#benchmark-of-the-data-routes), because the root APR sums every snapshot of
  each hotkey. The cache helps a client that asks again for an answer it holds. A stream of
  distinct pages or validators reaches the database at these rates.
- **Overload,** at a limit of 2 and 400 requests a second to `/v1/subnets/1/stakes` for 20 s:
  with the cache on, 7,985 answered 200 and 15 answered 503, at a p99 of 2.81 ms. With it off,
  5,792 answered 200 and 2,208 answered 503, at a p99 of 27.47 ms. Each 503 carried
  `Retry-After: 1`, and `/healthz` answered every poll with 200 in both runs.
- **Machine.** Apple M1 Pro, 8 cores, 32 GB of memory, macOS. The server, `oha` 1.17.0, and the
  database ran on it. The database is TimescaleDB 2.31.0 on PostgreSQL 17 in Docker Desktop, with
  6 cores and 11.7 GB. A compose stack of the indexer that followed the head ran beside it and
  used under 0.07 of a core at every sample of the first run. An Android emulator used 9% to 32%
  of a core.

### Runs of 2026-12-09, before `/v1`

The runs below are from before the routes moved under `/v1`
([D51](docs/decisions.md#d51-serve-the-data-routes-under-v1-with-one-row-per-subnet-and-stakes-named-as-stakes)).
Each table names a route by the path it had in that run. The [run of 2026-12-15](#run-of-2026-12-15)
uses the new paths.

| Path in the runs below | Path now |
|---|---|
| `/pools` and `/v1/subnet-identities` | `/v1/subnets`, which serves both in one row per subnet |
| `/validators` | `/v1/validators` |
| `/subnets/{netuid}/validators` | `/v1/subnets/{netuid}/stakes` |
| `/validators/{hotkey}/subnets` | `/v1/validators/{hotkey}/stakes` |

These numbers come from generated rows on an Apple M1 Pro, not from the indexed database on the
machine of [Measured backfill](#measured-backfill). A run on an indexed database is still to be
done.

The test ran on 2026-12-09, twice before and twice after the sums behind the stake routes moved
from the API process into SQL ([D36](docs/decisions.md#d36-sum-the-apy-and-apr-terms-in-sql)).
All four runs used a release build (`cargo build --release`, the default release profile). Each
time, `scripts/load.sh seed` filled the database `bt_load` from `scripts/load-seed.sql` with the
row counts of [Sizes](#sizes). The server, `oha` 1.17.0, and the database ran on one machine. To
repeat the runs, call `scripts/load.sh seed`, then `scripts/load.sh`, then
`scripts/load.sh drop`. `scripts/load-seed.sql` has since changed shape for the
[route benchmark](#benchmark-of-the-data-routes), so a new run does not reproduce these tables. `LOAD_DB=bt scripts/load.sh` reads the indexed database instead.

Since these runs, `api.max_concurrent_requests` defaults to 20, the size of the pool, and not
to 64. A request over the limit is shed at once, and no request that is let in waits for one of
the 20 connections
([D49](docs/decisions.md#d49-let-in-no-more-requests-than-the-pool-serves)). The p95 and p99
near 2 s in the tables below match the wait for a connection under the old default. The run of 2026-12-15
uses the new default.

Also since these runs, the server keeps each answer's JSON and gzip in memory until a job
commits, and answers 304 to a client that sends back the `ETag` of the newest answer
([D50](docs/decisions.md#d50-tag-each-answer-with-the-commits-it-was-computed-from-and-keep-its-encoded-bodies)).
In the runs below it encoded and compressed the body for every request, which took most of
the server's time on `/validators`.

Also since these runs, the sums behind the epoch APYs moved from the request to the `epochs` job
([D48](docs/decisions.md#d48-store-the-sums-behind-an-epoch-apy-and-bring-them-up-to-date-in-every-commit-of-the-epochs-job)).
The figures below for `/subnets/1/validators` and `/validators/{hotkey}/subnets` are from before
that change, and the run of 2026-12-15 is after it. Measured as prepared statements in
`psql`, on generated rows where one subnet holds 598,000 `epoch_dividend` rows in its span, the
read of that subnet's 594 stakes took 1.4 ms, where the sums alone took 370 ms. The root APR
of `/subnets/0/validators` is computed as before.

#### Before the sums moved to SQL

Both runs are of the commit that added the script, whose parent is `3e523dd`. Each latency cell
holds run 1, then run 2, in milliseconds.

| Route | p50 | p95 | p99 | 200 | 503 | Body |
|---|---|---|---|---|---|---|
| `/pools` | 6.8, 6.7 | 10.0, 33.9 | 12.5, 70.4 | 12,000, 12,000 | 0, 0 | 29,010 bytes, 134 pools |
| `/validators` | 432.9, 432.1 | 493.8, 486.8 | 522.5, 514.5 | 8,828, 8,865 | 3,172, 3,135 | 649,524 bytes, 3,761 validators |
| `/subnets/1/validators` | 0.3, 0.3 | 2,091, 2,044 | 2,184, 2,152 | 1,924, 1,970 | 10,076, 10,030 | 31,691 bytes, 211 stakes |
| `/subnets/0/validators` | 0.3, 0.3 | 3,929, 3,834 | 4,514, 4,331 | 870, 939 | 11,130, 11,061 | 29,314 bytes, 193 stakes |
| `/validators/{hotkey}/subnets` | 0.4, 0.4 | 2,009, 2,003 | 2,115, 2,117 | 1,997, 2,013 | 10,003, 9,987 | 15,164 bytes, 129 stakes |
| `/v1/subnet-identities` | 3.6, 3.7 | 17.5, 6.3 | 43.1, 8.6 | 12,000, 12,000 | 0, 0 | 58,196 bytes, 131 identities |

`/pools` and `/v1/subnet-identities` hold the rate below 100 ms. The other four do not.

- **Latencies** count from the moment the rate schedules a request to its last byte, over every
  answer (`oha -q 200 -z 60s -c 200 --latency-correction -w`). A 503 from the concurrency limit
  takes 0.3 ms, so the p50 of a route that sheds most requests is that low. For netuid 1 and the
  hotkey, p95 and p99 sit just above 2 s, which matches the pool's `acquire_timeout`.
- **A queue shows** in these latencies. With one connection against a route that takes 41 ms,
  the same flags gave a p50 of 4.5 s and a p99 of 8.8 s over 10 s. Without
  `--latency-correction` they gave 41 ms and 57 ms.
- **Each route** first took 5 s of the same load, which is not counted. No request went without
  an answer.
- **Body** is the JSON of one request before the load, uncompressed. `oha` asks for gzip, so the
  server compressed every answer.
- **The stake routes** were measured where they read the most rows. Netuid 1 is the largest
  subnet, where an epoch pays 119 hotkeys, and one request reads 71,162 `epoch_dividend` rows.
  Root reads 83,376 `basket_snapshot` rows, 432 snapshots of 193 validators. The hotkey is the
  validator of rank 1, with stake on root and on 128 subnets, and one request reads 76,584
  `epoch_dividend` rows.
- **Machine.** Apple M1 Pro, 8 cores, 32 GB of memory, macOS. The server and `oha` ran on the
  host. The database is TimescaleDB 2.31.0 on PostgreSQL 17 in Docker Desktop, with 6 cores and
  11.7 GB. It fits in the 2,987 MB of `shared_buffers`, and the plans showed buffer hits only.
  Before the runs the load average was 2.4 to 3.8, from a desktop session and other containers.

#### After the sums moved to SQL

Both runs are of commit `b7a349e`, on the same machine, with the same flags and the same
generated rows.

| Route | p50 | p95 | p99 | 200 | 503 | Body |
|---|---|---|---|---|---|---|
| `/pools` | 5.6, 6.1 | 15.3, 14.5 | 72.9, 54.9 | 12,000, 12,000 | 0, 0 | 29,010 bytes, 134 pools |
| `/validators` | 465.4, 429.8 | 635.8, 489.3 | 733.6, 520.1 | 7,549, 8,894 | 4,451, 3,106 | 649,524 bytes, 3,761 validators |
| `/subnets/1/validators` | 354.3, 337.9 | 537.3, 394.2 | 700.4, 417.5 | 9,633, 10,874 | 2,367, 1,126 | 31,695 and 31,693 bytes, 211 stakes |
| `/subnets/0/validators` | 0.6, 0.5 | 1,584, 1,367 | 2,102, 1,484 | 2,714, 3,111 | 9,286, 8,889 | 29,314 bytes, 193 stakes |
| `/validators/{hotkey}/subnets` | 0.6, 0.6 | 1,103, 1,092 | 1,370, 1,334 | 3,918, 3,924 | 8,082, 8,076 | 15,171 and 15,170 bytes, 129 stakes |
| `/v1/subnet-identities` | 3.4, 3.6 | 6.1, 6.0 | 13.0, 8.8 | 12,000, 12,000 | 0, 0 | 58,196 bytes, 131 identities |

No stake route holds the rate. Each answers more requests than before, and each still sheds
load and misses a p99 of 100 ms.

- **Netuid 1** answered 9,633 and 10,874 of 12,000 requests, where it answered 1,924 and 1,970.
  Its p99 is 700 and 417 ms.
- **Root** answered 2,714 and 3,111, where it answered 870 and 939. Its p99 is 2.1 and 1.5 s.
- **The hotkey** answered 3,918 and 3,924, where it answered 1,997 and 2,013. Its p99 is 1.4 and
  1.3 s.
- **`/pools` and `/v1/subnet-identities`** hold the rate as before, and `/validators` misses it
  as before. No code of these three changed. `/validators` answered 7,549 and 8,894 where it
  answered 8,828 and 8,865, which shows how far two runs of unchanged code lie apart.
- **The bodies** are the answers of before, apart from last digits. Root's has the same 29,314
  bytes. Netuid 1's is 2 or 4 bytes longer and the hotkey's 6 or 7. PostgreSQL adds the terms
  in another order, so an APY can differ in its last digit, and its text is then a digit longer
  or shorter. Summed again outside PostgreSQL, one row at a time, 4 of the 422 APYs of netuid 1
  and 17 of the 256 subnet APYs of the hotkey differ from the answer, by at most 5 parts in
  10^15.
- **The load average** over 5 minutes was 3.9 before run 1, from a desktop session, other
  containers, and a build that had just ended. Run 2 began when run 1 ended.
- **The next commit** turns parallel query off on the API's connections
  ([D36](docs/decisions.md#d36-sum-the-apy-and-apr-terms-in-sql)). The two runs were not
  repeated with it. The setting changes the plan of a statement's first five runs on a
  connection, which fall into the 5 s of load before each count. In the 30 s run below, no
  parallel worker ran in any of 12 samples.

#### What limits each number

- **`/pools` and `/v1/subnet-identities`** have about the same p50 in all four runs. Their p99
  moved between 8.6 and 72.9 ms, so the tail is noise from the rest of the machine.
- **`/pools` before this commit** took 210 to 240 ms for one request. Once the compression
  policy had compressed a `subnet_price` chunk, the join from the tip to the rows at the tip
  block read all 3,226,216 rows. The read now skips the chunks that end before the tip, and one
  request takes about 5 ms.
- **`/validators`** is bound by the server's CPU, which used 3.9 cores. In a profile, 57% of its
  busy samples were gzip of the 650 KB body and 21% the base58 encoding of 3,761 hotkeys. Without
  gzip, one 12 s run held the rate at a p99 of 71 ms.
- **The stake routes before the change** were bound by the rows one request moved. One request
  read 71,162 to 83,376 rows, 2.5 to 8.3 MB, into the API process. The port that Docker Desktop
  forwards from its VM used 3.2 cores, more than the database or the server. By the answers it
  let through, it carried about 160 MB of rows a second on two subnets of different size.
- **The stake routes now** are bound by PostgreSQL's CPU. In a 30 s run of the same load on each
  route, which is not one of the runs above, the database container used 5.4 or more of its 6
  cores in each of 12 samples, with 11 to 20 of the pool's 20 connections running a statement.
  The server used 0.2 to 0.5 cores and the port forward 0.1 to 0.4. Each of the 154 answers
  with 503 that were read carried the detail `server overloaded`, from the limit of 64 requests
  at once. On root 19 or 20 connections were busy in every sample, and root's p99 of 2.1 s in
  run 1 matches the pool's `acquire_timeout` of 2 s.
- **One request costs PostgreSQL** 29 ms on netuid 1, 98 ms on root, and 70 ms for the hotkey,
  plus 8 ms for the measurable test of its 128 subnets. Six cores can therefore answer about
  200, 60, and 77 requests a second. The routes answered 161 to 181, 45 to 52, and 65.
- **PostgreSQL does more work for a request than before.** The table gives the median of 5 runs
  of each prepared statement with the plan it keeps from its sixth run, in
  `EXPLAIN (ANALYZE, BUFFERS)`. Timing each plan node adds to both columns. Without it the
  statements take the 29, 98, and 70 ms above, and the reads they replace took 14, 74, and 58 ms
  with the rows made ready to send. The change pays where moving the rows costs more than that
  difference. It did on this machine. Where no VM sits between the server and the database, as
  on the machine above, that is not measured.

  | Statement | Rows read | Before, the read alone | After, the read and the sums |
  |---|---|---|---|
  | Netuid 1 | 71,162 | 16 ms, then 4.3 MB to send | 41 ms |
  | Root | 83,376 | 78 ms, then 8.3 MB to send | 121 ms |
  | The hotkey | 76,584 | 64 ms, then 2.5 MB to send | 77 ms |

  An earlier run the same day gave 22, 44, and 111 ms for the three reads. Root's read took 42
  ms with a plan made for its values and 78 ms with the plan PostgreSQL keeps.
- **What the time goes to.** On netuid 1 the read takes 8 ms, the two sums of logarithms and
  the grouping 12 ms, and the join to each stake's take 9 ms. On root the window function that
  pairs each snapshot with the one before takes about half of the time. The hotkey's rows lie
  on a page each, so its statement reads 78,986 pages for 76,584 rows.
- **A covering index** brought the hotkey's read from 94 to 31 ms and root's from 44 to 29 ms in
  one trial each before the change. It was not tried with the sums. No migration adds one.
- **Smaller reads** did better before the change, in one 12 s run each. A subnet of median size,
  with 37,000 rows a request, answered 66 of 200 requests a second. A validator with stake on
  root and on 16 subnets held the rate at a p99 of 29 ms. Neither was measured again.

#### Overload

With a limit of 2, 400 requests a second went to `/subnets/1/validators` for 20 s.

| Run | 200 | 503 | Other | p99 | `/healthz` |
|---|---|---|---|---|---|
| 1 | 491 | 7,509 | 0 | 85.9 ms | 283 of 283 polls answered 200 |
| 2 | 551 | 7,449 | 0 | 84.9 ms | 294 of 294 polls answered 200 |
| 1, sums in SQL | 844 | 7,156 | 0 | 83.6 ms | 260 of 260 polls answered 200 |
| 2, sums in SQL | 1,157 | 6,843 | 0 | 36.5 ms | 294 of 294 polls answered 200 |

A 503 carried `Retry-After: 1` and the detail `server overloaded`. The p99 is about the time of
one request that runs, so nothing queued. A request whose query waited on a table lock answered
503 with `Retry-After: 1` after 5.01 s, when `statement_timeout` cut it.

### How the generated rows differ from indexed ones

- **Counts and sizes.** Every table holds the row count of [Sizes](#sizes). `epoch_dividend`
  took 1,120 MB and `basket_snapshot` 18 MB. `subnet_price` took 335 MB, because the policy had
  compressed 2 of its 5 chunks. Rows went in by block, as the jobs write them.
- **Subnet sizes are invented.** The generated subnets hold 56 to 211 stakes, and an epoch pays 51
  to 119 hotkeys, 63.2 on average against the 63.3 of the first backfill. A real subnet that pays
  more hotkeys reads more rows in proportion, and one that pays fewer reads fewer. The stake
  numbers can therefore be off in either direction.
- **The validator of rank 1** has stake on every subnet that runs epochs. If the real one has
  stake on fewer, its route is faster in proportion.
- **`/pools`, `/validators`, and `/v1/subnet-identities`** read as many rows as the indexed
  database gives them. The names and identity texts are generated, so the body sizes differ.
- **Nothing wrote** to the database during the runs, and every epoch fell exactly 361 blocks
  after the one before. Both should make the generated database slightly easier to read. That
  was not measured.

## Benchmark of the data routes

`crates/api/benches/routes.rs` sends the expensive data routes through the router, with the
response cache off, so each request reads the database and encodes its body. It creates the
database `bt_bench` on the server of `BT_TEST_DATABASE_URL`, fills it from
`scripts/load-seed.sql`, and computes the epoch APY sums as the `epochs` job does. The largest
subnet there holds 598,000 `epoch_dividend` rows in its 30 days and 1,000 stakes, and 3,500
validators have a rank. It needs no release build of the binary. The `perf` profile builds into
`target/perf`, 1.2 GB, apart from `target/release`:

```sh
eval "$(BT_TEST_DB_NAME=bt-bench scripts/test-db.sh)"
cargo bench -p bt-api --bench routes --profile perf
BT_TEST_DB_NAME=bt-bench scripts/test-db.sh stop
```

Measured in the night of 2026-12-12 on the machine below, as criterion's median estimate. Four
runs alternated between the commit `b7ea275`, before three statements were changed, and the
commit that changed them. The load average was 9 to 18 over the runs, from other work on the
machine. Every body kept its size to the byte.

| Route | Rows | Body | Before, run 1 | Before, run 2 | After, run 1 | After, run 2 | What limits it now |
|---|---|---|---|---|---|---|---|
| `/v1/subnets/1/stakes?limit=1000` | 1,000 | 239,734 bytes | 116.7 ms | 132.0 ms | 17.4 ms | 11.3 ms | The stake statement takes 3.2 ms on the server with the transfer of its rows. The rest decodes 1,000 rows and encodes the body. Two runs of this route alone took 8.1 ms and 7.7 ms |
| `/v1/subnets/1/stakes` | 100 | 24,703 bytes | 14.7 ms | 13.3 ms | 2.9 ms | 3.3 ms | Not traced |
| `/v1/subnets/0/stakes?limit=1000` | 193 | 44,956 bytes | 143.7 ms | 134.5 ms | 86.1 ms | 70.9 ms | The root APR statement, 0.35 ms for the 432 snapshots of a hotkey. Under a fifth of it reads the index, and the rest is the arithmetic on each snapshot |
| `/v1/validators/{rank 1}/stakes` | 129 | 25,773 bytes | 9.4 ms | 32.0 ms | 5.5 ms | 4.9 ms | Not traced. Its statement did not change, so the spread is the load on the machine |
| `/v1/validators?limit=1000` | 1,000 | 164,319 bytes | 6.5 ms | 5.9 ms | 5.7 ms | 9.8 ms | Not traced. Its statement did not change |
| `/v1/subnets?limit=1000` | 128 | 94,496 bytes | 25.7 ms | 27.4 ms | 5.1 ms | 5.1 ms | Not traced |

The first runs of this benchmark found the three statements, and each now has a test that reads
its plan on seven runs of the prepared statement. The times below are the median of 8 runs of
`EXPLAIN (ANALYZE, TIMING OFF)` on the same rows, under the plan PostgreSQL keeps for every
value from the sixth run of a prepared statement:

| Statement | Before | After | What changed |
|---|---|---|---|
| The stakes of subnet 1, 1,000 rows | 107 ms | 2.2 ms | That plan expects one stake, and joined to each stake it read the newest `subnet_price` row again, 0.1 ms a row. The statement now reads what every row of the subnet shares once |
| The root APR sums of 100 hotkeys | 50.5 ms | 34.5 ms | The rows of a hotkey lie on a heap page each, so the read fetched 432 pages per hotkey and then sorted. The primary key of `basket_snapshot` now holds every column, and the read stays in its index |
| The subnets page, 128 rows | 21.0 ms | 2.1 ms | The tip rows were a range of `ts` from a minute before the tip, which that plan read by walking the whole primary key. The statement now asks for the tip's `ts` itself |

The root APR is still the slowest route. A statement or an index cannot take it much further,
because what is left is the arithmetic over every snapshot. The next step would be to store the
sums when the `baskets` job commits, as the `epochs` job does for the epoch APY.

## Benchmarks of the hot paths

`cargo bench --workspace --profile perf` runs three more `criterion` 0.8.2 benchmarks, and the
route benchmark above when `BT_TEST_DATABASE_URL` is set. Compare their numbers only with
runs on the same machine. Both runs are from 2026-12-09, of the commit that added the benchmarks,
whose parent is `4f916f0`. Each cell holds run 1, then run 2, as criterion's median estimate.

| Benchmark | Work | Time | What limits it |
|---|---|---|---|
| `decode/total_hotkey_alpha_page` | Decode one recorded `TotalHotkeyAlpha` page, 7 entries | 11.46 µs, 11.32 µs | One core, walking the metadata's type registry for each key and value |
| `pools_body_128_subnets`, now `subnets_body_128_subnets` | Build and serialize the `/pools` body for 128 subnets, which is now the `/v1/subnets` body | 87.39 µs, 85.97 µs | One core, allocating and formatting the 6 strings of each pool |
| `store/subnet_price_500_blocks` | Commit 500 blocks of `subnet_price`, 64,000 rows | 653.1 ms, 603.1 ms | One PostgreSQL backend in the Docker VM, near 1.1 cores while the bench used under 0.1 |

- **The decode page** is the one page that `fixtures/state/validators_head.json` records, which
  holds 7 entries. The node returns pages of up to 1,000.
- **The write** truncates `subnet_price` before each iteration, outside the timed part, so that
  every row is inserted and none takes the `ON CONFLICT DO NOTHING` path. Each iteration then
  checks that the table holds 64,000 rows. One run writes 3,008,000 rows over 47 iterations. The
  first run's range was 614 to 710 ms, with 2 of 10 samples far above the rest.
- **Machine.** Apple M1 Pro, 8 cores, 32 GB of memory, macOS. The database is TimescaleDB 2.31.0
  on PostgreSQL 17 in Docker Desktop, with 6 cores and 11.7 GB. The load average was 4.3 to 5.0,
  from a desktop session and other containers.

## License

Licensed under either of [the Apache License, Version 2.0](LICENSE-APACHE) or [the MIT license](LICENSE-MIT), at your option. Unless you state otherwise, any contribution you submit for inclusion is licensed the same way, with no additional terms.

To report a vulnerability, follow [SECURITY.md](SECURITY.md).
