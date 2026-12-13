# Storage

The indexer uses one PostgreSQL 17 database with the TimescaleDB extension. This document explains which kind of table holds which kind of data, gives the schema for both releases, and estimates the size.

The schema below runs on TimescaleDB 2.31.0 on PostgreSQL 17.11, from the image tag `timescale/timescaledb:2.31.0-pg17`, with sqlx 0.8.6, bigdecimal 0.4.11 and chrono 0.4.45. Every environment pins that image by digest, as `timescale/timescaledb@sha256:b56a3f51991df1f79d0c1a0841cad5c5fa8058fdd6a3ee6886394a6d4c174538` ([D16](../decisions.md#d16-set-the-stores-rules-for-migrations-writes-and-tests)).

## Match the table kind to the data

The data falls into four kinds. Each kind gets the storage that fits how the API reads it.

| Data | Example | How the API reads it | Storage |
|---|---|---|---|
| Current state | `validator`, `subnet`, `subnet_identity`, `stake_yield`, `yield_span`, `position` | One row by key, or the top N by a column | Plain table with B-tree indexes |
| Measurements over time | `subnet_price`, `subnet_epoch`, `epoch_dividend`, `basket_snapshot` | A time range for one subnet or hotkey | Hypertable on `ts`, with a retention policy for windowed jobs |
| Facts over time (release 2) | `staking_action`, `transfer`, `basket_flow` | Rows for one account, newest first, a page at a time | Hypertable on `ts`, with indexes on the account columns |
| Aggregates (release 2) | OHLC candles, daily holder counts | A time range at one resolution | Continuous aggregate, or a table that a job fills |

A hypertable is a TimescaleDB table split into chunks by time. A query for one week reads only the chunks for that week. A window of the API is bounded by `ts` below, which picks its chunks, and by block number above, at the job's checkpoint. [D76](../decisions.md#d76-keep-the-fact-tables-partitioned-by-ts-and-bound-a-window-by-block-number-where-the-jobs-history-is-in-blocks) says why the tables stay partitioned by `ts`, and what would change that. A compressed chunk stores each column separately and takes about a tenth of the space, according to TimescaleDB's documentation. Segmenting by `netuid` keeps each subnet's rows together, so a query for one subnet decompresses only that subnet's rows.

A continuous aggregate is a materialized view that TimescaleDB refreshes on a schedule, and only for the chunks that changed. Candles for one subnet over a year then read 365 daily rows, not 2.6 million price points.

### Why one database

TimescaleDB is still PostgreSQL. `sqlx` checks every query against it at compile time, one backup covers all the data, and one transaction can write a fact and the checkpoint that covers it. A column store such as ClickHouse would scan faster, but it adds a second system to run, back up, and keep consistent with PostgreSQL. At the size estimated below, PostgreSQL with compression is enough. The [decisions log](../decisions.md#d15-one-postgresql-database-with-timescaledb) records the trade.

No table and no second system holds responses. The API keeps the encoded bodies of its answers in its own memory, keyed by the checkpoints they were computed from ([D50](../decisions.md#d50-tag-each-answer-with-the-commits-it-was-computed-from-and-keep-its-encoded-bodies)).

## Store values in exact types

| Value | Column type | Rule |
|---|---|---|
| Rao and alpha amounts that fit `u64` | `BIGINT` with `CHECK (x >= 0)` | `u64` on chain. Total TAO supply is 2.1 × 10^16 rao, below the `i64` limit of 9.2 × 10^18. The store converts with `i64::try_from` and returns `StoreError::Overflow` on failure. It never uses `as` |
| Signed amounts, such as drift and flow | `BIGINT` | |
| `u128` values and fixed-point raw bits (`I96F32`, `I64F64`) | `NUMERIC(39,0)` | The raw integer. The API converts it. The writer needs sqlx's `bigdecimal` feature for this type. The API can read it as `col::text` and `str::parse::<u128>` without that feature |
| Prices | `BIGINT` | Rao per whole alpha |
| Accounts | `BYTEA` with `CHECK (length(x) = 32)` | The raw public key. The API renders SS58 with prefix 42 |
| Hashes | `BYTEA` with `CHECK (length(x) = 32)` | |
| Block numbers | `INTEGER` | `u32` on chain, so `i32` lasts until block 2.1 × 10^9 |
| Netuid | `INTEGER` with `CHECK (netuid BETWEEN 0 AND 65535)` | `u16` on chain. `INTEGER` holds every `u16`, so no netuid overflows |
| Raw `u16` values, such as a take | `INTEGER` with `CHECK (x BETWEEN 0 AND 65535)` | |
| Time | `TIMESTAMPTZ` | From `Timestamp.Now` in the block |

Accounts are stored as bytes, not SS58 strings. A 32-byte key takes less space and indexes faster than a 48-character string. One account also has only one byte form, while one key can render as several SS58 strings under different prefixes.

No column holds a floating-point amount. The API computes ratios and APYs in `float8` at query time and never writes them back.

### Map each column to one Rust type

These bindings round-trip through `sqlx::query!` for every release 1 table, nulls and signed `NUMERIC` included.

| Column type | Rust type | Conversion |
|---|---|---|
| `TIMESTAMPTZ` | `chrono::DateTime<Utc>` | Array parameter `$n::timestamptz[]` |
| `INTEGER` | `i32` | Block numbers with `i32::try_from(u32)`. Netuid and take with `i32::from(u16)` |
| `BIGINT` | `i64` | `i64::try_from(u64)`, with `StoreError::Overflow` on failure |
| `NUMERIC(39,0)` | `bigdecimal::BigDecimal` | Write with `BigDecimal::from(u128)` or `BigDecimal::from(i128)`. Read with `is_integer()`, then `to_u128()` or `to_i128()` |
| `BYTEA` | `Vec<u8>` | `Vec<[u8; 32]>` also binds to `bytea[]` |
| `REAL` | `f32` | Only `checkpoint.blocks_per_sec` |
| Enum type (release 2) | Rust enum | `#[derive(sqlx::Type)] #[sqlx(type_name = "staking_kind", rename_all = "snake_case")]` |

`NUMERIC(39,0)` holds 0, 1, `u64::MAX` and `u128::MAX`. A value of 10^39 fails with SQLSTATE 22003. A fraction such as 2.5 is stored as 3 with no error, so the store binds only values built from an integer type, never from a parsed decimal.

All release 1 queries use `sqlx::query!` and friends, checked against a committed `.sqlx/` cache. `cargo sqlx prepare --check` and a build with `SQLX_OFFLINE=true` work from that cache, and the build fails without it.

### Write batches with UNNEST

Writers insert a batch with `INSERT ... SELECT * FROM UNNEST($1::bytea[], $2::integer[], ...)`. `query!` infers each array parameter as non-null, so a nullable column needs `&v as &[Option<T>]` or an `as _` override, or the build fails. `as _` turns off that column's compile-time check. Two columns of the same type, such as `coldkey` and `hotkey`, can also be swapped without a compile error. `UNNEST` also accepts arrays of unequal length, and a `NULL` reaches the column. A `NOT NULL` column then fails with 23502, but a nullable column takes the `NULL` silently. Three rules close these gaps.

- One function per table builds every column array of a batch from the row structs, such as `fn columns(rows: &[StakingActionRow]) -> StakingActionCols`. No other code builds the arrays.
- That function asserts that every array it returns has the same length.
- Each batch table has a round-trip test. It writes rows with a distinct value in every column, nulls included, reads them back, and compares them.

In a test of 500 blocks × 129 rows (64,500 rows), one `UNNEST` plus the checkpoint update committed in 1.21 to 1.32 s in local Docker with a debug build. In the same test, one block of 129 rows took about 4.9 ms. Both were measured on 2026-11-12.

## Release 1 schema

The migrations in `crates/store/migrations/` are the source of truth. This section gives every release 1 table in full.

### Pipeline state

Migration `0001` starts by creating the extension. A database made from `template0` has no TimescaleDB, and every later `create_hypertable` call would fail. The compose image hides this, because it installs the extension in its default database.

```sql
CREATE EXTENSION IF NOT EXISTS timescaledb;

CREATE TABLE runtime_version (
    spec_version  INTEGER PRIMARY KEY,
    first_block   INTEGER NOT NULL UNIQUE,
    metadata      BYTEA,
    fetched_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE checkpoint (
    worker          TEXT PRIMARY KEY,
    start_setting   TEXT,
    start_block     INTEGER NOT NULL,
    start_block_ts  TIMESTAMPTZ,
    last_block      INTEGER NOT NULL,
    last_block_ts   TIMESTAMPTZ,
    target_block    INTEGER,
    blocks_per_sec  REAL NOT NULL,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (start_block <= last_block + 1)
);

CREATE TABLE chain_head (
    id               INTEGER PRIMARY KEY CHECK (id = 1),
    finalized_block  INTEGER NOT NULL,
    finalized_ts     TIMESTAMPTZ NOT NULL,
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE job (
    worker      TEXT PRIMARY KEY,
    enabled     BOOLEAN NOT NULL,
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
```

`runtime_version.first_block` is the upgrade block, the first block whose state reports the spec. The spec executes from `first_block + 1` ([D8](../decisions.md#d8-find-the-spec-table-by-bisection-over-code-and-persist-only-the-specs-a-job-window-touches)). [Chain data](02-chain-data.md#give-subxt-the-spec-and-metadata) explains how the decoder uses it. The insert names its conflict column, `ON CONFLICT (spec_version) DO NOTHING`. A bare `ON CONFLICT DO NOTHING` also swallows a second spec at an existing `first_block` without an error.

`runtime_version` is the spec table of a run. A row is stored when its upgrade is found, with no metadata. `metadata` is set once, when a read first decodes with the spec, and `fetched_at` is then set to that time. Migration `0009` drops the `NOT NULL` of `metadata`, and migration `0015` drops `checkpoint.mode`, which follows from `last_block` and the head ([D70](../decisions.md#d70-derive-a-jobs-mode-and-use-one-rule-for-a-job-that-is-behind)). The DDL above shows the tables after both ([chain data](02-chain-data.md#keep-the-spec-table-in-the-database-and-learn-an-upgrade-from-the-head)).

A job creates its `checkpoint` row on its first run. The first row holds `last_block = start_block − 1`, the block its reads go on after, `blocks_per_sec = 0`, and `NULL` in `start_block_ts`, `last_block_ts`, and `target_block`, which have no value before a commit. It is inserted with `ON CONFLICT (worker) DO NOTHING`. A restart then inserts nothing and leaves `start_block` unchanged ([D16](../decisions.md#d16-set-the-stores-rules-for-migrations-writes-and-tests)). `checkpoint set` sets `last_block_ts` to `NULL` too, because the time of the block it moves to is not stored. A `checkpoint set` to the block before `start_block` leaves nothing committed, so it also sets `target_block` and `start_block_ts` to `NULL`, as a new row holds them, and the next commit sets the start time again. Migration `0016` turned the placeholders that rows held before it, `to_timestamp(0)` and the block before `start_block`, into `NULL`, and the DDL above shows the table after it. In Rust, `Checkpoint::committed` is `None` while `last_block` is below `start_block`, and `last_block_ts` and `target_block` are `Option`s. [Ingestion](03-ingestion.md#see-where-every-job-is) describes every column.

`start_setting` is the text of the `jobs.<name>.start` value that the row was created with, such as `window:31d`. Migration `0010` adds it. A row from before the migration holds `NULL` and takes the configured value at the next start of `ingest`. `ingest` refuses to start a job whose configured value differs from the stored one ([ingestion](03-ingestion.md#start-each-job-where-its-setting-says)).

`job` holds one row per job, written by `ingest` at each start from `jobs.<name>.enabled`. Migration `0010` adds it too. `serve` and `bt-indexer status` read it to know which jobs do not run, because they do not load the settings of `ingest`. A job with no row counts as enabled.

`start_block_ts` is the chain time of the first block the job committed. Migration `0008` adds it, and the DDL above shows the table after that migration. It is `NULL` until the job's first commit, which sets it to the time of the first block of that commit. No later commit changes it, unless the row has none. Migration `0008` leaves it `NULL` for a job that had committed blocks but kept no row at or after its `start_block`, and the next commit then sets it to the time of its first block. That time is later than the true start, so the span of a yield is shorter than the truth and never longer. The API starts the span of a yield no earlier than this time ([analytics](08-analytics.md#the-covered-span)), so it must tell a job with a short history from a subnet that is new.

A row that existed before migration `0008` has committed blocks whose times the row never held. The migration gives such a row of `prices`, `epochs`, or `baskets` the time of the earliest row the job stored at or after its `start_block`. That time is never before the time of the start block, so it never claims history the job does not have. It is later than the start block's time by the blocks up to the job's first row, which is a few blocks for `epochs` on a chain with more than 100 subnets. A row of `validators` or `identities` keeps `NULL`, because those jobs store no rows over time and no value reads their start time.

### Prices

```sql
CREATE TABLE subnet_price (
    ts               TIMESTAMPTZ NOT NULL,
    block_number     INTEGER NOT NULL,
    netuid           INTEGER NOT NULL CHECK (netuid BETWEEN 1 AND 65535),
    price            BIGINT NOT NULL CHECK (price >= 0),
    tao_reserve      BIGINT NOT NULL CHECK (tao_reserve >= 0),
    alpha_reserve    BIGINT NOT NULL CHECK (alpha_reserve >= 0),
    alpha_out        BIGINT NOT NULL CHECK (alpha_out >= 0),
    lifetime_volume  NUMERIC(39,0) NOT NULL CHECK (lifetime_volume >= 0),
    PRIMARY KEY (netuid, ts)
);
SELECT create_hypertable('subnet_price', 'ts', chunk_time_interval => INTERVAL '1 day');
ALTER TABLE subnet_price SET (
    timescaledb.compress,
    timescaledb.compress_segmentby = 'netuid',
    timescaledb.compress_orderby = 'ts DESC'
);
SELECT add_compression_policy('subnet_price', INTERVAL '2 days');
SELECT add_retention_policy('subnet_price', INTERVAL '4 days');
```

`price` is rao per whole alpha. `tao_reserve` is `SubnetTAO` plus `SubnetTaoProvided`, and `alpha_reserve` is `SubnetAlphaIn` plus `SubnetAlphaInProvided`. The provided terms exist only in specs 290 to 422. The sum has no provided term when the spec that executed the block does not declare those items, which holds for every spec release 1 reads (475 to 490). An item that the metadata in use does not declare is absent. The two provided items are optional ([D6](../decisions.md#d6-decode-storage-and-events-with-the-executing-spec-and-runtime-apis-with-the-blocks-own-spec)), so their absence only drops the provided term. A subnet whose `SubnetTAO` or `SubnetAlphaIn` is not declared gets no row. A declared item with no stored key reads as its metadata default. Our code applies that default on the raw decode path, as shown for `Delegates`. [D6](../decisions.md#d6-decode-storage-and-events-with-the-executing-spec-and-runtime-apis-with-the-blocks-own-spec) and [chain data](02-chain-data.md#storage-items-and-runtime-apis) give the rule. `lifetime_volume` is the `u128` `SubnetVolume` counter. Root has no rows, so `netuid` starts at 1. `current_alpha_price_all` returns root at 10^9, and the job drops that entry.

TimescaleDB requires the time column in every unique index, so `ts` is part of the primary key. One block has one timestamp, so `(netuid, ts)` is unique. `create_hypertable` also creates an index on `ts DESC`, which finds the newest row for `/v1/subnets`.

`/v1/subnets` reads the last 26 hours, which are never compressed. Release 2 sets the start of `prices` to `full` and removes the retention policy.

### Validators

```sql
CREATE TABLE validator (
    hotkey                 BYTEA PRIMARY KEY CHECK (length(hotkey) = 32),
    owner_coldkey          BYTEA CHECK (length(owner_coldkey) = 32),
    name                   TEXT,
    take                   INTEGER NOT NULL CHECK (take BETWEEN 0 AND 65535),
    weighted_stake         NUMERIC(39,0) NOT NULL CHECK (weighted_stake >= 0),
    nominators             INTEGER NOT NULL CHECK (nominators >= 0),
    active_subnets         INTEGER NOT NULL CHECK (active_subnets >= 0),
    updated_block          INTEGER NOT NULL,
    rank                   INTEGER CHECK (rank > 0),
    CONSTRAINT validator_rank_key UNIQUE (rank) DEFERRABLE INITIALLY DEFERRED,
    CONSTRAINT validator_ranked_check CHECK ((rank IS NULL) = (weighted_stake = 0))
);

CREATE TABLE validator_subnet (
    hotkey          BYTEA NOT NULL CHECK (length(hotkey) = 32),
    netuid          INTEGER NOT NULL CHECK (netuid BETWEEN 0 AND 65535),
    alpha_stake     BIGINT NOT NULL CHECK (alpha_stake > 0),
    updated_block   INTEGER NOT NULL,
    PRIMARY KEY (hotkey, netuid),
    CONSTRAINT validator_subnet_hotkey_fkey FOREIGN KEY (hotkey) REFERENCES validator (hotkey)
        DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX ON validator_subnet (netuid, alpha_stake DESC, hotkey);
```

`rank` is the validator's position from 1 among those with a `weighted_stake` above 0, the largest first, and equal ones by hotkey. It is NULL for a stake of 0. The `validators` job computes it over the whole snapshot in the statement that writes the validators, and migration `0013` ranked the rows a database already held. `GET /v1/validators` reads a page as one range of the index of `validator_rank_key`, so a page carries its ranks without a read of the whole set. Migration `0013` also drops the `(global_weighted_stake DESC, hotkey)` index of migration `0003`, which only that list read.

A hotkey has a `validator` row when it is a key of `Delegates` and has a nonzero `TotalHotkeyAlpha` on some netuid, and a `validator_subnet` row for each such netuid. Every column holds a value read from the chain at the block of the snapshot, or a figure computed from such values when the row is written.

| Column | Definition |
|---|---|
| `take` | `Delegates(hotkey)`, raw, out of 65,535 |
| `owner_coldkey` | `Owner(hotkey)` |
| `name` | The name of `IdentitiesV2(owner_coldkey)`. NULL when the owner has no identity or the name is empty |
| `weighted_stake` | In rao, the sum over the netuids where `alpha = TotalHotkeyAlpha(hotkey, netuid)` is above 0 of one term each, floored on its own. On a subnet the term is `alpha × SubnetMovingPrice(netuid).bits / 2^32`, and 0 for a subnet with no moving price. At root it is `alpha × TaoWeight / (2^64 − 1)`. It is not the chain's stake weight |
| `nominators` | The number of coldkeys whose `StakingHotkeys` list holds the hotkey |
| `active_subnets` | The number of netuids in `NetworksAdded`, root included, where `AlphaDividendsPerSubnet(netuid, hotkey)` is above 0. That item holds the dividends of each subnet's last epoch |
| `validator_subnet.alpha_stake` | `TotalHotkeyAlpha(hotkey, netuid)`, raw. At root it is TAO in rao |

The three figures are stored because the list is ordered and ranked by `weighted_stake`, and because the values they come from are maps of every coldkey and every dividend, which the tables do not hold. Their inputs are not stored ([D72](../decisions.md#d72-name-the-validator-figures-for-what-they-count-and-store-no-inputs-for-them)). No history is kept, so a new definition takes effect at the next snapshot, at most 100 blocks later. [Analytics](08-analytics.md#validators) gives the figures as the API serves them. Migration `0018` renamed `global_weighted_stake` to `weighted_stake` and `global_nominators` to `nominators`, with their checks.

The schema holds the invariants of a snapshot. A stake row has the `validator` row of its hotkey and a stake above 0, so the stake routes join `validator` with an inner join and read its take. A validator has a rank exactly when its weighted stake is above 0. The foreign key is checked at the commit, because one write deletes a validator and its stakes, or inserts both, in either order. Its check on a delete reads the primary key of `validator_subnet`, which starts with `hotkey`. Migration `0019` added the three constraints. It first deleted the stake rows they refuse, a stake of 0 and a stake of a hotkey with no `validator` row, which the next snapshot would have deleted. No database written by the job since migration `0013` holds a validator whose rank breaks the check, so the migration changes no `validator` row.

The `validators` job makes both tables equal to its newest snapshot in one transaction, so a reader never sees half of a snapshot. It writes only the rows that differ ([D71](../decisions.md#d71-write-only-the-validator-rows-that-changed)). A row that is new or changed is upserted, and the row of a validator or a stake that left the snapshot is deleted. `updated_block` is the block of the row's last change, and an unchanged row keeps it. The block of the snapshot is the `last_block` of the `validators` checkpoint. The rank is compared like any other column, so a row whose rank moved is written even when its stake did not. One write can give two validators each other's rank, and a unique index checks each row as it is written, so `validator_rank_key` is checked at the commit instead. Migration `0017` renamed `snapshot_block` to `updated_block` and replaced the unique index of migration `0013` with that constraint.

No history of the snapshots is kept in release 1. On the snapshot of block 9,711,100 and the next one, the write took the WAL and the dead tuples of the rows that changed instead of those of every row. [D71](../decisions.md#d71-write-only-the-validator-rows-that-changed) gives the measurements.

### Subnet epochs

```sql
CREATE TABLE subnet_epoch (
    ts            TIMESTAMPTZ NOT NULL,
    block_number  INTEGER NOT NULL,
    netuid        INTEGER NOT NULL CHECK (netuid BETWEEN 1 AND 65535),
    PRIMARY KEY (netuid, ts)
);
SELECT create_hypertable('subnet_epoch', 'ts', chunk_time_interval => INTERVAL '7 days',
    create_default_indexes => false);
SELECT add_retention_policy('subnet_epoch', INTERVAL '33 days');
```

The table holds one row per epoch that a subnet ran: the block where `LastMechansimStepBlock(netuid)` equals the block number. The `epochs` job writes the row in the transaction that commits the block, whether the epoch paid a hotkey or not. `epoch_dividend` has no row for an epoch that paid nobody, so it cannot tell such an epoch from no epoch.

The `epochs` job counts a subnet's epochs in the span of a yield from this table, through its primary key, and stores the count in `yield_span` ([stake yields](#stake-yields)). The table keeps the chunks and the retention of `epoch_dividend`, because an epoch is read only together with the dividends of the same span. It has no `ts` index of its own, because no read takes every subnet's epochs by time.

Migration `0011` gave each epoch that `epoch_dividend` already held one row. An epoch from before the migration that paid no hotkey has no row, because the database never stored it ([D47](../decisions.md#d47-record-every-epoch-a-subnet-runs)).

### Epoch dividends

```sql
CREATE TABLE epoch_dividend (
    ts              TIMESTAMPTZ NOT NULL,
    block_number    INTEGER NOT NULL,
    netuid          INTEGER NOT NULL CHECK (netuid BETWEEN 1 AND 65535),
    hotkey          BYTEA NOT NULL CHECK (length(hotkey) = 32),
    dividend        BIGINT NOT NULL CHECK (dividend > 0),
    stake_at_epoch  BIGINT NOT NULL CHECK (stake_at_epoch >= 0),
    PRIMARY KEY (netuid, hotkey, ts)
);
SELECT create_hypertable('epoch_dividend', 'ts', chunk_time_interval => INTERVAL '7 days');
SELECT add_retention_policy('epoch_dividend', INTERVAL '33 days');
DROP INDEX epoch_dividend_ts_idx;
ALTER TABLE epoch_dividend SET (
    timescaledb.compress,
    timescaledb.compress_segmentby = 'netuid',
    timescaledb.compress_orderby = 'hotkey, ts'
);
SELECT add_compression_policy('epoch_dividend', INTERVAL '7 days');
```

The job writes only nonzero dividends and skips root. The one reader of the table is the `epochs` job, which sums a subnet's rows through the primary key ([stake yields](#stake-yields)). Migration `0012` dropped the `(netuid, ts DESC)` index that the table had until then, because the read that used it is gone. On 5,172,000 generated rows, summing the 598,000 rows of one subnet took 288 ms with that index and 302 ms without it, and the index took 61 MB.

Migration `0020` dropped the `ts DESC` index that `create_hypertable` creates, which no read uses, and compresses each chunk that ended more than 7 days ago ([D73](../decisions.md#d73-compress-epoch_dividend-after-7-days-by-subnet-and-drop-the-two-unused-time-indexes)). A compressed chunk holds each subnet's rows in batches ordered by hotkey and time. The sums filter on `netuid` and read only that subnet's batches, and a write that comes again finds its key through the hotkey and time ranges of each batch. The newest chunk stays uncompressed for the writes at the head.

On 5,222,295 generated rows shaped like the chain, 33 days of 127 subnets with 55 paid hotkeys per epoch and one subnet with 1,000, the table took 990 MB before the migration and 371 MB after it, with 4 of 6 chunks compressed from 642 MB to 85 MB. Summing the 599,000 rows of the large subnet took 471 to 617 ms before and 211 to 287 ms after. A backfill after `checkpoint set` moves the job 20 days back writes rows the compressed chunks hold already. One day of it, 157,500 rows in 15 batches of 500 blocks, took 1.25 s into uncompressed chunks and 5.95 s into compressed ones, so 20 days cost about 2 minutes of writes instead of 25 s. Each row stays stored once, and the chunk stays compressed. A row that a compressed chunk lacks is written to the chunk uncompressed, and the next run of the policy compresses it.

### Stake yields

```sql
CREATE TABLE stake_yield (
    netuid            INTEGER NOT NULL CHECK (netuid BETWEEN 1 AND 65535),
    hotkey            BYTEA NOT NULL CHECK (length(hotkey) = 32),
    epochs            INTEGER NOT NULL CHECK (epochs > 0),
    log_growth        DOUBLE PRECISION NOT NULL,
    log_growth_gross  DOUBLE PRECISION,
    take              INTEGER NOT NULL CHECK (take BETWEEN 0 AND 65535),
    PRIMARY KEY (netuid, hotkey)
);
CREATE TABLE yield_span (
    netuid          INTEGER PRIMARY KEY CHECK (netuid BETWEEN 1 AND 65535),
    epochs          INTEGER NOT NULL CHECK (epochs >= 0),
    first_epoch_ts  TIMESTAMPTZ,
    last_epoch_ts   TIMESTAMPTZ
);
```

`stake_yield` holds the sums behind the epoch APY of every hotkey that earned on a subnet in the covered span ([analytics](08-analytics.md#epoch-apy)): the count of its earning epochs, `Σ ln(1 + y)`, and `Σ ln(1 + y / (1 − take))`. `take` is the raw take the gross sum was divided by. The gross sum is `NULL` at a take of 65,535. A hotkey with no earning epoch has no row.

`yield_span` holds one row per netuid with a `subnet` row: how many epochs of the subnet lie in the covered span, and the times of the first and the last. A subnet with no epoch in its span has a row with 0 and no times. The count is what makes a subnet measurable.

The `epochs` job writes both tables in the transaction that commits a batch, after the batch's rows and the checkpoint ([D48](../decisions.md#d48-store-the-sums-behind-an-epoch-apy-and-bring-them-up-to-date-in-every-commit-of-the-epochs-job)). Each commit runs these steps.

1. Read the job's checkpoint row and every `subnet` row. `Span::covered` in `bt-domain` gives each subnet the start of its span, and `registered_block` bounds its rows from below.
2. Count each subnet's `subnet_epoch` rows inside those bounds, up to the checkpoint's `last_block`, with the times of the first and the last. A subnet is stale when the three values differ from its `yield_span` row, or when one of its `stake_yield` rows has another `take` than `validator` holds.
3. For each stale subnet, delete its `stake_yield` rows, insert the sums over its `epoch_dividend` rows inside the same bounds, and write its `yield_span` row.

The three values name the set of epochs. The subnet's epochs inside the bounds are a run of consecutive epochs, so two runs with the same first epoch, the same last epoch, and the same count are the same set. The job writes the dividends of an epoch with the epoch, so the same set of epochs has the same dividends. Step 2 therefore finds every change of a subnet's sums: a new epoch, an epoch that left the 30 days, a netuid that was registered again, a checkpoint that `checkpoint set` or `checkpoint reset` moved, and a take that changed. A commit that changes none of these writes nothing to either table.

The steps read only stored rows, and step 3 replaces rows, so a commit that runs twice leaves the same tables. A database from before migration `0012` has empty tables, and the first commit of the job after the migration sums every subnet.

Both tables are plain tables with no retention. A netuid has one `yield_span` row, and `stake_yield` holds one row per hotkey that earned in the span, 8,620 rows on the generated rows above. On netuid 24 of the chain, 467 of the 1,061 hotkeys that earned held no stake row when it was measured. Their sums are stored and no route reads them. The job cannot leave them out, because the `validators` job writes the stake rows in its own transactions, and a hotkey whose stake row appears later would then have no yield until the next epoch of the subnet.

### Baskets

```sql
CREATE TABLE basket_snapshot (
    ts            TIMESTAMPTZ NOT NULL,
    block_number  INTEGER NOT NULL,
    hotkey        BYTEA NOT NULL CHECK (length(hotkey) = 32),
    rate_bits     NUMERIC(39,0) NOT NULL,
    shares        NUMERIC(39,0) NOT NULL CHECK (shares >= 0),
    nav_tao       BIGINT NOT NULL CHECK (nav_tao >= 0),
    PRIMARY KEY (hotkey, ts) INCLUDE (block_number, rate_bits, shares, nav_tao)
);
SELECT create_hypertable('basket_snapshot', 'ts', chunk_time_interval => INTERVAL '7 days');
SELECT add_retention_policy('basket_snapshot', INTERVAL '33 days');
DROP INDEX basket_snapshot_ts_idx;
ALTER TABLE basket_snapshot SET (
    autovacuum_vacuum_insert_scale_factor = 0,
    autovacuum_vacuum_insert_threshold = 1000
);
```

Migration `0014` put every column in the index of the primary key and set the two autovacuum values ([D62](../decisions.md#d62-keep-every-column-of-a-basket-snapshot-in-the-index-of-its-primary-key)). The job writes one snapshot of every hotkey at a time, so the rows of one hotkey lie on a heap page each. The root APR reads every snapshot of a hotkey in its span, and with every column in the index it reads only the index, where the rows of a hotkey are neighbours in the order of `ts`. Such a read skips the heap only for pages that a vacuum has marked all-visible, so autovacuum comes to a chunk after every 1,000 inserts, about 5 snapshots.

Migration `0020` dropped the `ts DESC` index that `create_hypertable` creates. On 90,440 generated rows of 190 hotkeys, the read of the root APR took the primary key in both its generic and its custom plan. That index was also the one a generic plan with two bounds on `ts` read the whole range through, which is why the read bounds the span from above by block number.

`rate_bits` is the raw `I96F32` of `BasketRate`. A basket with no stored `BasketRate` key reads the item's metadata default, as any declared item does. If the executing spec does not declare `BasketRate`, the job writes no row ([D6](../decisions.md#d6-decode-storage-and-events-with-the-executing-spec-and-runtime-apis-with-the-blocks-own-spec)). `shares` is a `u64` on chain.

### Subnet identities

```sql
CREATE TABLE subnet_identity (
    netuid         INTEGER PRIMARY KEY CHECK (netuid BETWEEN 0 AND 65535),
    name           TEXT,
    description    TEXT,
    url            TEXT,
    github_repo    TEXT,
    discord        TEXT,
    contact        TEXT,
    logo_url       TEXT,
    additional     TEXT,
    updated_block  INTEGER NOT NULL
);
```

Each text column is `NULL` when the decoded string is empty. A subnet whose identity exists with every field empty still has a row. `updated_block` is the block where the row last changed. The `identities` job writes only rows that changed, and deletes rows for subnets that have lost their identity ([D16](../decisions.md#d16-set-the-stores-rules-for-migrations-writes-and-tests)). An unchanged row keeps its block, and a second pass at the same block writes nothing. Writing the whole set at every snapshot would move `updated_block` on every row, even with no change.

### Subnets

```sql
CREATE TABLE subnet (
    netuid            INTEGER PRIMARY KEY CHECK (netuid BETWEEN 0 AND 65535),
    registered_block  INTEGER NOT NULL CHECK (registered_block >= 0),
    seen_block        INTEGER NOT NULL,
    seen_ts           TIMESTAMPTZ NOT NULL,
    CHECK (registered_block <= seen_block)
);
```

A netuid is given to a new subnet after the subnet that held it is removed ([chain data](02-chain-data.md#read-each-subnets-registration-block)). `subnet` holds one row per netuid, for the subnet that holds the netuid now. `registered_block` is its `NetworkRegisteredAt`. `seen_block` and `seen_ts` are the lowest block at which the `epochs` job read that registration, and the time of that block. Root has no row, because the job reads no registration for netuid 0.

The `epochs` job writes the table in the transaction that commits its dividends. A row moves only forward: to a later `registered_block`, or to a lower `seen_block` for the same registration. A batch that is written twice, or after a newer one, changes nothing, so the table depends only on the set of blocks the job has read. The job reduces a batch to one registration per netuid and writes only the rows that change, so a block with no new registration writes nothing. No row is deleted. A removed subnet keeps its row until its netuid is registered again.

Every value of a netuid counts only the rows with `block_number >= registered_block`. That holds for the sums and the epoch count that the `epochs` job stores for both stake routes ([stake yields](#stake-yields)), and for the day-ago row of `/v1/subnets`. A netuid with no `subnet` row has no rows that count, so the value is `null` and never a value of an unknown subnet. The table is as fresh as the `epochs` checkpoint. While `epochs` is behind `prices`, a registration that `epochs` has not committed yet does not bound `/v1/subnets`.

### Drop old chunks by the chain time of each job

Each windowed table drops chunks older than its window plus 2 days. The age is counted back from the chain time of the newest block its job committed, not from the wall clock, because every window of the API is counted back from that block ([D77](../decisions.md#d77-drop-old-chunks-by-the-chain-time-of-each-jobs-commits)). After each commit, the writer of `prices`, `epochs`, and `baskets` calls `Store::drop_expired` with the chain time of the batch's last block. It runs `drop_chunks(table, older_than => chain_time − age)` for each table of the job that has a chunk to drop, and does nothing on most commits. A job that stops keeps every row of the window that `serve` goes on serving from its checkpoint, however long the stop. A failed drop keeps the rows and logs a warning, and the next commit drops them.

The age is the `drop_after` of the table's retention policy, which migration `0022` keeps but takes off the schedule, so the policy never runs on the wall clock. A chunk is dropped whole, so rows can outlive the age by up to one chunk. The 4-day policy kept a row 4.50 days old, and the 33-day policy kept one 34.00 days old. The compression policy on `subnet_price` compresses only chunks that ended more than 2 days ago, and the one on `epoch_dividend` chunks that ended more than 7 days ago. Both still run on the wall clock, which changes how a row is stored and not whether it is. A replay or a gap repair into a compressed chunk still works.

Each policy is created once, in the migration that creates its hypertable, as in the DDL above. A second `add_retention_policy` for the same table fails with 42710 ([D16](../decisions.md#d16-set-the-stores-rules-for-migrations-writes-and-tests)).

| Table | Default start of its job | Retention |
|---|---|---|
| `subnet_price` | `window:2d` | 4 days. None in release 2, where the job starts at `full` |
| `epoch_dividend`, `subnet_epoch` | `window:31d` | 33 days |
| `basket_snapshot` | `window:31d` | 33 days |
| `validator`, `validator_subnet`, `subnet_identity` | `head` | none. The job keeps its newest snapshot and writes the rows that changed |
| `subnet`, `yield_span`, `stake_yield` | written by `epochs` | none. `subnet` and `yield_span` hold one row per netuid, and `stake_yield` is replaced per subnet |

A start of a job that is to reach back further than its table's policy keeps needs a new migration that changes the policy first. `ingest` refuses the start until then ([ingestion](03-ingestion.md#start-each-job-where-its-setting-says)). The migration calls `remove_retention_policy`, then `add_retention_policy` with the new interval, and then `alter_job(job_id, scheduled => false)` on the new policy, as `0022` does.

### Find gaps with a hashed DISTINCT

The hourly gap check counts the blocks of `prices` up to its checkpoint that have no row. A later check looks only at the blocks after the last one it looked at. When a skip past retention has moved `start_block` above that block, the check looks again from the new `start_block`, because the blocks between are not part of the history. Write it with a `SELECT DISTINCT` subquery, which PostgreSQL hashes, and compare it with every block of the range.

```sql
WITH d AS MATERIALIZED (
    SELECT DISTINCT block_number AS b FROM subnet_price
    WHERE ts >= COALESCE($3::timestamptz, '-infinity') AND block_number BETWEEN $1 AND $2)
SELECT count(s.b), min(s.b)
FROM (SELECT CASE WHEN $4::boolean THEN $1::integer ELSE min(b) END AS lo FROM d) r,
     generate_series(r.lo, $2::integer) s(b)
WHERE NOT EXISTS (SELECT 1 FROM d WHERE d.b = s.b);
```

`$2` is the checkpoint's `last_block`. The first check of a run passes the job's `start_block` as `$1`, no time, and `false`, so the range starts at the oldest retained block at or after `start_block`. A row below it is left from before a `checkpoint reset`. A later check passes the block after the last one it looked at, that block's chain time, and `true`. The time bound lets TimescaleDB skip every chunk older than the last check, so the check reads about an hour of rows.

Over 4.64 million `subnet_price` rows the count of a whole table took about 0.12 s. The same count written as `count(DISTINCT p.block_number)` sorted 80 MB on disk and took 1.6 to 2.4 s, measured on 2026-11-12.

## Release 2 schema

Release 2 adds the `events` and `subnets` jobs, the position folder, and the reconciler. [Ingestion](03-ingestion.md#correct-positions-from-chain-state) says which worker writes which table.

### Facts

```sql
CREATE TABLE block (
    number        INTEGER PRIMARY KEY,
    hash          BYTEA NOT NULL UNIQUE CHECK (length(hash) = 32),
    parent_hash   BYTEA NOT NULL CHECK (length(parent_hash) = 32),
    ts            TIMESTAMPTZ NOT NULL,
    spec_version  INTEGER NOT NULL REFERENCES runtime_version
);

CREATE TYPE staking_kind AS ENUM (
    'stake_added', 'stake_removed', 'stake_moved', 'stake_transferred',
    'stake_swapped', 'alpha_recycled', 'alpha_burned'
);

CREATE TABLE staking_action (
    ts               TIMESTAMPTZ NOT NULL,
    block_number     INTEGER NOT NULL,
    event_index      INTEGER NOT NULL,
    extrinsic_index  INTEGER,
    kind             staking_kind NOT NULL,
    coldkey          BYTEA NOT NULL CHECK (length(coldkey) = 32),
    hotkey           BYTEA NOT NULL CHECK (length(hotkey) = 32),
    netuid           INTEGER NOT NULL CHECK (netuid BETWEEN 0 AND 65535),
    tao              BIGINT CHECK (tao >= 0),
    alpha            BIGINT CHECK (alpha >= 0),
    fee              BIGINT CHECK (fee >= 0),
    dest_coldkey     BYTEA CHECK (length(dest_coldkey) = 32),
    dest_hotkey      BYTEA CHECK (length(dest_hotkey) = 32),
    dest_netuid      INTEGER CHECK (dest_netuid BETWEEN 0 AND 65535),
    PRIMARY KEY (ts, block_number, event_index)
);
SELECT create_hypertable('staking_action', 'ts', chunk_time_interval => INTERVAL '7 days');
CREATE INDEX ON staking_action (coldkey, ts DESC);
CREATE INDEX ON staking_action (hotkey, ts DESC);
CREATE INDEX ON staking_action (netuid, ts DESC);

CREATE TABLE transfer (
    ts            TIMESTAMPTZ NOT NULL,
    block_number  INTEGER NOT NULL,
    event_index   INTEGER NOT NULL,
    from_account  BYTEA NOT NULL CHECK (length(from_account) = 32),
    to_account    BYTEA NOT NULL CHECK (length(to_account) = 32),
    amount        BIGINT NOT NULL CHECK (amount >= 0),
    PRIMARY KEY (ts, block_number, event_index)
);
SELECT create_hypertable('transfer', 'ts', chunk_time_interval => INTERVAL '7 days');
CREATE INDEX ON transfer (from_account, ts DESC);
CREATE INDEX ON transfer (to_account, ts DESC);

CREATE TYPE basket_flow_kind AS ENUM (
    'deposited', 'staked_in', 'claimed', 'holding_converted'
);

CREATE TABLE basket_flow (
    ts            TIMESTAMPTZ NOT NULL,
    block_number  INTEGER NOT NULL,
    event_index   INTEGER NOT NULL,
    kind          basket_flow_kind NOT NULL,
    hotkey        BYTEA NOT NULL CHECK (length(hotkey) = 32),
    coldkey       BYTEA CHECK (length(coldkey) = 32),
    netuid        INTEGER CHECK (netuid BETWEEN 0 AND 65535),
    tao           BIGINT NOT NULL CHECK (tao >= 0),
    value_tao     BIGINT CHECK (value_tao >= 0),
    shares        NUMERIC(39,0) CHECK (shares >= 0),
    PRIMARY KEY (ts, block_number, event_index)
);
SELECT create_hypertable('basket_flow', 'ts', chunk_time_interval => INTERVAL '7 days');
CREATE INDEX ON basket_flow (hotkey, ts DESC);
CREATE INDEX ON basket_flow (coldkey, ts DESC) WHERE coldkey IS NOT NULL;

CREATE TYPE position_event_kind AS ENUM (
    'hotkey_swapped', 'hotkey_swapped_on_subnet', 'coldkey_swapped',
    'root_claimed', 'liquidity_changed',
    'network_added', 'network_removed', 'network_cleanup_completed'
);

CREATE TABLE position_event (
    block_number  INTEGER NOT NULL,
    event_index   INTEGER NOT NULL,
    kind          position_event_kind NOT NULL,
    netuid        INTEGER CHECK (netuid BETWEEN 0 AND 65535),
    coldkey       BYTEA CHECK (length(coldkey) = 32),
    new_coldkey   BYTEA CHECK (length(new_coldkey) = 32),
    hotkey        BYTEA CHECK (length(hotkey) = 32),
    new_hotkey    BYTEA CHECK (length(new_hotkey) = 32),
    mechanism     INTEGER CHECK (mechanism BETWEEN 0 AND 65535),
    PRIMARY KEY (block_number, event_index)
);
```

TimescaleDB requires the time column in every unique index, so `ts` leads the primary key of each hypertable. `(block_number, event_index)` is unique on its own, because one block has one timestamp.

`staking_action.tao` and `alpha` are `NULL` where the event does not carry them. The linking events `stake_moved`, `stake_transferred`, and `stake_swapped` carry TAO only. `transfer` holds `Balances.Transfer`.

`position_event` holds the events that change positions or subnets without carrying an amount. The folder reads it in block order. It is a plain table, because the folder reads it by block and nothing else reads it by time.

### Reconcile

```sql
CREATE TABLE reconcile_request (
    block_number  INTEGER NOT NULL,
    coldkey       BYTEA NOT NULL CHECK (length(coldkey) = 32),
    reason        TEXT NOT NULL,
    fulfilled_at  TIMESTAMPTZ,
    PRIMARY KEY (block_number, coldkey)
);
CREATE INDEX ON reconcile_request (block_number) WHERE fulfilled_at IS NULL;

CREATE TABLE position_settle (
    block_number  INTEGER NOT NULL,
    coldkey       BYTEA NOT NULL CHECK (length(coldkey) = 32),
    hotkey        BYTEA NOT NULL CHECK (length(hotkey) = 32),
    netuid        INTEGER NOT NULL CHECK (netuid BETWEEN 0 AND 65535),
    alpha         BIGINT NOT NULL CHECK (alpha >= 0),
    drift         BIGINT,
    PRIMARY KEY (block_number, coldkey, hotkey, netuid)
);
```

The folder inserts `reconcile_request` rows. The reconciler sets `fulfilled_at`. The reconciler inserts `position_settle` rows, and the folder sets `drift` when it applies the settle. `drift` is the settled value minus the folded value, in alpha units of 10^-9.

### Current state

```sql
CREATE TABLE subnet (
    netuid            INTEGER NOT NULL CHECK (netuid BETWEEN 0 AND 65535),
    registered_block  INTEGER NOT NULL,
    removed_block     INTEGER,
    cleanup_block     INTEGER,
    mechanism         INTEGER NOT NULL CHECK (mechanism BETWEEN 0 AND 65535),
    PRIMARY KEY (netuid, registered_block),
    CHECK (removed_block IS NULL OR removed_block >= registered_block)
);
CREATE UNIQUE INDEX ON subnet (netuid) WHERE removed_block IS NULL;

CREATE TABLE position (
    coldkey            BYTEA NOT NULL CHECK (length(coldkey) = 32),
    hotkey             BYTEA NOT NULL CHECK (length(hotkey) = 32),
    netuid             INTEGER NOT NULL CHECK (netuid BETWEEN 0 AND 65535),
    alpha              BIGINT NOT NULL CHECK (alpha >= 0),
    shortfall          BIGINT NOT NULL DEFAULT 0 CHECK (shortfall >= 0),
    last_action_block  INTEGER NOT NULL,
    last_settle_block  INTEGER,
    PRIMARY KEY (coldkey, hotkey, netuid)
);
CREATE INDEX ON position (netuid, alpha DESC) WHERE alpha > 0;
CREATE INDEX ON position (hotkey, netuid);

CREATE TABLE subnet_holder_count (
    netuid   INTEGER NOT NULL CHECK (netuid BETWEEN 0 AND 65535),
    day      DATE NOT NULL,
    holders  INTEGER NOT NULL CHECK (holders >= 0),
    PRIMARY KEY (netuid, day)
);
```

A netuid can be reused after its cleanup, so `subnet` is keyed by `(netuid, registered_block)`. The partial unique index allows one open row per netuid. Release 1 already has a [`subnet` table](#subnets) with one row per netuid, and the migration that adds the folder changes it into this one. Genesis subnets that exist before block 4,920,350 get a row with `registered_block` 4,920,350, read from `NetworksAdded` and `SubnetMechanism` when the folder starts.

A position whose alpha reaches 0 stays as a row with `alpha = 0`. The partial index on `alpha > 0` keeps holder queries fast. `shortfall` is the alpha the folder could not subtract since the last settle. [Ingestion](03-ingestion.md#subtract-with-checked_sub) explains it.

The folder writes one `subnet_holder_count` row per subnet at the first block of each UTC day. A holder is a coldkey whose summed alpha on the subnet is above 0.

### Subnet snapshots

```sql
CREATE TABLE subnet_snapshot (
    ts                  TIMESTAMPTZ NOT NULL,
    block_number        INTEGER NOT NULL,
    netuid              INTEGER NOT NULL CHECK (netuid BETWEEN 1 AND 65535),
    tao_in              BIGINT NOT NULL CHECK (tao_in >= 0),
    alpha_in            BIGINT NOT NULL CHECK (alpha_in >= 0),
    alpha_out           BIGINT NOT NULL CHECK (alpha_out >= 0),
    moving_price_bits   NUMERIC(39,0) NOT NULL,
    ema_tao_flow_bits   NUMERIC(39,0),
    tao_in_emission     BIGINT NOT NULL CHECK (tao_in_emission >= 0),
    alpha_in_emission   BIGINT NOT NULL CHECK (alpha_in_emission >= 0),
    alpha_out_emission  BIGINT NOT NULL CHECK (alpha_out_emission >= 0),
    excess_tao          BIGINT CHECK (excess_tao >= 0),
    emission_enabled    BOOLEAN,
    lifetime_volume     NUMERIC(39,0) NOT NULL CHECK (lifetime_volume >= 0),
    tempo               INTEGER NOT NULL CHECK (tempo BETWEEN 0 AND 65535),
    fee_rate            INTEGER CHECK (fee_rate BETWEEN 0 AND 65535),
    PRIMARY KEY (netuid, ts)
);
SELECT create_hypertable('subnet_snapshot', 'ts', chunk_time_interval => INTERVAL '30 days');
ALTER TABLE subnet_snapshot SET (
    timescaledb.compress,
    timescaledb.compress_segmentby = 'netuid',
    timescaledb.compress_orderby = 'ts DESC'
);
SELECT add_compression_policy('subnet_snapshot', INTERVAL '60 days');
```

`ema_tao_flow_bits` is the raw `I64F64` from the second field of `SubnetEmaTaoFlow`, and `NULL` before spec 334 or when the item is absent. `SubnetEmaTaoFlow` is a named exception to the rule of [D6](../decisions.md#d6-decode-storage-and-events-with-the-executing-spec-and-runtime-apis-with-the-blocks-own-spec). For any other item that a row requires, an absent item means the job writes no row. `excess_tao`, `emission_enabled`, and `fee_rate` are also nullable. Whether their items join the exceptions is open for release 2.

### Aggregates

Each continuous aggregate is created `WITH NO DATA`, in an ordinary migration that sqlx runs in its usual transaction. `CREATE MATERIALIZED VIEW ... WITH DATA` cannot run inside a transaction and fails with 25001. `WITH NO DATA`, the refresh policy and the `materialized_only` setting all run inside one, and stay atomic with sqlx's insert into `_sqlx_migrations`. So every release 1 and release 2 migration runs in a transaction ([D16](../decisions.md#d16-set-the-stores-rules-for-migrations-writes-and-tests)).

```sql
CREATE MATERIALIZED VIEW IF NOT EXISTS candle_1m
WITH (timescaledb.continuous, timescaledb.materialized_only = false) AS
SELECT
    netuid,
    time_bucket('1 minute', ts)       AS bucket,
    first(price, ts)                  AS open,
    max(price)                        AS high,
    min(price)                        AS low,
    last(price, ts)                   AS close,
    first(lifetime_volume, ts)        AS volume_open,
    last(lifetime_volume, ts)         AS volume_close,
    count(*)                          AS points
FROM subnet_price
GROUP BY netuid, bucket
WITH NO DATA;

SELECT add_continuous_aggregate_policy('candle_1m',
    start_offset => INTERVAL '1 hour',
    end_offset => INTERVAL '1 minute',
    schedule_interval => INTERVAL '1 minute',
    if_not_exists => true);
```

`materialized_only = false` is not the default, so each view sets it. A query then also sees the newest bucket that has not been refreshed yet.

`candle_5m`, `candle_15m`, and `candle_1h` aggregate `candle_1m`. `candle_4h`, `candle_1d`, and `candle_1w` aggregate `candle_1h`. Each level reads the level below it, not the raw prices, and takes `first(volume_open)` and `last(volume_close)` of its inputs.

A candle's volume is `volume_close` minus the previous candle's `volume_close`, from the `SubnetVolume` counter. A sum of stake events would miss every swap that emits no stake event. [Chain data](02-chain-data.md#volume-comes-from-subnetvolume) explains why. The API computes the difference at read time and reports 0 when the counter went down.

## Connect as a writer and a reader

The indexer connects as two roles, and neither is a superuser. `deploy/roles.sql` sets them up, once, as a superuser. The names are the operator's: the script takes them as psql variables, and no migration and no code names a role.

| Role | Rights | Commands | Setting |
|---|---|---|---|
| Writer, `bt_writer` in `deploy/compose.yaml` | Owns the database and every table, so it runs the DDL of the migrations, `drop_chunks`, and the policy jobs of TimescaleDB, which run as the owner of their hypertable | `migrate`, `ingest`, `checkpoint` | `database.url` |
| Reader, `bt_reader` | `CONNECT` on the database, and `SELECT` on what the migrations grant to `PUBLIC` | `serve`, `status` | `database.read_url` |

```sh
read -rs DB_WRITER_PASSWORD && read -rs DB_READER_PASSWORD
export DB_WRITER_PASSWORD DB_READER_PASSWORD
psql --dbname postgres -v writer=bt_writer -v reader=bt_reader -v database=bt -f deploy/roles.sql
```

The script reads the two passwords from the environment with `\getenv`, which needs psql 15, so that no process list or shell history shows them. A role that exists keeps its password and needs none.

The script creates each role and the database when they are missing, gives the database to the writer, lets only the reader connect besides the owner, creates the TimescaleDB extension, which only a superuser may, sets the writer's default privileges, and gives the writer every table of `public` that another role owns. `ALTER TABLE ... OWNER` on a hypertable also moves its chunks and its policy jobs. So the script also sets up a database that a superuser migrated before, and it can run again at any time. The `db` service of `deploy/compose.yaml` runs it on its first start, and `scripts/test-db.sh` on every start.

Migration `0021` grants `SELECT` to `PUBLIC` on the tables that `serve` and `status` read: `_sqlx_migrations`, `chain_head`, `checkpoint`, `job`, `subnet`, `subnet_price`, `subnet_identity`, `basket_snapshot`, `validator`, `validator_subnet`, `stake_yield`, and `yield_span`. `runtime_version`, `epoch_dividend`, and `subnet_epoch` hold no grant: only `ingest` reads them. `PUBLIC` is every role that may connect, which the script limits to the two roles. TimescaleDB gives each chunk, compressed or not, the grants of its hypertable. The migration also runs `ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO PUBLIC`, which covers the tables that later migrations create as the same role. A migration that creates a table neither reader reads revokes that grant in the same file. Default privileges hold only for the role that set them. When a superuser ran `0021`, its default covers the superuser's tables only, so `deploy/roles.sql` also runs `ALTER DEFAULT PRIVILEGES FOR ROLE <writer> IN SCHEMA public GRANT SELECT ON TABLES TO PUBLIC`. `migrate` refuses to run as a role that does not own `_sqlx_migrations` when the table exists, before it applies anything. The error names both roles. A table that another role created would not belong to the writer, and the writer's default would not grant it.

`serve` refuses to start when the role of `database.read_url` may insert into, update, delete from, or truncate any table of `public`, as a superuser may. The error names the role and the table. The advisory lock of `ingest` is a lock of the database and not of a role, so `checkpoint reset` and `set`, which run as the writer, see it, and so does a reader in `pg_locks`.

## Name each session, and turn telemetry off

Every connection sets `application_name`, so `pg_stat_activity` tells the processes apart. The name replaces one that the URL or `PGAPPNAME` gives.

| `application_name` | Sessions |
|---|---|
| `bt-indexer ingest` | The pool of `ingest` |
| `bt-indexer ingest lock` | The one session of `ingest` that holds the [ingest lock](03-ingestion.md#one-ingest-process-per-database) |
| `bt-indexer serve` | The pool of the data routes |
| `bt-indexer serve ops` | The pool of `/readyz`, `/status` and the gauges |
| `bt-indexer migrate` | The connection of `migrate` |
| `bt-indexer checkpoint` | The connection of a `checkpoint` command, and its ingest lock |
| `bt-indexer status` | The connection of `status` |

TimescaleDB sends installation data to its vendor while `timescaledb.telemetry_level` is `basic`, its default. `deploy/compose.yaml` and `scripts/test-db.sh` start the server with `-c timescaledb.telemetry_level=off`. On a server of your own, run this once as a superuser:

```sql
ALTER SYSTEM SET timescaledb.telemetry_level = 'off';
SELECT pg_reload_conf();
```

`SHOW timescaledb.telemetry_level` then answers `off`.

## Run migrations as a separate step

`bt-indexer migrate` applies the migrations in `crates/store/migrations/` with `sqlx::migrate!`. Neither `ingest` nor `serve` applies migrations at start. Each checks the version of the database and exits with an error when it may not run on it. Two processes that both migrate at start can race. A deploy that migrates as its own step can also stop before the new code runs.

- `migrate` runs on a single connection, not a pool, and exits on the first error ([D16](../decisions.md#d16-set-the-stores-rules-for-migrations-writes-and-tests)). A failed `Migrator::run` keeps its advisory lock on the connection it used, and a second run on another connection then waits forever. Tests never reuse a pool that ran migrations.
- `migrate` prints each version it applied as `{:04}_{description}`, with the spaces in sqlx's description replaced by `_`, such as `0001_pipeline_state`. It finds them by comparing `list_applied_migrations()` before and after the run.
- The version check tells three cases apart without running anything: the database is behind, it is ahead of the binary, or an applied file was edited. sqlx's own `run` reports the last two as `VersionMissing` and `VersionMismatch`.

A second run of `migrate` applies nothing. Migrations move forward only. To undo one, write a new one.

### Which schema a binary runs on

A process that writes, `ingest` and the `checkpoint` commands, runs only on exactly the migrations of its binary. A process that only reads, `serve` and `status`, also runs on a database that holds later migrations, when the name of each starts with `additive`, as in `0023_additive_subnet_note.sql`. `/readyz` applies the reader's rule ([API](05-api.md#report-readiness-apart-from-history)). A database that lacks a migration of the binary stops both.

A migration may take the name `additive` only when a reader of the binary before it reads the same values after it: it adds a table, a nullable column, an index, or a grant, and it changes no column, row, or name that a query reads. The review of the migration checks that. Every other migration is a contract.

### Deploy in this order

An additive migration needs no stop of `serve`:

1. Run the new `migrate`. The old `ingest` and `serve` keep running, and the old `serve` starts again on the new schema.
2. Stop the old `ingest` and start the new one.
3. Replace `serve`. To roll `serve` back, start the old one again. `ingest` cannot go back across the migration, because it runs only on its own schema.

A contract migration needs both processes stopped:

1. Stop `serve` and `ingest`. `/readyz` of an old `serve` that still runs answers 503 after the migration.
2. Run the new `migrate`, then start the new `ingest` and `serve`.

A change that would be a contract can be split. Release N adds the new shape in an additive migration and writes both. Release N+1 reads the new shape. Release N+2 removes the old shape in a contract migration, once no binary that runs reads it.

### Fail fast behind a lock

`migrate` sets `lock_timeout = 5s` and `statement_timeout = 10min` on its connection. A DDL statement that waits for a lock keeps its place in the queue, and every later query of the table waits behind it, so a migration behind a long reader would stall `serve` until the reader ends. With the timeout the statement fails after 5 s, sqlx rolls back the migration, and the readers go on. A second connection of `migrate` reads `pg_blocking_pids` while it waits, and the error names each session that held the lock:

```text
a migration waited 5s for a lock and stopped, so that no query of its table queues behind it. Held by pid 171 `bt-indexer serve` (role bt_reader, idle in transaction since 2026-12-13 06:50:05+00: SELECT ...). Run `bt-indexer migrate` again once that session has ended
```

`migrate` does not try again by itself. It applied nothing of the failed migration, so the next run starts it over.

## Size the database

Row counts below come from chain measurements on 2026-11-12 where they say so. Sizes per row come from synthetic rows loaded at release 1 counts. Synthetic values compress better than chain data, so the sizes below are estimates. The measured sizes of the first backfill follow the estimates. The chain produces about 7,197 blocks a day at the measured 12.0 s block time.

### Release 1

- **`subnet_price`** has one row per subnet per block. Two days are about 128 × 14,400 = 1.8 million rows. Retention keeps up to 4 days plus one 1-day chunk, about 4.6 million rows. The synthetic 4,644,000 rows took 306 MB with 3 of 6 chunks compressed. One uncompressed 1-day chunk was 117 MB, and 6.3 MB once compressed.
- **`epoch_dividend`** has one row per validator with a nonzero dividend per subnet epoch. About 128 subnets at a tempo of 360 run about 2,550 epochs per day. About 50 validators are paid per epoch (measured on 2026-11-12), so that is about 130,000 rows per day. The synthetic 3,072,000 rows took about 660 MB, 297 MB of table and 363 MB of indexes, because the table carried three indexes then. Migration `0012` dropped one of them. That is about 215 bytes per row. Retention keeps 33 days plus up to one 7-day chunk, about 5.2 million rows, so about 1.1 GB at that row size.
- **`subnet_epoch`** has one row per subnet epoch, about 2,550 per day. Retention keeps up to 40 days, about 100,000 rows of 3 small columns, so under 10 MB with its index. This size is an estimate from the row count and is not measured.
- **`basket_snapshot`** has one row per validator with a basket every 500 blocks, about 14 per day. A snapshot holds about 190 baskets (191 in one measured snapshot), so 40 days hold about 109,000 rows. The synthetic 28,000 rows took 6.5 MB, so this is about 25 MB. The index of migration `0014` adds about 15%: 86,271 generated rows took 17.8 MB before it and 20.4 MB after.
- **`validator`**, **`validator_subnet`**, and **`subnet_identity`** hold the current set only. At 9,490,000 the chain had 2,738 validator rows and 121 subnet identities against 128 subnets.
- **`runtime_version`** holds at most about 0.45 MB of metadata per spec. Release 1 reads only specs 475 to 490, which are 11 specs and about 5 MB ([D3](../decisions.md#d3-set-the-milestone-scope-by-what-release-1-reads)).

**Measured.** After the first backfill on 2026-12-08, `hypertable_detailed_size` gave the sizes below, with no chunk compressed yet. The whole database was 1,588 MB. `validator` held 3,761 rows, `validator_subnet` 13,449, and `subnet_identity` 131 for 135 subnets. `runtime_version` held 9 specs, 488 to 498, in 2 MB.

| Table | Rows | Total | Table | Indexes |
|---|---|---|---|---|
| `subnet_price` | 3,226,216 | 456 MB | 287 MB | 169 MB |
| `epoch_dividend` | 5,216,204 | 1,095 MB | 503 MB | 591 MB |
| `basket_snapshot` | 89,006 | 18 MB | 9 MB | 9 MB |

An epoch paid 63.3 validators on average, against the 50 of the estimate, so `epoch_dividend` reached the estimated 5.2 million rows in 32 days. Its 591 MB of indexes include the `(netuid, ts DESC)` index that migration `0012` dropped and the `ts DESC` index that migration `0020` dropped. Migration `0020` also compresses its chunks after 7 days, which took generated rows of the same count from 990 MB to 371 MB ([epoch dividends](#epoch-dividends)). `subnet_price` held 3.3 days of rows and grows to 4 to 5 days.

Release 1 needs about 2 GB. Plan for 10 GB of disk.

### Release 2

- **`subnet_price`** keeps full history. About 4.57 million blocks from the dTAO start at 4,920,350 to the head of 9,490,862 on 2026-11-12, times an average of about 100 subnets over that period, gives about 457 million rows. The average subnet count is approximate, because the count grew from 64 to 128. At about 130 bytes per row, that is about 59 GB uncompressed. At the 10 times compression that TimescaleDB documents, it is about 6 GB. A synthetic compressed day shrank about 18 times.
- **`subnet_snapshot`** has about 100 rows every 100 blocks, about 4.6 million rows and under 1 GB.
- **`staking_action`**, **`transfer`**, and **`basket_flow`** depend on how many events the chain emitted. Count the events in a sample of 10,000 blocks during the first backfill, then extrapolate.
- **`block`** has about 4.57 million rows of about 120 bytes, about 550 MB.
- **`position`** and **`position_settle`** depend on the coldkey count. The daily reconcile writes one settle per position per day.
- **`runtime_version`** holds one row per spec: the spec 219 base row and the 106 specs mainnet ran from the dTAO start to 2026-11-12. A row holds metadata only once a read has decoded with its spec, at most about 0.45 MB each, so under 50 MB.

Provision 100 GB of disk for release 2, and check the estimate after the first backfill.
