# Operate the indexer

This guide gives the steps to run `bt-indexer` in production. Each section is one task. The [design documents](design) explain why the indexer works this way.

You need:

- A PostgreSQL 17 server with TimescaleDB 2.31, and a superuser for the one-time setup.
- A Subtensor node over `wss://`. A start in the past and every backfill read old state, so they need an archive node. A job that starts at `head` needs only the state at the head.
- The `bt-indexer` binary, and `psql`, `pg_dump` and `pg_restore` 17 or later.

Every command below takes its settings from four layers. The later layer wins:

1. The defaults built into the binary.
2. [config/default.toml](../config/default.toml), which lists every key with its default.
3. The TOML file that `BT_CONFIG` names.
4. `BT_` variables. `__` separates the levels, so `BT_API__LISTEN_ADDR` sets `api.listen_addr`.

The node URL and the two database URLs are secrets. Set them only as `BT_CHAIN__URLS`, `BT_DATABASE__URL` and `BT_DATABASE__READ_URL`. A file that holds one of them is an error.

A key that the binary does not know is an error, and so is a count or a time outside its range. Three `BT_` variables are not settings and are not refused: `BT_CONFIG`, and `BT_TEST_DATABASE_URL` and `BT_TEST_DB_NAME`, which `eval "$(scripts/test-db.sh)"` leaves in the shell for the tests. The error names the key:

```console
$ BT_API__MAX_CONECTIONS=100 bt-indexer serve
Error: api.max_conections, from the variable BT_API__MAX_CONECTIONS, is not a setting. Did you mean api.max_connections?
$ echo $?
78
```

## Start from an empty database

1. Create the two roles and the database, once, as a superuser. `deploy/compose.yaml` does this step for you on the first start of its database.

   ```sh
   read -rs DB_WRITER_PASSWORD && read -rs DB_READER_PASSWORD
   export DB_WRITER_PASSWORD DB_READER_PASSWORD
   psql "postgres://postgres@db.internal:5432/postgres" \
     -v writer=bt_writer -v reader=bt_reader -v database=bt -f deploy/roles.sql
   ```

   `roles.sql` reads the two passwords from `DB_WRITER_PASSWORD` and `DB_READER_PASSWORD`, the names that `.env.example` uses, so that no process list or shell history shows them. It needs psql 15 or later. A role that exists keeps its password, and its variable may be unset. A role that is missing and has no password stops the script with an error that names the variable. The server receives a new password inside a `CREATE ROLE` statement, and a server with `log_statement` set to `ddl` or `all` writes that statement to its log.

   The writer owns the database and runs `migrate`, `ingest` and `checkpoint`. `migrate` refuses to run as any other role once the migrations table exists, and names the role that owns it. The reader only reads, and runs `serve` and `status`. You can run `roles.sql` again at any time. It creates only what is missing.

2. Set the two database URLs.

   ```sh
   export BT_DATABASE__URL=postgres://bt_writer:...@db.internal:5432/bt
   export BT_DATABASE__READ_URL=postgres://bt_reader:...@db.internal:5432/bt
   ```

3. Apply the migrations.

   ```console
   $ bt-indexer migrate
   applied 0001_pipeline_state
   ...
   applied 0022_retention_by_chain_time
   $ bt-indexer migrate
   database is up to date
   ```

