# Observability

This document lists the traces, logs, metrics, dashboards, and alerts. With them, an operator can answer four questions from Grafana alone. Which block is each job on, and is it backfilling or live? Which stage limits throughput? Is the API answering? Are the numbers it serves still correct?

## Set up tracing once

The `bt-telemetry` crate builds the `tracing` subscriber. The binary calls it once, at the start of `main`.

- **Format.** JSON lines in production (`telemetry.log_format = "json"`). Readable, colored lines in development (`"pretty"`).
- **Filter.** `RUST_LOG` sets it, with the default `info`. The same filter decides which spans reach the OTLP export. Every workspace package is named `bt-<name>` (`bt-chain`, `bt-ingest`, `bt-store`, `bt-api`, and the others, in directories `crates/<name>`), so its library crate is `bt_<name>` and its log targets start with `bt_` ([D32](../decisions.md#d32-name-the-crates-bt-name)). `EnvFilter` matches a directive's target as a prefix of the event's target (`tracing-subscriber-0.3.23/src/filter/env/directive.rs:246`), so `RUST_LOG=info,bt_=debug` turns on the `debug` lines of every crate in the workspace and of no dependency.
- **Levels.** `error` is a fault an operator must fix: a task that stops the process, a gap in a history, a request that answers 500. `warn` is a fault that clears without the operator, or one to look at: a retry, a 503 or 504, a node behind the stored head. `info` is a fact about the run: a start step, a job's progress once a minute, a mode switch. `debug` is per block or per batch.
- **Fields.** One fact is one line. The same thing has the same field name in every crate: `worker` for a job or `head`, `block` for a block number, `spec` for a spec version, and `error` for an error. A number is a JSON number, not a string with a unit.
- **Export.** With `telemetry.otlp_endpoint` set, a `tracing-opentelemetry` layer sends spans to an OpenTelemetry collector. Without it, spans appear only in the logs.

Library crates use `tracing` macros and `#[tracing::instrument]`. They never install a subscriber.

## Log the progress

Each commit logs one `debug` line, `committed a batch`. The first commit of a run, and then the first commit a minute or more after the last `progress` line, also logs one `info` line, `progress`. So `docker compose logs ingest` shows each job's progress with no dashboard, and a job in live mode writes one line a minute and not one per block.

```json
{"level":"INFO","message":"progress","worker":"epochs","mode":"backfill","block":9450000,"head":9491345,"lag":41345,"blocks_per_sec":21.9,"eta_seconds":1888,"blocks":10500,"commits":21}
```

Every value is a number or a fixed word. `block` is the last block committed, `blocks` and `commits` count what the job committed since its last `progress` line, and `eta_seconds` is absent in live mode. The `debug` line has the same fields for one commit, with `first_block` in the place of `blocks` and `commits`.

A job logs one `info` line, `switched mode`, when it switches mode, with `worker`, `was`, `mode`, and `block`. It logs the switch back to backfill the same way.

## Log the start

`ingest` and `serve` each log one `info` line when the logs start, `ingest starting` or `serve starting`, with `version`, `commit`, `command`, and `settings`, the `Debug` output of the loaded config. The node URL and the database URL are `SecretString`s, whose `Debug` output is `[REDACTED]`, so the line holds no key, host, or password.

`ingest` then logs one `info` line per step, in this order:

1. `took the ingest lock`
2. `connected to the database, whose schema version matches`
3. `connected to the node`
4. `read the finalized head`, with `block` and `spec`
5. `started a job`, once per job, with `worker`, `interval_blocks`, `start`, `start_block`, `last_block`, and `mode`. `start` is the `jobs.<name>.start` setting. A job that `jobs.<name>.enabled` turns off logs one line in its place, which says that the job is turned off and does not start

A step that fails ends the start with an error that names it: `cannot take the ingest lock`, `cannot connect to the database`, `cannot check the schema version`, `cannot record which jobs run`, `cannot load the spec table`, `cannot connect to the node`, `cannot read the finalized head`, or `cannot set up <job>`, followed by the cause. `ingest` logs it as its final error.

The head tracker and the metadata store start after step 4. No job is set up before the tracker has published its first head, because the spec table is complete only through a published head. A tracker that fails before it publishes ends the start with its own error. The head row and `bt_chain_finalized_block` therefore appear before any job's setup. The gap check starts after the last job is set up, so that its first check reads the `prices` checkpoint as the setup left it. Setting up a job reads its checkpoint row and the retention policy of its table. On its first run it also creates the row. A `window` start then reads the node to find the first block of the window, and so does a `block:` start of a job whose table has a retention policy. A later setup of a job whose table has a retention policy reads the time of the head, and of its next block when its row holds none, to check that the job does not read blocks that retention drops. Every other setup calls the node for nothing ([ingestion](03-ingestion.md#start-each-job-where-its-setting-says), [restart](03-ingestion.md#restart)).

## Log every failure

A failure that stops the process leaves `error` lines in the log, so the log alone says what stopped and where.

- The first task of the supervisor that fails logs one `error` line before it stops the others. The line has `task` (`head`, `gap_check`, `metadata_store`, `read`, or `write`), `worker` (the job's name, or `head`), and `error`, the error chain. Each node error in the chain names its RPC method, its block, and the JSON-RPC code when the node sent one.

  ```
  level=ERROR task=read worker=validators error="state_call at block 4920350 timed out after 90s" the read stage of validators failed, and every task stops
  ```

- Each task that fails while the others stop logs one `warn` line with the same fields.
- `ingest` and `serve` then log the error that ends them at `error`, as `ingest stopped on an error`, before the logs stop. When that error is the task failure the supervisor already logged, `ingest` logs `ingest stopped, because a task failed` at `info` instead, so the failure is one `error` line. A stop that the shutdown deadline or a second signal cut off ends with `ingest stopped before every task ended` or the same line of `serve`, at `info`, after the warning of the deadline. The exit code says which kind of failure ended the process ([D79](../decisions.md#d79-give-each-kind-of-failure-its-own-exit-code)). Only an error before the logs start, such as a config error, goes to stderr alone.
- A node call or a commit that waits for its next attempt logs one `warn` line per wait after the first, with `worker`, `operation`, `block` (none for the read of the finalized head), `attempt`, and `error`. `operation` is `commit` for a commit. For a node call it is the `BlockSource` method (`finalized_head`, `block_ref`, `code_hash`, or `spec`) when the call can send several requests, and the JSON-RPC method of its one request otherwise (`state_queryStorageAt`, `state_getKeysPaged`, or `state_call`). Each request's own error names its JSON-RPC method.

## Name spans after the work

The span tree follows the runner, so a slow batch shows where it spent its time.

```
batch{worker="epochs" from=9487621 to=9488120}
├── read{block=9487621 spec=490}
│   └── rpc{operation="state_queryStorageAt"}
└── write_batch{rows=1830}
    ├── insert{table="epoch_dividend" rows=1830}
    └── checkpoint{worker="epochs" block=9488120}
```

Every span that handles a block records `block` and `spec` as fields. A log line inside the span then carries both, with no extra code. `#[instrument(skip_all, fields(block = %at.number))]` keeps large arguments out of the span.

At backfill rates, one span per block is too many. Create `read` and `rpc` spans at `debug` level, and `batch` and `write_batch` at `info`. The default filter, `info`, records one span per batch. `RUST_LOG=info,bt_=debug` records the `debug` spans too, which helps in development.

### Trace a request

The API's `TraceLayer` creates one `info` span per request, `request`, with `method`, `route` (the route template, or `unmatched`), and `request_id`, the `x-request-id` the response carries. That is the client's id when it is one value of at most 64 bytes of ASCII letters, digits, `.`, `_` and `-`, and a UUID otherwise. A line that the request logs carries those fields in its `span` object.

```rust
TraceLayer::new_for_http().make_span_with(request_span).on_failure(())
```

A request that fails logs one line, from `ApiError`: a 500 at `error`, with the cause, and a 503 or a 504 at `warn`. A 4xx logs nothing. The layer's own line for a 5xx is off, because it repeated that line at `error` with no cause. Query spans from `crates/store` nest inside the request span, so a slow request shows which query took the time.

## Export these metrics

The `metrics` crate records the values, and `metrics-exporter-prometheus` serves them on `telemetry.metrics_addr`. It defaults to `127.0.0.1:9100`, where `ingest` exports, and `serve` overrides the default to `127.0.0.1:9101`, so both processes can run on one host and neither is reachable from another host until a deployment names an address ([D31](../decisions.md#d31-export-ingest-metrics-on-9100-and-serve-metrics-on-9101)). Every name that the indexer exports has the prefix `bt_`. The Database row also reads the metrics of two custom queries of `postgres_exporter`, which start with `timescaledb_hypertable_` and which [Hypertables](#hypertables) lists. Prometheus scrapes the exporter's own `pg_*` metrics too, and no panel reads them. Every label has a fixed, small set of values. No label holds an account, a hash, or a raw path.

The `worker` label names who made the call or the commit. That is a job, `prices`, `validators`, `epochs`, `baskets`, or `identities`, with `events`, `subnets`, and `positions` in release 2, or `head` for the head tracker's node calls.

The node metrics take `worker` from the `Chain` value that makes the call, because `chain.block_ref(n)` and `job.read(&chain, at)` take no worker argument. `main` builds one `Chain` per job with `chain.for_worker(J::NAME)`, and one for the head tracker with `chain.for_worker("head")`. They share the source, the metadata cache, and the limits behind `Arc` ([D21](../decisions.md#d21-call-the-node-in-two-layers)).

### Progress

These metrics carry the same numbers as the `checkpoint` and `chain_head` tables. [Ingestion](03-ingestion.md#see-where-every-job-is) describes the tables, `bt-indexer status`, and `GET /status`.

| Metric | Type | Labels and meaning |
|---|---|---|
| `bt_chain_finalized_block` | gauge | The finalized head |
| `bt_chain_finalized_timestamp_seconds` | gauge | The chain time of the finalized head, as Unix seconds. `time()` minus it is the age of the head, which grows when the node stops finalizing or falls behind the head stored before |
| `bt_checkpoint_block` | gauge | `worker`. The checkpoint's `last_block` |
| `bt_start_block` | gauge | `worker`. The checkpoint's `start_block`, where the job's history starts |
| `bt_lag_blocks` | gauge | `worker`. The newest block that the job's schedule selects at or below the finalized head, minus `last_block` |
| `bt_worker_mode` | gauge | `worker`, `mode` (`backfill` or `live`). 1 for the current mode, 0 for the other |
| `bt_last_commit_timestamp_seconds` | gauge | `worker`. Wall-clock time of the last commit |
| `bt_blocks_advanced_total` | counter | `worker`. The chain blocks the checkpoint moved over at each commit, whether the schedule selects them or not |
| `bt_blocks_committed_total` | counter | `worker`. The blocks whose rows the job read and committed. A `validators` snapshot is 1 block, where it advances the checkpoint by 100 |
| `bt_job_interval_blocks` | gauge | `worker`. The schedule interval in blocks, which is 1 for `prices` and `epochs`, 100 for `validators` and `identities`, and 500 for `baskets`. Set when the job starts |
| `bt_job_concurrency` | gauge | `worker`. The blocks the job reads at once. Set when the job starts, and again for each range the read stage reads, so it follows the mode |
| `bt_runtime_spec_version` | gauge | The spec of the state of the finalized head, set each time the head tracker publishes a head |
| `bt_runtime_shape_changes_total` | counter | Items the jobs read or decode whose shape differs between a newly stored metadata and the stored one of the spec below it. Each also logs a warning |
| `bt_gap_blocks` | gauge | `worker`. Missing blocks the hourly gap check found below the checkpoint since `ingest` started. It should always be 0 |
| `bt_job_retrying` | gauge | `worker`, a job's name or `head`. 1 while at least one node call or commit of the worker waits for its next attempt after a retryable error, and 0 otherwise |

`bt_lag_blocks` counts from the newest block the schedule selects, not from the raw head. A `validators` job that has committed block 9,491,300 at head 9,491,345 has a lag of 0, because its next block is 9,491,400. Without that rule, a 100-block job would show a lag between 0 and 99 in steady state, and `IndexerLagging` would fire every cycle.

`bt_blocks_advanced_total` counts chain blocks, whether the schedule selects them or not, so its rate has the same unit as the lag. ETA is lag divided by that rate. `bt_blocks_committed_total` counts the blocks the job read, so its rate is the work the job does.

At start, each job sets `bt_last_commit_timestamp_seconds` from its checkpoint row's `updated_at`, not from the start time. A restart therefore does not reset the age, and a process that crashes and restarts in a loop still fires `IndexerStalled`.

### Build

| Metric | Type | Labels and meaning |
|---|---|---|
| `bt_build_info` | gauge | `version`, the crate version, and `commit`, the git commit the binary was built from or `unknown`. Always 1. `ingest` and `serve` set it at their start |

### Runner

| Metric | Type | Labels |
|---|---|---|
| `bt_pipeline_stage_busy_seconds` | histogram | `worker`, `stage` (`read` or `write`) |
| `bt_pipeline_send_wait_seconds` | histogram | `worker`, `stage` (`read`) |
| `bt_batch_rows` | histogram | `table`. The rows that one write of a batch changed in the table, as PostgreSQL counts them. A row that `ON CONFLICT DO NOTHING` skipped does not count |
| `bt_batch_commit_seconds` | histogram | `worker`. The time of one batch's commit, its retries included |

Each stage's time splits into three parts. The read stage is busy while it waits for the next ordered read to finish, waits on send while the channel to the writer is full, and is idle while it waits for a new head. The writer is busy from the moment it takes a batch to the end of its commit, and idle while it waits on its channel. Each wait is one observation, so `rate(…_sum[5m])` of each histogram is the fraction of time in that state, between 0 and 1.

### Node and database

| Metric | Type | Labels |
|---|---|---|
| `bt_rpc_requests_total` | counter | `worker`, `method`, `outcome` (`ok`, `retry`, `timeout`, or `error`) |
| `bt_rpc_request_seconds` | histogram | `worker`, `method` |
| `bt_rpc_in_flight` | gauge | `worker` |
| `bt_rpc_permit_wait_seconds` | histogram | `worker` |
| `bt_rpc_disconnects_total` | counter | none. `Chain::new` creates it at 0, and the request gate adds one for each request that ends in `ChainError::Disconnected`, one per request in flight when the socket dropped. A reconnect with no call in flight is not counted, because subxt exposes no reconnect counter or callback |
| `bt_db_pool_connections` | gauge | `pool` (`ingest`, or `api` and `ops` for the two pools of `serve`), `state` (`idle` or `used`). Read from the pool every 5 s |

Each session names its process in `application_name`, such as `bt-indexer ingest` or `bt-indexer serve ops`, so `pg_stat_activity` and the `pg_*` metrics of `postgres_exporter` can be split by process ([storage](04-storage.md#name-each-session-and-turn-telemetry-off)).

No metric times each query. sqlx has no hook that runs around a query with a name the code chose, so a `bt_db_query_seconds{query}` would need a wrapper around each of the repository's queries by hand. `bt_batch_commit_seconds` times the writes, and the span of each API request holds the time of its queries.

`bt_rpc_in_flight` and `bt_rpc_permit_wait_seconds` carry `worker`, so the dashboard shows which job is making calls and which one waits. `bt_rpc_permit_wait_seconds` covers the whole wait in front of a node request, first for a `chain.rpc_max_in_flight` permit (default 16) and then for a token from the `chain.rpc_max_per_second` bucket (default 120), as [D23](../decisions.md#d23-cap-the-call-rate-with-a-one-token-bucket-not-only-the-calls-in-flight) sets them. In a test capped at 1 call a second, the second call's wait read 1 s. That wait is outside `chain.rpc_timeout`, which covers the call only. A timed-out call is recorded with `outcome="timeout"` and its full duration, so a hung node shows up in the latency histogram.

`bt_rpc_in_flight` counts calls in progress, not permits held. A permit that the semaphore has granted to a waiter that no task polls does not show in it, and neither does a permit held across the send to the writer. In a test with 8 permits, a job whose reads were not spawned showed 2 calls in flight while it held 6 permits, and a job that held its permits across the send showed 0 while it held all 8. The runner spawns every read so that no permit is lost this way.

The starvation test in [quality](09-quality.md#prove-that-a-stalled-writer-does-not-starve-other-jobs) therefore checks the other job's rate and the free permit count as well as this gauge. Under a rate cap the rate alone can hide lost permits, which only the free permit count shows.

### API

| Metric | Type | Labels |
|---|---|---|
| `bt_http_requests_total` | counter | `route`, `method`, `status` |
| `bt_http_request_seconds` | histogram | `route`, `method` |
| `bt_api_cache_answers_total` | counter | `outcome`. `miss` for a 200 whose request read the rows and encoded them, `hit` for a 200 whose body was kept or was being encoded by another request. A 304 counts in neither, and shows as `status="304"` in `bt_http_requests_total` |
| `bt_api_cache_bytes` | gauge | The bytes that the kept bodies count against `api.response_cache_bytes`, set at each 200 of a data route |
| `bt_api_ready` | gauge | 1 when `/readyz` would answer 200, 0 otherwise. The API recomputes it every 10 s |
| `bt_history_seconds` | gauge | `worker`. The chain time from the first block the job committed to its last, the `history_seconds` of `GET /status`. The API sets it every 10 s from the `checkpoint` table. A job that has committed nothing has no series |

`route` is the matched route template, such as `/v1/subnets/{netuid}/stakes`, or `unmatched` when no route matched. Shed requests count as `status="503"` on their route. The exporter renders these names and labels as listed.

The exporter sets explicit buckets for every histogram whose name ends in `_seconds`, and for `bt_batch_rows`. Without set buckets, `metrics-exporter-prometheus` 0.18.3 renders a histogram as a Prometheus summary, with quantile series only. A summary's quantiles cannot be summed across labels or instances, and `ApiLatency` reads the `_bucket` series of `bt_http_request_seconds`.

```rust
PrometheusBuilder::new()
    .set_buckets_for_metric(Matcher::Suffix("_seconds".into()), &[0.005, 0.025, 0.1, 0.5, 1.0, 2.5, 10.0, 30.0, 90.0, 300.0, 600.0])?
    .set_buckets_for_metric(Matcher::Full("bt_batch_rows".into()), &[0.0, 10.0, 100.0, 1_000.0, 10_000.0, 100_000.0, 1_000_000.0])
```

The second bounds reach `chain.rpc_timeout` (90 s) and the 10 minutes a node call is retried. A rule that reads another histogram by `_bucket`, such as `bt_position_drift_alpha` in release 2, needs its own `set_buckets_for_metric` call with a bucket at the bound that rule uses.

The test `a_short_run_exports_every_documented_metric_and_no_other` in `crates/indexer` starts `ingest` against recorded blocks and a test database, serves one API request, and compares the names that the exporter renders with the names in the tables above, release 2 left out. A metric that the code adds or drops without this document fails it.

### Hypertables

`postgres_exporter` runs the queries of `deploy/postgres-exporter/queries.yaml` as `bt_reader` at each scrape. Each metric is named after its query and its column. Each has the label `hypertable`, the name of a hypertable, which is one of a fixed, small set: four tables today. The exporter adds `server`, the database's host and port.

| Metric | Type | Meaning |
|---|---|---|
| `timescaledb_hypertable_size_table_bytes` | gauge | Bytes of the rows of every chunk, from `hypertable_detailed_size` |
| `timescaledb_hypertable_size_index_bytes` | gauge | Bytes of the indexes of every chunk |
| `timescaledb_hypertable_size_toast_bytes` | gauge | Bytes of the TOAST tables of every chunk |
| `timescaledb_hypertable_size_total_bytes` | gauge | Bytes of the hypertable on disk, the sum of the three |
| `timescaledb_hypertable_compression_chunks` | gauge | Chunks of a hypertable with compression on, from `hypertable_compression_stats` |
| `timescaledb_hypertable_compression_compressed_chunks` | gauge | Chunks that are compressed |
| `timescaledb_hypertable_compression_before_bytes` | gauge | Bytes of the compressed chunks before compression. NaN until a chunk is compressed |
| `timescaledb_hypertable_compression_after_bytes` | gauge | Bytes of the compressed chunks after compression. NaN until a chunk is compressed |

A hypertable without compression, such as `basket_snapshot`, has no `timescaledb_hypertable_compression_` series. The names do not start with `bt_`, because the indexer does not export them. The test `the_documented_exporter_metrics_are_those_of_its_queries` in `crates/indexer` compares this table with the queries file.

### Release 2

| Metric | Type | Labels |
|---|---|---|
| `bt_events_decoded_total` | counter | `pallet`, `variant` |
| `bt_reconcile_open_requests` | gauge | |
| `bt_position_drift_alpha` | histogram | The absolute drift per settle, in whole alpha. The folder stores drift in raw units of 10^-9 alpha and divides by 10^9 for this metric |
| `bt_positions_settled_total` | counter | `outcome` (`match` or `corrected`) |

## Provision the dashboards from files

Grafana loads its data source and its dashboards from `deploy/grafana/provisioning/` at start. The dashboard JSON lives in the repository, so `docker compose up` shows the dashboards with no clicks, and a change to a panel is a reviewed diff.

One dashboard, `deploy/grafana/dashboards/indexer.json`, has five rows.

1. **Progress.** One stat panel per job, and the age of the finalized head, described below.
2. **Runner.** The fraction of time each stage is busy, the fraction of time each read stage waits to send, and the blocks each job reads at once.
3. **API.** Requests per second by route, errors per second by status, and p50 and p99 latency by route.
4. **Node.** Requests per second by method and outcome, p99 latency by method, calls in flight per job, and `bt_job_retrying` with the rate of disconnects.
5. **Database.** Pool connections by pool and state, p99 commit time per job, rows per batch by table, the size of each hypertable, and the compression ratio of each hypertable with compression on.

The test `every_dashboard_panel_queries_documented_metrics` in `crates/indexer` checks that each panel has the Prometheus data source and a query, and that each query reads only metrics that this document lists, or alerts that `alerts.yaml` defines. A panel labels its series by route template, worker, table, pool, or hypertable, and never by an account, a hash, or a raw path.

The compression ratio is `timescaledb_hypertable_compression_before_bytes / (timescaledb_hypertable_compression_after_bytes > 0)`. It covers the compressed chunks only. Before a hypertable's first chunk is compressed, both byte counts are NaN, the comparison drops the series, and the panel shows no data instead of a wrong number.

### The Progress row shows every job at a glance

The Progress row has one stat panel per job, and one panel with the age of the finalized head, `time() - bt_chain_finalized_timestamp_seconds`. Each job panel shows six values, from these expressions.

| Value | Expression |
|---|---|
| Block | `bt_checkpoint_block{worker="$w"}` |
| Mode | `bt_worker_mode{worker="$w", mode="live"}`, mapped to `live` for 1 and `backfill` for 0 |
| Lag | `bt_lag_blocks{worker="$w"}` |
| Percent done | `100 - 100 * bt_lag_blocks / clamp_min(bt_checkpoint_block + bt_lag_blocks - bt_start_block, 1)` for `worker="$w"`. A job with no lag is at 100, also when it has committed only its first block |
| ETA | `bt_lag_blocks / rate(bt_blocks_advanced_total[5m])` for `worker="$w"` |
| Alert | `max(ALERTS{alertname=~"IndexerStalled|IndexerLagging", alertstate="firing", worker="$w"}) or vector(0)`, mapped to `firing` for 1 and `none` for 0 |

Two colours follow the alerts. A job panel's `Alert` value turns red while `IndexerStalled` or `IndexerLagging` fires for its job. Prometheus keeps each firing alert as the series `ALERTS`, with the labels of the alert, so the panel reads the alert itself and not a copy of its threshold. The head age turns red above 300 s, the threshold of `ChainHeadStale`. The other values have no colour.

`bt-indexer status` is the reference for percent done. It follows [D20](../decisions.md#d20-measure-lag-and-readiness-against-the-schedule), which gives 100 when the divisor is not positive, as it is for a job that has committed exactly its first snapshot with no lag. The panel's expression clamps that divisor to 1 and shows 0 % in that case.

## Find the slow stage

The runner for each job has three stages. They are the reads, the writer, and the node behind the reads. The limit is the stage that is busy close to 100% of the time while the stage after it does not block it. Start at the writer and walk backwards. Each rule names one cause.

1. If `rate(bt_pipeline_stage_busy_seconds_sum{stage="write"}[5m])` is close to 1, the writer is the limit. The database is the cause. Raise the batch size or make the inserts faster.
2. Otherwise, if `rate(bt_pipeline_stage_busy_seconds_sum{stage="read"}[5m])` is close to 1 and `rate(bt_pipeline_send_wait_seconds_sum[5m])` is close to 0, the reads are the limit. Find the cause inside the reads.
   1. If `bt_rpc_permit_wait_seconds` is high for the job, a global RPC cap is the limit. When `sum(rate(bt_rpc_requests_total[1m]))` sits at `chain.rpc_max_per_second`, the rate cap is the limit. Otherwise `chain.rpc_max_in_flight` is. Raise either only if the node can take more. The keyed archive node allowed 200 calls a second per key, and 133 calls a second ran clean for 60 s, measured on 2026-11-12 ([D23](../decisions.md#d23-cap-the-call-rate-with-a-one-token-bucket-not-only-the-calls-in-flight)).
   2. If permit wait is 0 and `bt_rpc_in_flight{worker}` equals `bt_job_concurrency{worker}`, the job's own concurrency is the limit. Raise `concurrency` for that job.
   3. If permit wait is 0 and `bt_rpc_in_flight{worker}` stays below `bt_job_concurrency{worker}`, the node's latency is the limit. Check `bt_rpc_request_seconds` for the slow method.
3. Otherwise, both stages are mostly idle. The job is live and waits for the chain. Nothing needs tuning.

Rule 2 never fires when rule 1 does. The read stage waits on send only when the channel to the writer is full, and the channel fills only while the writer is busy.

Change one setting at a time, and compare blocks per second over at least 10 minutes before and after.

## Alert on symptoms

Prometheus loads the rules from `deploy/prometheus/alerts.yaml`, which `prometheus.yml` names and `deploy/compose.yaml` mounts. The scrape configuration names the ingest process `bt-ingest` and the API process `bt-api`. `deploy/prometheus/alerts.test.yaml` holds one `promtool test rules` case per alert, which shows that it fires on a failing series and stays silent on a healthy one, and CI runs it with the Prometheus image that compose pins. The test `every_alert_reads_documented_metrics` in `crates/indexer` checks that each rule reads only metrics that this document lists. Each rule has a `runbook_url` annotation that links to its section of [Respond to an alert](../operations.md#respond-to-an-alert), and `scripts/check-runbook.sh`, which CI runs, fails when an alert has no section or no link to it. No rule is routed to a receiver yet. The operations guide says what an operator adds for that.

| Alert | Expression | For | Severity |
|---|---|---|---|
| `IndexerDown` | `up{job="bt-ingest"} == 0` | 2m | page |
| `IndexerStalled` | `time() - bt_last_commit_timestamp_seconds > clamp_min(5 * 12 * bt_job_interval_blocks, 120)` | 1m | page |
| `IndexerLagging` | `bt_lag_blocks > 50 and on(worker) bt_worker_mode{mode="live"} == 1` | 5m | page |
| `ApiNotReady` | `bt_api_ready == 0 or up{job="bt-api"} == 0` | 5m | page |
| `ApiErrorRate` | `sum(rate(bt_http_requests_total{status=~"5..", status!="503"}[5m])) / sum(rate(bt_http_requests_total[5m])) > 0.01` | 5m | page |
| `ApiOverloaded` | `sum(rate(bt_http_requests_total{status="503", route!="/readyz"}[5m])) / sum(rate(bt_http_requests_total[5m])) > 0.01` | 10m | ticket |
| `BlockGap` | `bt_gap_blocks > 0` | 0m | ticket |
| `ApiLatency` | `histogram_quantile(0.99, sum by (le, route) (rate(bt_http_request_seconds_bucket[5m]))) > 1` | 10m | ticket |
| `ChainHeadStale` | `time() - bt_chain_finalized_timestamp_seconds > 300` | 2m | ticket |
| `PositionDriftHigh` (release 2) | `1 - sum(increase(bt_position_drift_alpha_bucket{le="1"}[1d])) / sum(increase(bt_position_drift_alpha_count[1d])) > 0.01` | 1h | ticket |

- **`IndexerDown`** covers a process that has exited. Prometheus cannot scrape its metrics, so no lag or staleness rule can fire for it.
- **`IndexerStalled`** fires per worker when the last commit is older than five schedule intervals at 12 s per block, and never sooner than 120 s. That is 120 s for `prices` and `epochs`, 6,000 s for `validators` and `identities`, and 30,000 s for `baskets`. It covers every worker, including `positions` in release 2. It also covers a crash loop, because the commit age survives a restart, and a decode error, because that error stops the process before it commits.
- **`IndexerLagging`** fires only for a job in live mode. A job in backfill is far behind by design. A 100-block job's lag jumps to 100 at each scheduled block, so the alert stays quiet only if that snapshot commits within 5 minutes. A `validators` snapshot took 131 s at 8 in flight and 451 s at 1.
- **`ApiNotReady`** fires when `/readyz` has been false for 5 minutes, or when the API process is down. [API](05-api.md#report-readiness-apart-from-history) defines readiness: the database answers, it holds the migrations of the binary and no later one but additive ones, and every job follows the head. A short history does not fire it. `bt_history_seconds` shows that, and no alert reads it, because a start at the head is a setting and not a fault.
- **`ApiErrorRate`** counts every 5xx except 503. A 503 is the API protecting itself, by shedding load or by reporting the database unavailable, so it is not a fault in the code.
- **`ApiOverloaded`** counts the 503 responses of every route except `/readyz`, whose 503 means not ready and belongs to `ApiNotReady`. It also counts a `/status` request over the limit of one at a time. Sustained shedding means the API needs more capacity, which is work for the next day and not a page. A database that is down pages through `ApiNotReady`.
- **`ChainHeadStale`** fires when the finalized head is more than 5 minutes old by chain time, which is 25 blocks. The node has stopped finalizing, or it is behind the head stored before. Every live job then stops too, and `IndexerStalled` pages for it. This alert names the node as the cause.
- **`PositionDriftHigh`** fires when more than 1% of the settles in the last day corrected a position by more than 1 alpha. The bucket `le="1"` is 1 whole alpha, because the metric divides the stored raw drift by 10^9. It checks correctness, not uptime. The 1% threshold is a starting value. Ordinary growth from emissions shows up as drift too, so set the threshold from a week of measured normal drift.
