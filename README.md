# Bittensor indexer

A Rust indexer for the Bittensor chain. `bt-indexer ingest` reads prices, validators, epoch
dividends, validator baskets, and subnet identities from an archive node into TimescaleDB.
`bt-indexer status` shows where each job is. The design is in [docs/design](docs/design)
and the build plan in [docs/plan](docs/plan/README.md).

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