4. Choose where each job starts. See [Choose where each job starts](#choose-where-each-job-starts).

5. Start `ingest` with the node URL.

   ```sh
   export BT_CHAIN__URLS=wss://node.example/your-key
   export BT_TELEMETRY__METRICS_ADDR=10.0.0.5:9100
   bt-indexer ingest
   ```

   `ingest` logs one line per step of its start: `took the ingest lock`, `connected to the database, whose schema version matches`, `connected to the node`, `read the finalized head`, and `started a job` for each job. After that, each job logs one `progress` line a minute.

6. Start `serve`.

   ```sh
   export BT_API__LISTEN_ADDR=0.0.0.0:8080
   export BT_TELEMETRY__METRICS_ADDR=10.0.0.5:9101
   bt-indexer serve
   ```

   `serve` refuses a role that can write a table, and exits with code 78. Give it the reader's URL.

7. Check the result.

   ```sh
   curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/healthz   # 200 while serve runs
   curl -s http://127.0.0.1:8080/readyz                                     # 200 once every job follows the head
   bt-indexer status                                                        # each job's block, lag, and ETA
   ```

   `/readyz` answers 503 with `chain: no finalized head yet` until `ingest` has read the head. It answers 200 once every job has committed a block and is at most 50 blocks behind the head.

Every listener binds to `127.0.0.1` by default. In production, set `api.listen_addr` to an address that your reverse proxy reaches, and `telemetry.metrics_addr` to one that Prometheus reaches. `serve` exports its metrics on port 9101 by default, and `ingest` on 9100.

## Choose where each job starts

Each job has two keys, `jobs.<name>.start` and `jobs.<name>.enabled`. The start applies only on the first run of the job.

| Value | The job starts at |
|---|---|
| `head` | The newest block it reads at or below the finalized head |
| `block:<number>` | That block |
| `window:<duration>` | The first block whose chain time is at most that long before the head's, such as `window:31d` |
| `full` | The first block the job can read |

The defaults are `window:2d` for `prices`, `window:31d` for `epochs` and `baskets`, and `head` for `validators` and `identities`. `validators` and `identities` keep only their newest snapshot, so they take no start but `head`.

To follow the head on a node that keeps no old state, start every job at the head:

```sh
export BT_JOBS__PRICES__START=head BT_JOBS__EPOCHS__START=head BT_JOBS__BASKETS__START=head
bt-indexer ingest
```

A yield is `null` until its job holds 7 days of history. `GET /status` gives the `history_seconds` of each job. `GET /status` runs one request at a time. Another one sent meanwhile answers 503 `server overloaded` with `Retry-After: 1`, so a script that polls it waits a second and asks again.

The start is stored with the job's checkpoint. If you change `jobs.<name>.start` later, `ingest` exits with code 78 and names both values. To start the job again from the new value, stop `ingest` and run:

```sh
bt-indexer checkpoint reset prices --yes
```

`reset` keeps the rows the job stored.

To turn a job off, set `jobs.<name>.enabled` to `false`. `/readyz`, `GET /status` and `bt-indexer status` then do not count it.

## Cut a release

A tag such as `v0.1.0` publishes a release. The image goes to `ghcr.io/urbanwill/rust-bittensor-indexer:0.1.0`, and the GitHub release holds the tag's section of `CHANGELOG.md`. You need `git-cliff` 2.x.

1. Set `version` under `[workspace.package]` in `Cargo.toml` to the new version, and commit it with `Cargo.lock`.

2. Write the changelog from the commits, and commit it:

   ```sh
   git cliff --tag v0.1.0 -o CHANGELOG.md
   git add CHANGELOG.md
   git commit -m "chore(release): v0.1.0"
   ```

   Do not edit `CHANGELOG.md` by hand. To change how it groups the commits, change `cliff.toml`.

3. Merge the commit to `master`. Then check that the version on `master` is the one you will tag:

   ```console
   $ sed -n '/^\[workspace.package\]/,/^\[/s/^version = //p' Cargo.toml
   "0.1.0"
   ```

4. Check that CI passed on that commit. The `release` workflow does not run the tests. Then tag the commit and push the tag:

   ```sh
   git tag -a v0.1.0 -m v0.1.0
   git push origin v0.1.0
   ```

The push starts the `release` workflow. It stops when the tag is not `v` followed by the version in `Cargo.toml`, or when `CHANGELOG.md` has no section for that version. It then builds the image, checks that it prints its version, and pushes it. Last, it publishes the release, with the notes from `git cliff --current` and a sentence that names the highest spec in `fixtures/metadata/`. When a job fails, no release is published. A failure outside the code, such as a registry that did not answer, needs only a rerun of the failed jobs. A failure in the code needs a fix and the next version, because a rerun builds the same tagged commit.

## Upgrade to a release with a migration

A migration whose name contains `additive`, such as `0021_additive_read_grants`, keeps the old `serve` working. Every other migration is a contract migration, and the old binaries stop working on it. Read the names of the new files in `crates/store/migrations` before you upgrade.

For an additive migration:

1. Run the new `bt-indexer migrate`. The old `ingest` and `serve` keep running.
2. Stop the old `ingest` and start the new one.
3. Replace `serve`. To roll `serve` back, start the old one again.

For a contract migration:

1. Stop `serve` and `ingest`.
2. Run the new `bt-indexer migrate`.
3. Start the new `ingest` and `serve`.

`migrate` stops after 5 s behind a lock, and names each session that holds the lock. Run it again when that session has ended. A process that finds migrations it does not know exits with code 69, and `/readyz` answers 503.

## Respond to an alert

Prometheus loads the rules from `deploy/prometheus/alerts.yaml`. To check that it loaded them:

```console
$ curl -s http://127.0.0.1:9090/api/v1/rules | grep -o '"name":"[A-Za-z]*"'
"name":"IndexerDown"
"name":"IndexerStalled"
...
"name":"ChainHeadStale"
```

The bundled Prometheus evaluates the rules once a minute and lists each pending and firing alert at `http://127.0.0.1:9090/alerts`. It sends them nowhere, because a receiver needs an address that only you have. To be paged, run an Alertmanager whose `route` and `receivers` name your pager or mail, and add an `alerting` block to `deploy/prometheus/prometheus.yml` that points Prometheus at it:

```yaml
alerting:
  alertmanagers:
    - static_configs:
        - targets: ["alertmanager:9093"]
```

Each rule has a `runbook_url` annotation that links to its section below. Alertmanager receives the annotations with each alert.

| Alert | Severity |
|---|---|
| [IndexerDown](#indexerdown) | page |
| [IndexerStalled](#indexerstalled) | page |
| [IndexerLagging](#indexerlagging) | page |
| [ApiNotReady](#apinotready) | page |
| [ApiErrorRate](#apierrorrate) | page |
| [ApiOverloaded](#apioverloaded) | ticket |
| [BlockGap](#blockgap) | ticket |
| [ApiLatency](#apilatency) | ticket |
| [ChainHeadStale](#chainheadstale) | ticket |

The commands below run from the repository root against the compose stack. `dc` stands for the compose command, and `promq` sends a query to the bundled Prometheus:

```sh
alias dc='docker compose --env-file .env -f deploy/compose.yaml'
promq() { curl -s -G http://127.0.0.1:9090/api/v1/query --data-urlencode "query=$1"; }
```

Outside compose, run `bt-indexer status` in place of `dc exec ingest bt-indexer status`, read the log where your supervisor writes it, and send the queries to your own Prometheus. Each log line is one JSON object, so `grep '"level":"ERROR"'` finds the errors.

A step that changes a setting of `ingest` or `api` in compose needs an override file, because compose passes on only the node URL and the job starts. For example, `deploy/compose.override.yaml`:

```yaml
services:
  ingest:
    environment:
      BT_CHAIN__RPC_MAX_PER_SECOND: "60"
```

Then add `-f deploy/compose.override.yaml` after `-f deploy/compose.yaml` in every command, and run `up -d ingest`, which recreates `ingest` with the new setting.

### IndexerDown

Prometheus has not scraped `ingest` for 2 minutes (`up{job="bt-ingest"} == 0`). Without a scrape, no metric of a job exists, so `IndexerStalled`, `IndexerLagging` and `ChainHeadStale` cannot fire in its place.

To confirm, see whether the process runs, and read its last errors:

```sh
dc ps -a ingest
dc logs --since 30m ingest | grep '"level":"ERROR"'
```

`Restarting (<code>)` or `Exited (<code>)` gives the exit code of the last run. `Up` means that the process runs and the scrape fails.

The causes, most likely first:

1. **The process stops on an error.** Compose restarts it after each stop. The last `ERROR` line names the failure. A failed task logs `<task> failed, and every task stops`, such as `the writer of prices failed, and every task stops`, with the cause in `error`. A start that fails logs `ingest stopped on an error`, and its `error` names the step, such as `cannot connect to the node`. Act on the exit code:
   - 1: a task failed while it ran. Follow [IndexerStalled](#indexerstalled) for the cause that `error` names.
   - 69: the database or the node did not answer at the start. Run `dc ps db`, and check the node. A restart after a wait may succeed.
   - 75: another `ingest` holds the lock of the database, such as one that runs on the host. Stop it. One database takes one `ingest`.
   - 78: a setting is wrong, or it contradicts what the database holds. The message names the key. Fix it, then run `dc up -d ingest`. A restart alone does not help.
2. **Someone stopped `ingest`.** `dc ps -a ingest` shows `Exited (0)`. Start it with `dc start ingest` once that work is done.
3. **Prometheus cannot reach the metrics address.** `ingest` is `Up`, and the `bt-ingest` row of `http://127.0.0.1:9090/targets` shows the scrape error. In compose, `ingest` listens on `0.0.0.0:9100` and Prometheus scrapes `ingest:9100`. The bundled Prometheus does not scrape a process outside compose. Point your own Prometheus at `telemetry.metrics_addr`, and check that the address answers with `curl -s http://10.0.0.5:9100/metrics | grep bt_build_info`.

A process that fails within 2 minutes of each start may never be down for 2 minutes. `IndexerStalled` fires for it instead, because the age of the last commit survives a restart.

### IndexerStalled

A job has not committed for five of its schedule intervals at 12 s a block: 120 s for `prices` and `epochs`, 6,000 s for `validators` and `identities`, and 30,000 s for `baskets`. The `worker` label names the job. The alert also fires for a process that fails and restarts in a loop, because the age of the last commit survives a restart.

To confirm, look at the job's panel in the Progress row of the Indexer dashboard. Its `Alert` value reads `firing` on red. `status` shows the age of each job's last commit in `COMMITTED`:

```sh
dc exec ingest bt-indexer status
promq 'bt_job_retrying == 1'
```

`bt_job_retrying` is 1 for a worker while one of its node calls or commits waits for its next attempt.

The causes, most likely first:

1. **The node fails or limits the job's calls.** Each wait after the first logs a warning:

   ```sh
   dc logs --since 15m ingest | grep 'the attempt failed' | grep '"worker":"prices"'
   ```

   `operation` names the node method, and `error` says why it failed. `the node limited the request rate with code -32029` means that the calls exceed the rate of the node's key. Lower `chain.rpc_max_per_second`, which is 120 by default, with an override file as above. A timeout or a refused connection means that the node is slow or down. [Move to a new node](#move-to-a-new-node-url).
2. **The commit waits on the database.** A commit runs for at most `ingest.statement_timeout` (60 s), and is retried for `ingest.commit_retry_for` (2 minutes). The process then stops with `the writer of <job> failed, and every task stops`, and `error` holds `canceling statement due to statement timeout`. Find what holds the commit back:

   ```sh
   dc exec db psql -U bt -d bt -c "SELECT pid, application_name, wait_event_type, wait_event, now() - query_start AS running, left(query, 60) AS query FROM pg_stat_activity WHERE datname = 'bt' AND state <> 'idle' ORDER BY query_start"
   ```

   A `bt-indexer ingest` row with `wait_event_type` `Lock` waits for another session's lock, most often the oldest row. When that session is not one you must wait for, end it with `SELECT pg_terminate_backend(<pid>)` in the same `psql`. Outside compose, run the query as a superuser, which sees every session.
3. **The finalized head does not move.** A live job commits only when new blocks arrive. If `ChainHeadStale` fires too, follow [ChainHeadStale](#chainheadstale).
4. **A read fails on data that it cannot decode.** The `ERROR` line is `the read stage of <job> failed, and every task stops`, with the cause in `error`. If `error` says that `runtime_version` stores metadata of another spec, [clear that metadata](#clear-metadata-stored-under-the-wrong-spec). Otherwise, file the line as a bug. A runtime upgrade past the newest spec that the decoder fixtures cover is a likely cause.

### IndexerLagging

A job in live mode has been more than 50 blocks behind the newest block of its schedule for 5 minutes. A job in backfill does not fire it.

To confirm, look at the job's panel in the Progress row. `Mode` reads `live`, `Lag` is above 50, and `Alert` reads `firing` on red. `status` shows the same values in `MODE` and `LAG`:

```sh
dc exec ingest bt-indexer status
```

The causes, most likely first:

1. **The node limits or slows the calls.** In the Node row, `Requests per second by method and outcome` shows `retry` or `timeout`, and `Latency p99 by method` rises. The log shows the same warnings as cause 1 of [IndexerStalled](#indexerstalled), with the same steps.
2. **Another stage holds the job back.** Walk the rules of [Find the slow stage](design/07-observability.md#find-the-slow-stage), from the writer back to the node. Each rule names its cause and the setting to change: the database when the writer is busy close to 100% of the time in `Stage busy, fraction of time`, `chain.rpc_max_per_second` or `chain.rpc_max_in_flight`, the job's concurrency, or the node's latency.
3. **A snapshot takes longer than 5 minutes.** `validators` and `identities` read a snapshot every 100 blocks, and `baskets` every 500. Their lag jumps to 100 or 500 at each scheduled block, and falls to 0 when the snapshot commits. A `validators` snapshot took 131 s at 8 calls in flight and 451 s at 1. The rules of cause 2 apply to it too.

### ApiNotReady

`/readyz` has answered 503 for 5 minutes (`bt_api_ready` is 0), or Prometheus cannot scrape `api`.

To confirm, ask `/readyz`, and check the process:

```sh
curl -s http://127.0.0.1:8080/readyz
dc ps -a api
```

A 503 answer is a JSON problem whose `detail` lists each failure, separated by `; `. Find each failure in the table. The rows go from the most likely cause to the least.

| `detail` holds | Cause | Steps |
|---|---|---|
| `<job>: <n> blocks behind` | The job is in backfill. After a first start this is expected until the backfill ends | Read the job's `ETA` in `dc exec ingest bt-indexer status`. If the job was live before, follow [IndexerLagging](#indexerlagging) and [IndexerStalled](#indexerstalled) |
| `<job>: no checkpoint` or `<job>: no block committed` | The job has not committed its first block. `ingest` is down, or the job has just started | Follow [IndexerDown](#indexerdown) |
| `chain: no finalized head yet` | `ingest` has never stored a head | Follow [IndexerDown](#indexerdown) |
| `database: unavailable` or `database: no answer to SELECT 1 within 1 s` | `serve` cannot reach the database | Run `dc ps db` and `dc logs --tail 50 db`. `serve` logs `the readiness check cannot read the database` with the error |
| `database: migrations do not match this binary` | The database holds migrations other than those of this `serve` | Follow [Upgrade to a release with a migration](#upgrade-to-a-release-with-a-migration) |

When `curl` gets no answer, or `api` is not `Up`, `serve` has stopped. Read its errors with `dc logs --since 30m api | grep '"level":"ERROR"'`, and its exit code as in [Read an exit code](#read-an-exit-code). `serve` exits with code 78 when its role can write a table.

### ApiErrorRate

More than 1% of the API's answers have been 5xx other than 503 for 5 minutes. That is a 500 or a 504.

To confirm, look at `Errors per second by status` in the API row, or count by route and status and by message:

```sh
promq 'sum by (route, status) (rate(bt_http_requests_total{status=~"5.."}[5m]))'
dc logs --since 30m api | grep -o 'a request failed: [a-z ]*' | sort | uniq -c
```

The causes, most likely first:

1. **504, `request timed out`.** A data request ran past `api.request_timeout` (10 s). Slow queries cause it. Follow [ApiLatency](#apilatency).
2. **500, `internal error`.** The code failed on a request, from a bug or from a stored value that it does not expect. A restart does not help. Each one logs an `ERROR` line with the cause in `error`, and the `route` and `request_id` in `span`. File a bug with those lines:

   ```sh
   dc logs --since 30m api | grep 'a request failed: internal error'
   ```

### ApiOverloaded

For 10 minutes, the API has answered more than 1% of its requests with 503 on a route other than `/readyz`.

To confirm, count the 503 answers by route, and the reasons that `serve` logged:

```sh
promq 'sum by (route) (rate(bt_http_requests_total{status="503", route!="/readyz"}[5m]))'
dc logs --since 30m api | grep -o 'a request failed: [a-z ]*' | sort | uniq -c
```

The causes, most likely first:

1. **`server overloaded` on the data routes.** `api.max_concurrent_requests` (20) requests ran at once, or every connection of the pool stayed in use for `api.acquire_timeout` (2 s). In the Database row, `Pool connections` shows `used` of pool `api` at `api.db_max_connections`. Raise `api.max_concurrent_requests` and `api.db_max_connections` together, with an override file as above. `serve` refuses a `max_concurrent_requests` above `db_max_connections`. First check that the database has room for the connections: compare `dc exec db psql -U bt -d bt -c 'SHOW max_connections'` with `SELECT count(*) FROM pg_stat_activity`. Or run a second `serve` behind your proxy.
2. **`server overloaded` on `/status`.** `GET /status` runs one request at a time. A client that polls it in parallel gets 503 with `Retry-After: 1`. Make the client wait a second between requests.
3. **`database unavailable`.** A connection broke, or a query ran past `api.statement_timeout` (5 s). The warning holds the error. For slow queries, follow [ApiLatency](#apilatency). For a database that is down, run `dc ps db` and `dc logs --tail 50 db`.

### BlockGap

The hourly gap check found blocks below the `prices` checkpoint with no row. `bt_gap_blocks` counts them since `ingest` started.

To confirm, find the line that the check logged:

```sh
dc logs --since 2h ingest | grep 'blocks are missing below the checkpoint'
```

The line has `missing`, `first_missing`, and the command that repairs the gap, with the block before `first_missing`. Run it with `ingest` stopped. In compose, `dc run` starts a one-off container of `ingest`, which has the writer's URL:

```sh
dc stop ingest
dc run --rm --no-deps ingest checkpoint set prices <block> --yes
dc start ingest
```

The job reads the blocks again from the block after `<block>`, and `BlockGap` clears at the restart. [Repair a gap](#repair-a-gap) shows each step's output, and the same steps outside compose.

### ApiLatency

The p99 latency of one route has been above 1 s for 10 minutes. The `route` label names it.

To confirm, look at `Latency p99 by route` in the API row.

The causes, most likely first:

1. **A query is slow.** sqlx logs each statement that runs 1 s or more at `warn`, with the statement in `db.statement` and its time in `elapsed_secs`:

   ```sh
   dc logs --since 30m api | grep 'slow statement'
   ```

   Then see what else the database runs, with the `pg_stat_activity` query of [IndexerStalled](#indexerstalled). A backfill on the same database competes with the API. `status` shows `backfill` in `MODE` for it, and `Commit time p99 by job` in the Database row rises. The latency falls when the backfill ends.
2. **Requests wait for a connection.** `Pool connections` shows `used` of pool `api` at `api.db_max_connections`. Follow cause 1 of [ApiOverloaded](#apioverloaded).

### ChainHeadStale

The chain time of the finalized head has been more than 5 minutes old, which is 25 blocks, for 2 minutes. The node has stopped finalizing, or it is behind the head that `ingest` stored before. Every live job waits for new blocks, so `IndexerStalled` pages for the jobs too.

To confirm, look at `Finalized head age` in the Progress row, which is red above 300 s. The first line of `status` gives the head and its age, as in `HEAD 9,724,186 finalized 29s ago`. Then read what the head tracker logged:

```sh
dc exec ingest bt-indexer status
dc logs --since 15m ingest | grep 'head poll failed\|finalized head below\|"worker":"head"'
```

The causes, most likely first:

1. **The node fails or limits the head poll.** The log shows `the head poll failed, and the next tick polls again`, or `the attempt failed` with `"worker":"head"`. For `the node limited the request rate with code -32029`, lower `chain.rpc_max_per_second`. For a node that does not answer, [move to a new node](#move-to-a-new-node-url). Once no poll has succeeded for `chain.rpc_retry_for` (10 minutes), `ingest` stops with code 1, and `IndexerDown` follows.
2. **The node is behind the stored head.** The log shows `the node reports a finalized head below the one in chain_head, which keeps its head`. This happens after a move to a node that is behind. Wait for the node to catch up, or move to another node.
3. **The chain has stopped finalizing.** The poll succeeds and the log shows neither line. Compare the head with another node. When every node agrees, nothing in the indexer needs a change. The jobs go on when the chain does.

## Repair a gap

When the gap check finds a missing block, `ingest` logs one `error` line with `worker`, `missing`, `first_missing`, and the command that repairs it. `bt_gap_blocks` counts the missing blocks, so `BlockGap` fires.

1. Stop `ingest`. `checkpoint set` refuses while `ingest` holds the lock, and exits with code 75.
2. Show the checkpoints.

   ```console
   $ bt-indexer checkpoint show
   WORKER  START          START BLOCK  START TIME            LAST BLOCK  LAST TIME
   prices  block:9490000  9,490,000    2026-11-30T22:20:00Z  9,490,500   2026-12-01T00:00:00Z
   ```

3. Move the job's checkpoint back to the block before `first_missing`. Without `--yes`, the command only says what it would do, and exits with code 1.

   ```console
   $ bt-indexer checkpoint set prices 9490200
   Error: `checkpoint set prices 9490200` moves the checkpoint of prices from block 9490500 back to block 9490200. ...
   $ bt-indexer checkpoint set prices 9490200 --yes
   moved the checkpoint of prices from block 9490500 back to block 9490200. ...
   ```

4. Start `ingest`. The job reads the blocks again from the block after the checkpoint. It writes over the rows it already has without change. `BlockGap` clears at this restart.

`checkpoint set` only moves a job back, and only inside its history. To start a job at a later block, set `jobs.<name>.start` to `block:<number>` and run `checkpoint reset`.

## Clear metadata stored under the wrong spec

An earlier version of `ingest` could store the metadata of a new spec under the spec before it. That happened when a job's setup read a block past a runtime upgrade that the spec table did not hold yet. `ingest` now checks each stored metadata when a read first decodes with its spec, and stops with an error that names the row:

```text
runtime_version stores metadata for spec 488 that declares spec 490. Clear it as docs/operations.md says, and the next run fetches it again
```

1. Stop `ingest`.
2. Clear the metadata of the spec that the message names. The row and its upgrade block stay.

   ```sql
   UPDATE runtime_version SET metadata = NULL WHERE spec_version = 488;
   ```

   To check every row at once, clear the metadata of every spec. `ingest` fetches a spec again the first time a read needs it, with 5 node requests and up to 0.45 MB.

   ```sql
   UPDATE runtime_version SET metadata = NULL;
   ```

3. List the blocks that the wrong metadata decoded. They run from the spec's `first_block` to the `first_block` of the spec after it.

   ```sql
   SELECT spec_version, first_block, lead(first_block) OVER (ORDER BY first_block) AS next_first_block
   FROM runtime_version ORDER BY first_block;
   ```

   A job whose history holds those blocks can hold wrong values for them. Run `bt-indexer checkpoint show`. For each job whose `START BLOCK` is at or below the spec's `next_first_block` and whose `LAST BLOCK` is at or past its `first_block`, move the checkpoint back as in [Repair a gap](#repair-a-gap), to the block before the later of `first_block` and `START BLOCK`. The job reads every block after it again.
4. Start `ingest`.

## Move to a new node URL

`chain.urls` takes exactly one URL. The indexer has no failover between nodes.

1. Stop `ingest` with SIGTERM. It commits the blocks it has read and exits with code 0.
2. Set the new URL.

   ```sh
   export BT_CHAIN__URLS=wss://new-node.example/your-key
   ```

3. Start `ingest`. Each job goes on from its checkpoint.

In compose, set `BT_CHAIN__URLS` in `.env` and run `docker compose --env-file .env -f deploy/compose.yaml up -d ingest`. Compose stops `ingest` and starts it again with the new URL.

If the new node does not answer within `chain.rpc_timeout`, `ingest` exits with code 69 and logs `cannot connect to the node`. If the new node is behind the old one, `ingest` keeps the stored head, logs a warning, and waits until the node catches up. `ChainHeadStale` fires while it waits.

`serve` does not call the node, so it needs no change.

## Back up and restore

Back up with `pg_dump` as the writer. `ingest` can keep running.

```sh
pg_dump --format=custom --file=bt.dump "postgres://bt_writer:...@db.internal:5432/bt"
```

`pg_dump` warns about circular foreign keys in `continuous_agg`. That table belongs to TimescaleDB's catalog, and the restore below handles it.

Restore into a new database as a superuser:

1. Create the database and the roles.

   ```sh
   psql "postgres://postgres@db.internal:5432/postgres" \
     -v writer=bt_writer -v reader=bt_reader -v database=bt_restored -f deploy/roles.sql
   ```

   The roles exist already, so the passwords are not needed. On a new server, set them first, as in [Start from an empty database](#start-from-an-empty-database).

2. Restore. TimescaleDB needs the two calls around `pg_restore`.

   ```sh
   psql "postgres://postgres@db.internal:5432/bt_restored" -c "SELECT timescaledb_pre_restore()"
   pg_restore --dbname="postgres://postgres@db.internal:5432/bt_restored" bt.dump
   psql "postgres://postgres@db.internal:5432/bt_restored" -c "SELECT timescaledb_post_restore()"
   ```

3. Run `roles.sql` again with `database=bt_restored`. It gives the writer every table that the superuser restored.
4. Check the restored database.

   ```console
   $ BT_DATABASE__URL=postgres://bt_writer:...@db.internal:5432/bt_restored bt-indexer migrate
   database is up to date
   $ BT_DATABASE__URL=postgres://bt_writer:...@db.internal:5432/bt_restored bt-indexer checkpoint show
   ```

5. Point `BT_DATABASE__URL` and `BT_DATABASE__READ_URL` at the restored database, and start `ingest` and `serve`. Each job goes on from the checkpoint in the dump.

## Run the stack with Docker Compose

`deploy/compose.yaml` runs the indexer and all it needs except the node: TimescaleDB, `migrate`, `ingest`, `api`, `postgres-exporter`, Prometheus and Grafana. It is for a development machine or a small deployment. It holds no password.

1. Copy `.env.example` to `.env`. Set the node URL and the four passwords. `openssl rand -hex 24` makes a password that needs no escaping in a URL, which the role passwords must not need.

   ```sh
   cp .env.example .env
   ```

2. Start the stack from the repository root.

   ```sh
   BT_GIT_COMMIT=$(git rev-parse --short=12 HEAD) docker compose --env-file .env -f deploy/compose.yaml up -d --wait
   ```

   The first start builds the image `bt-indexer` from the repository, which takes some minutes. `BT_GIT_COMMIT` gives the binary its commit. Without it the build still works, and `bt-indexer --version` prints `commit unknown`.

   An empty password or node URL stops the start before any container runs. The error names one of the empty ones:

   ```console
   $ docker compose --env-file .env -f deploy/compose.yaml up -d
   error while interpolating services.db.environment.DB_WRITER_PASSWORD: required variable DB_WRITER_PASSWORD is missing a value: set DB_WRITER_PASSWORD in .env, as .env.example shows
   ```

   `migrate` runs first and exits. `ingest` and `api` start once it has exited with code 0. When it fails, they do not start, and `docker compose --env-file .env -f deploy/compose.yaml logs migrate` shows why.

3. Check the result.

   ```sh
   docker compose --env-file .env -f deploy/compose.yaml exec ingest bt-indexer status --watch
   curl -s http://127.0.0.1:8080/readyz
   ```

The database reads its three passwords, and Grafana its admin password, only on the first start of their volumes. A later change to `.env` changes nothing in a running stack.

Compose passes `BT_CHAIN__URLS` and `BT_JOBS__<NAME>__START` for each job from `.env` on to `ingest`. A job start counts only the first time a job runs. For any other setting, add the variable to the service in a compose override file.

Four ports are published, all on `127.0.0.1`: the API on 8080, the database on 55432, Prometheus on 9090 and Grafana on 3000. Set `API_PORT`, `DB_PORT`, `PROMETHEUS_PORT` or `GRAFANA_PORT` in `.env` when another program holds a port. `PUBLISH_ADDR` publishes all four on another address. Only set it to an address that a firewall keeps private, or put a reverse proxy in front of the API.

Each service except `migrate` restarts after a crash and after the Docker daemon restarts, unless you stopped it. `docker compose ps` shows `db`, `prometheus` and `grafana` as `healthy` once they answer. `ingest` and `api` have no healthcheck, so read `status` and `/readyz` as in step 3.

To update, pull the new code and start the stack again with `--build`. Without `--build`, compose keeps the image it has.

```sh
git pull
BT_GIT_COMMIT=$(git rev-parse --short=12 HEAD) docker compose --env-file .env -f deploy/compose.yaml up -d --build --wait
```

`migrate` then runs again before the new `ingest` and `api` start. For a contract migration, stop `ingest` and `api` first, as [Upgrade to a release with a migration](#upgrade-to-a-release-with-a-migration) says.

To run the binary on the host against the bundled database, start only the services you want, such as `up -d --wait db prometheus grafana`, and use the two URLs of `.env.example`. The bundled Prometheus scrapes only the services of the stack, so it does not see a process on the host. Point a Prometheus of your own at the host's metrics addresses.

### Move `ingest` and `serve` from the host into the stack

Before this release, the compose file ran only the database, Prometheus and Grafana, and `ingest` and `serve` ran on the host. A plain `up` now also starts `migrate`, `ingest` and `api`. With the host processes still running, the second `ingest` exits with code 75 because the host `ingest` holds the lock, and `api` cannot publish port 8080 while the host `serve` holds it.

1. Stop the `ingest` and `serve` that run on the host.
2. Check that `.env` sets `BT_CHAIN__URLS`, and the `BT_JOBS__<NAME>__START` of each job whose start you changed. `ingest` refuses a start that differs from the stored one.
3. Start the stack.

   ```sh
   BT_GIT_COMMIT=$(git rev-parse --short=12 HEAD) docker compose --env-file .env -f deploy/compose.yaml up -d --wait
   ```

To keep the processes on the host, start only `db prometheus grafana`, as above, and never a plain `up`.


### Update a stack from before the two roles

Before the two roles, `deploy/compose.yaml` set the passwords itself: `bt` for the superuser `bt`, and `admin` for Grafana. Every command connected as the superuser, no writer or reader role existed, and `ingest` and `serve` ran on the host. The new file refuses to start without `.env`. The volumes keep the old passwords and the data.

The first `up` with the new file recreates the three old containers, because their settings changed.

1. Stop the `ingest` and `serve` that run on the host.

2. Create `.env` from `.env.example`. Set the node URL. Give the superuser and Grafana the passwords that the volumes hold, and choose the passwords of the two new roles:

   ```sh
   DB_SUPERUSER_PASSWORD=bt
   DB_WRITER_PASSWORD=...
   DB_READER_PASSWORD=...
   GRAFANA_ADMIN_PASSWORD=admin
   ```

3. Start the database and the dashboards only. `migrate` cannot run yet, because the writer does not exist.

   ```sh
   docker compose --env-file .env -f deploy/compose.yaml up -d --wait db prometheus grafana
   ```

4. Create the two roles. The `db` container holds the two new passwords from `.env`, and `roles.sql` reads them there. The script also gives the writer every table that the superuser created.

   ```sh
   docker compose --env-file .env -f deploy/compose.yaml exec db psql -U bt -d postgres \
     -v writer=bt_writer -v reader=bt_reader -v database=bt -f /bt/roles.sql
   ```

5. Change the password of the superuser and of Grafana. Replace each `...` with a new password, and put the new passwords in `.env`.

   ```sh
   docker compose --env-file .env -f deploy/compose.yaml exec db psql -U bt -d postgres \
     -c "ALTER ROLE bt PASSWORD '...'"
   docker compose --env-file .env -f deploy/compose.yaml exec grafana grafana cli admin reset-admin-password '...'
   ```

6. Start the rest of the stack. `migrate` applies the new migrations as the writer, and then `ingest` and `api` start.

   ```sh
   BT_GIT_COMMIT=$(git rev-parse --short=12 HEAD) docker compose --env-file .env -f deploy/compose.yaml up -d --wait
   ```

   To keep `ingest` and `serve` on the host, start nothing more. Set `BT_DATABASE__URL` to the writer's URL and `BT_DATABASE__READ_URL` to the reader's URL, as `.env.example` shows, and run `bt-indexer migrate` and then the two commands. With the superuser's URL, `migrate` stops and names the role that owns the migrations table.

To change a password later, run `ALTER ROLE ... PASSWORD` as in step 5, put the new password in `.env`, and start the stack again with `up -d`, which recreates the services whose settings changed. A process on the host keeps its open connections until it reconnects.

## Read an exit code

`bt-indexer --help` lists the codes too.

| Code | Meaning | What to do |
|---|---|---|
| 0 | Done, or stopped on a signal in time | Nothing |
| 1 | Failed while it ran, such as a job whose node calls failed for `chain.rpc_retry_for` | Read the `error` line. A supervisor may restart the process |
| 2 | The arguments do not parse | Fix the command line |
| 3 | A stop on a signal was cut off by `shutdown_timeout` or by a second signal | Nothing is lost. The next `ingest` reads the cut-off blocks again. If it happens at each stop, raise `shutdown_timeout` |
| 69 | The start failed: the database, its schema, the node, or the listen address | Check that the database and the node answer, that `migrate` has run, and that the port is free. A restart after a wait may succeed |
| 75 | Another `ingest` holds the lock of the database | Stop the other `ingest`, or wait for it to stop. One database takes one `ingest` |
| 78 | The settings do not load, or contradict what the database holds | Fix the key that the message names. A restart does not help |

To see the version and the commit of a binary:

```console
$ bt-indexer --version
bt-indexer 0.1.0 (commit c2819a6ea27c)
```

`bt_build_info{version, commit}` carries the same values in the metrics of `ingest` and `serve`.
