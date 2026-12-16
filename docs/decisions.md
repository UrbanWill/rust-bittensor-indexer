# Decisions

One entry per architecture decision of the indexer. Each entry gives the decision, the reason, and the alternatives considered. The entries are grouped by topic: scope, decoding, data model, storage, the runner, node access, the API, configuration and workspace, and fixtures.

## D1. Define compatibility by tao-data-api's five calls

Superseded by [D38](#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal).

**Decision.** The indexer is compatible when tao-data-api can point `INDEXER_DATA_API_1` or `INDEXER_DATA_API_2` at it and get its five calls answered with the same paths, response shapes, and values as the squid gives. The five routes are `GET /pools`, `GET /validators`, `GET /subnets/{netuid}/validators`, `GET /validators/{hotkey}/subnets`, and `GET /v1/subnet-identities`, at the host root. Nothing else about the squid is a contract. The squid is a data reference for the meaning of each value.

**Reason.** tao-data-api is the only consumer we replace the squid for. It reads the indexer through one module of its own. A contract defined by the consumer can be tested, by running its Zod schemas and comparing live responses. "Match the squid" cannot, because the squid has many routes and behaviors that tao-data-api does not read.

**Alternatives considered.**
- *Serve the squid's GraphQL API.* tao-data-api never calls it. It would add a second query language and a second schema to keep in step.
- *Serve every squid REST route.* Only the five routes have a consumer. The others would freeze shapes that nothing depends on.
- *A new native contract and a migration of tao-data-api.* It moves the work to another repository and delays the replacement.

## D2. Read state only in release 1, and index events and positions in release 2

See [D38](#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal), which says what this decision becomes now that compatibility with the squid is not a goal.

**Decision.** Release 1 runs five jobs that read chain state, namely `prices`, `validators`, `epochs`, `baskets`, and `identities`. It decodes no events. The `events` job, the position folder (D12), the reconciler (D13), and the tables they write belong to release 2.

**Reason.** No compat route reads an event, a fact, or a position. The event pipeline and the positions also hold the hardest correctness problems, such as metadata at runtime upgrades, stake changes with no event, and folds that go negative. Release 1 can ship once the state reads are right, and release 2 can solve those problems without blocking the replacement.

**Alternatives considered.**
- *Ship both pipelines in release 1.* It delays the replacement for data that tao-data-api never reads.

## D3. Set the milestone scope by what release 1 reads

**Decision.** The milestones M0 to M3 are those of the [roadmap](design/10-roadmap.md). M1 includes the `api` crate with `GET /status` only. M1 starts `prices` at the head, and M2 adds the history windows (D14). A checkpoint's `start_block` never moves, so the M1 database is dropped before M2. Release 1's windows reach back only to block 9,260,462 at the measured head, so release 1 reads specs 475 to 490 and nothing older. M0 keeps the older eras (pre-290, 290, 391, 423, pre-261, and the `weights` basket shape), because the decode table already covers them and release 2 needs them. Release 1's tests exercise the fixtures of specs 475 to 490, and the older fixtures exist for release 2.

**Reason.** M1 and M2 need a way to show progress, and an ops router serves `/status` with no compat route. `prices` started at the head passes M1's lag check and fails only readiness. At head 9,490,862, measured on 2026-11-12, the 31-day window starts at 9,260,462 (spec 475) and the `prices` window at 9,469,262 (spec 488). Spec 441 begins at 8,765,683, before the window, so the `baskets` floor never binds in release 1. The decode table passes 35 of 35 cases across every era of every item, and it decodes each of its 8 upgrade blocks by D6.

**Alternatives considered.**
- *Drop the pre-475 eras from M0.* Release 2 needs them, and the decode table covers them at no extra cost.
- *Serve `GET /status` from M3, with the compat routes.* M1 and M2 then have no way to show progress.

## D4. Index finalized blocks only

**Decision.** Every worker reads only up to the finalized head.

**Reason.** A finalized block cannot be reverted, so the indexer needs no rollback logic. The cost is about two blocks, roughly 24 seconds, of extra lag. Nothing we serve needs fresher data.

**Alternatives considered.**
- *Index the best head and roll back on a reorg.* It needs the parent hash check on every block, an undo record for every fold, and tests for reorgs of every depth. It stays on the roadmap after the first release.

## D5. Decode with subxt and our own structs, not subtensor crates

**Decision.** Decode events with `subxt` 0.50, and storage and runtime API results with `frame-decode`, into structs we define with the `#[derive(DecodeAsType)]` of `scale-decode`. Use one struct per shape change, decoded with the metadata that D6 selects. Copy `TaoBalance` and `AlphaBalance` (as `Rao` and `Alpha`), `NetUid`, `SafeFloat`, and `Balancer` from subtensor into `domain`.

**Reason.** Subtensor's crates describe only the current runtime, so they cannot decode old blocks. They also pin a fork of the Polkadot SDK and bring about 1,650 packages with them. Our structs depend only on the encoding, which changes rarely and visibly.

**Alternatives considered.**
- *Depend on `node-subtensor-runtime` or `pallet-subtensor`.* One version only, a fork pin, and a lockstep upgrade with every chain release.
- *Generate types for every spec with `subxt` codegen.* This is what the reference squid does with about 60 versions. It produces a large amount of generated code where most versions are identical.
- *`bittensor-rs`.* It generates from the latest metadata only.
- *`sdk/bittensor-core`.* Its output is untyped values shaped for the Python SDK. It is not published, and its default features pull in OpenSSL and timelock cryptography.

## D6. Decode storage and events with the executing spec, and runtime APIs with the block's own spec

**Decision.** Storage and events of block n decode with the metadata of the spec that executed n, which is the state spec of n's parent. Runtime API calls at n use the metadata of n's own state spec, because the node runs the new code. `SpecAt { executed_by, state }` keeps both numbers, and `BlockRef` carries it. Storage decodes raw bytes through `frame-decode` with a `subxt::Metadata` we pick.

An item that the metadata in use does not declare is absent, and no decoder substitutes a default for it. A row that requires an absent item is not written. A row for which the item is optional is written without it. Four items are optional:
- `SubnetTaoProvided` and `SubnetAlphaInProvided`. Without them the reserve sum has no provided term.
- `SubnetEmaTaoFlow`. Without it `ema_tao_flow_bits` is `NULL`.
- `TotalHotkeyAlphaLastEpoch`, which is absent before spec 261. The decoder returns `None`. Release 1 never reads that era, so `stake_at_epoch` is `NOT NULL`. A job that reads it stores `NULL` ([D96](#d96-store-a-dividend-before-spec-261-with-no-stake)).

A declared item with no stored key reads as its metadata default. The product decodes raw bytes, so our code applies that default.

**Reason.** At an upgrade block u the storage is still pre-migration. `System.LastRuntimeUpgrade` still names the old spec at u, and the items that the new spec adds have 0 keys until u+1. Key counts show this at 4,920,350 and 5,947,548 and at 8,486,593. At 4,920,350 a decoder that defaults an absent value returns a price of 0 for every subnet, with no error. The parent's metadata decodes the events of all 106 upgrade blocks with 0 bytes left, and the block's own metadata fails at 13 of them. One subxt `Config` hook takes one spec per block number and uses it for events and storage alike, so it cannot serve both specs.

A metadata default is not always zero. With no stored key, `Delegates` decodes from its default bytes to 11,796, and `TaoWeight` to 971,718,665,099,567,868.

The decode evidence:
- The decode table holds 35 cases and passes 35 of 35. 27 decode by this rule. At 19 of those the two rules pick the same spec, and 8 sit on upgrade blocks where they differ. The other 8 decode the same 8 upgrade blocks by state spec, for comparison.
- In release 1's window, at all 10 upgrade blocks of specs 477 to 490, every storage item release 1 reads is declared under both the executing spec's and the state spec's metadata. Items of other eras, such as the provided reserves, are declared under neither. Every key of every map decodes to equal values under both. The maps were read whole, for example 333,510 `Owner` keys.
- At 7 older upgrade blocks (4,920,350, 5,947,548, 7,063,679, 7,782,857, 8,486,593, 8,765,683, and 9,088,597), on maps sampled at 2,000 keys, no value differs either. There the two rules differ in what they can see. An item that only the state spec declares holds 0 keys, while an item that only the executing spec declares still holds data, such as 2 `SubnetIdentitiesV2` keys at 7,063,679 and 129 `SubnetTaoProvided` keys at 8,486,593. A reader that used the state spec would miss those.
- No item release 1 reads changes shape across specs 475 to 490, checked on all 11 mainnet specs in that range.

**Alternatives considered.**
- *The block's own spec for state and events.* One rule for every read, but storage at an upgrade block still has the old layout, and events fail to decode at 13 of 106 upgrade blocks.
- *One subxt `Config` hook for every read.* It answers with one spec per block number, and a block needs two.
- *Default an absent item to zero.* The upgrade block then gives silent zero prices.

## D7. Fetch metadata with `Metadata_metadata_at_version`

**Decision.** Fetch metadata with `state_call("Metadata_metadata_at_version", SCALE(v: u32), hash)` and decode the answer as `Option<Vec<u8>>` holding `RuntimeMetadataPrefixed`. `v` is the highest value from `Metadata_metadata_versions` after dropping `4294967295`. Metadata for the events of block n is the same call at n's parent hash (D6). The versions by era are `[14, 15]` for specs 219 to 277, `[14, 15, 4294967295]` for specs 290 to 323, and `[14, 15, 16]` for specs 326 to 490.

**Reason.** `state_getMetadata` returns V14, which lists no runtime APIs, so a job cannot ask the metadata whether an API exists. `Metadata_metadata_at_version(15)` lists 19 runtime APIs at spec 233 and 26 at spec 490. subxt picks the version in the same way. V16, fetched for the 48 recorded specs from 326 to 490, decodes the 35 cases of the decode table with output identical to V15 and gives the same shapes.

**Alternatives considered.**
- *`state_getMetadata`.* One plain call, but it returns V14 with no runtime API list.

## D8. Find the spec table by bisection over `:code`, and persist only the specs a job window touches

**Decision.** `runtime_version.first_block` is the upgrade block, the first block whose state reports the spec. The spec executes from `first_block + 1`. The table is found by bisection over `state_getStorageHash(":code")`, with `state_getRuntimeVersion` at n−1 and n to confirm each boundary. D44 replaced the rest of this paragraph: how a run learns an upgrade, and what it stores. The first version hashed `:code` at each range end and at each new head, and `chain` returned a `NewRuntime` with the metadata of each spec it found.

The product's committed spec file is `fixtures/specs.csv`. `bt-indexer chain specs --from 4920349` writes it by bisection. Its first row is a base row: spec 219 at block 4,920,349, the spec in force at the start block, so `executed_by(4920350)` is 219. The other rows are the 106 mainnet specs, 233 to 490, from dTAO to 2026-11-12, as the bisection of 2026-11-12 found them. They span about 4.57 million blocks, from 4,920,350 to the head of 2026-11-12 (D3).

The in-memory table was seeded from `fixtures/specs.csv` and held every row of the file, from M0. From M1, `runtime_version` got a row, with its metadata, only for a spec that a job window touched. D44 replaced both rules: `runtime_version` is the one table and holds every row, and a row gets its metadata when a read first decodes with the spec. The file has 107 rows.

The table gives these boundaries:
- Baskets drop `weights` at mainnet spec 464 (block 9,088,597). Mainnet ran 459 and then 464.
- `Delegates` is `u16` through spec 424 and `PerU16` from spec 432 (block 8,636,190). The `NetUid` newtype also starts at 432.

**Reason.** A spec learned when a reader first sees it is wrong for a sparse or late reader. A reader of every 100th block first meets spec 490 at 9,478,300, but 490 first executed at 9,478,218. `epochs` would store 9,260,462 for spec 475, but 475 first executed at 9,233,782. Upgrades come as close as 2 blocks apart, so only a check per range end rules out a new spec. `chain` may not depend on `store`, so it cannot fill the table itself.

A table with no row below 4,920,350 leaves `executed_by(4920350)` undefined, and `OfflineClient::at_block(4920350)` then fails with `SpecVersionNotFound`. The base row defines it. 219's true upgrade block is earlier and is not needed. The in-memory table holds every row, so `executed_by(n)` is defined for every block.

On the keyed archive node the whole `:code` bisection took 3,222 calls and about 1 minute, plus about 11 minutes of version checks. On a warm node one `:code` hash took 0.28 to 0.35 s and one runtime version 0.28 to 1.46 s.

Release 1 reads only specs 475 to 490, which are 11 specs and about 5 MB of metadata ([storage](design/04-storage.md), D3). The metadata of the other specs would cost node calls and disk for specs that no release 1 job decodes.

**Alternatives considered.**
- *Store `first_block = n` when a spec is first seen.* No table to build, but it records a late block for any reader that skips blocks.
- *Bisect over `state_getRuntimeVersion`.* Each call costs more than a `:code` hash, and at 6 concurrent calls it found no boundary in 23 minutes.
- *Have `chain` write `runtime_version`.* `chain` may not depend on `store`.
- *Persist every row of `fixtures/specs.csv` at first start.* It fetches about 96 metadata blobs that release 1 never uses.

## D9. Prefer runtime APIs over raw storage

**Decision.** Read state through runtime APIs where they exist at the block's spec, and fall back to storage for older specs.

**Reason.** The runtime keeps its APIs stable while it renames and migrates storage. The reference squid moved its price reads to `SwapRuntimeApi` after `AlphaSqrtPrice` was removed. `AlphaV2` holds shares, not alpha, and `get_stake_info_for_coldkeys` returns alpha directly.

**Alternatives considered.**
- *Storage only.* Every storage migration becomes an indexer change.

## D10. Read prices from the runtime API, not from V3 storage math

**Decision.** The `prices` job reads `SwapRuntimeApi.current_alpha_price_all` from spec 391 and `SwapRuntimeApi.current_alpha_price(netuid)` per subnet for specs 290 to 390 (`pallets/swap/runtime-api/src/lib.rs:29-30`). Spec 290 is the first mainnet runtime with that API, which git dates to the spec 283 commit. Before spec 290 it computes `SubnetTAO × 10^9 / SubnetAlphaIn`, because the provided items do not exist yet. The job picks the era from what the block's metadata declares, not from the spec number. The runtime API returns 10^9, a price of 1, for a subnet whose mechanism is not 1 (`pallets/swap/src/pallet/impls.rs:22-36`, `runtime/src/lib.rs:2874-2878`). At an upgrade block the price items can be absent, and `prices` then writes no row (D6).

In release 2, `prices` keeps full history (D14). The per-subnet era of specs 290 to 390 then costs one runtime API call per subnet per block. That is 234,919,552 price calls, about 23 days at 120 calls a second (D23), which is a floor. The figure counts the 128 price calls per block. With the 3 fixed calls a block costs 131. Release 1 is not affected. [D94](#d94-compute-every-price-before-spec-391-from-storage-in-the-chains-own-steps) decides how release 2 prices that era. It computes the same numbers from storage, at 5 calls a block, and uses the same steps before spec 290.

**Reason.** This follows D9. The runtime API is the chain's own price, so we do not reimplement the swap math of each era. The squid computed its V3-era prices from `AlphaSqrtPrice` storage, so our historic prices can differ from its stored values by 1 rao. `/pools` reads only the last 26 hours, which are all in the runtime API era, so no compat value changes.

**Alternatives considered.**
- *Copy the squid's `AlphaSqrtPrice` math.* It matches old squid rows to the rao, but it reimplements chain math that the runtime already exposes, and no compat value depends on it.

## D11. Stop on a decode error

**Decision.** A decode failure on an indexed event stops the event pipeline. The process exits, and it fails the same way after a restart until a decoder that handles the block is deployed.

**Reason.** A skipped staking event makes positions wrong, and nothing shows it. A stop raises an alert within minutes, and the checkpoint stays before the bad block.

**Alternatives considered.**
- *Skip and record the failure.* Wrong data looks the same as correct data.

## D12. Separate facts from folds

**Decision.** Workers that write facts do not depend on block order. One worker, the position folder, computes positions in strict block order. One worker inserts the rows of each table, and no two workers write the same column. This is release 2 work (D2).

**Reason.** Blocks can be fetched concurrently without breaking positions, because only the folder depends on order. No two workers write the same column, so there are no locks or conflicts between them. The reconciler sends corrections through `position_settle`, so the folder stays the only writer of `position` (D13).

**Alternatives considered.**
- *Update positions in the event pipeline's transaction.* Simple, but every fact write is then tied to the fold's strict order, and the reconciler becomes a second writer of `position`.

## D13. Correct positions from chain state on a schedule

**Decision.** In release 2, the reconciler reads true positions from `StakeInfoRuntimeApi` and writes them as settles. The position folder asks for each reconcile and applies each settle.

- The folder writes the reconcile requests of a block itself, in its own transaction, and waits until the reconciler has fulfilled them before it applies the block.
- An event that moves stake without an amount reconciles the coldkeys it touches. A hotkey swap reconciles every coldkey with a position on the old or the new hotkey. For `HotkeySwappedOnSubnet` the scope is that netuid.
- Every 7,200 blocks, about once a day, the folder requests every coldkey that is a key of `StakingHotkeys`.
- A settle zeroes the positions of a reconciled coldkey that are absent from the runtime API response.
- The folder subtracts with `checked_sub`. On underflow it stores 0 and adds the missing amount to `position.shortfall`. The next settle resets `shortfall`, and its `drift` includes the missing amount.

**Reason.** Events do not cover every change to stake. Hotkey swaps carry no amounts, emissions add stake on every epoch, and migrations rewrite stake. Every coldkey that gains stake by any path is a key of `StakingHotkeys`, so the daily set includes the coldkeys that hold only emissions and have no `position` row. The runtime API skips a position whose alpha is 0, so a settle zeroes what the response does not list. The reference squid patched the drift five times before it settled every holder from chain state. [Chain data](design/02-chain-data.md#watch-for-these-traps-in-the-data) cites each case in subtensor.

**Alternatives considered.**
- *Read every position from chain state at every block.* About 45,000 hotkey entries per read makes it too slow for backfill.
- *Trust events alone.* Positions drift, and nothing shows it.

## D14. Give each job a history window

See [D38](#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal), which says what this decision becomes now that compatibility with the squid is not a goal. [D45](#d45-configure-each-jobs-start-store-the-setting-with-the-checkpoint-and-find-a-window-by-chain-time) replaces the fixed histories and the margin of one day below with a start setting per job.

**Decision.** Each job declares its history. `Window(d)` starts `d` days plus one day of margin before the head. `Latest` reads only the newest scheduled block at or below the finalized head. `Full` starts at block 4,920,350. The start block is stored in the checkpoint row on the first run, so a restart does not move it. Windowed tables drop chunks older than the window plus 2 days. In release 1, `prices` keeps 2 days, `epochs` and `baskets` keep 31 days, and `validators` and `identities` keep the latest snapshot. Release 2 sets `prices` to `Full` for candles. D3 places the windows in the milestones.

**Reason.** The compat routes read at most the last 31 days. A full backfill from dTAO would read millions of blocks whose rows no route reads. A window cuts the backfill of a fresh install to 230,400 blocks for the longest window, and it keeps the database small.

**Alternatives considered.**
- *Backfill everything from dTAO.* Most of the reads produce rows that nothing serves.

## D15. One PostgreSQL database with TimescaleDB

See [D38](#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal), which says what this decision becomes now that compatibility with the squid is not a goal.

**Decision.** Store everything in PostgreSQL 17 with TimescaleDB. Time series go in compressed hypertables. Candles go in continuous aggregates, which arrive in release 2.

Later, only `subnet_price` and, since [D73](#d73-compress-epoch_dividend-after-7-days-by-subnet-and-drop-the-two-unused-time-indexes), `epoch_dividend` are compressed. `basket_snapshot` and `subnet_epoch` are hypertables without compression.

**Reason.** One system to run and back up. One transaction can cover a fact and the state it changes. `sqlx` checks every query at compile time. The estimated size fits PostgreSQL. The largest table of release 2, `subnet_price` with full history, is about 60 GB uncompressed at the measured head and about 6 GB compressed, so the deployment provisions 100 GB.

**Alternatives considered.**
- *ClickHouse for time series.* Faster scans, but a second database to run and to keep consistent with the first.
- *Redis as a response cache.* Responses change once per block, and tao-data-api already caches each route (D25).

## D16. Set the store's rules for migrations, writes, and tests

**Decision.** The image is pinned as `timescale/timescaledb:2.31.0-pg17`, digest `sha256:b56a3f51991df1f79d0c1a0841cad5c5fa8058fdd6a3ee6886394a6d4c174538`.

Migrations:
- `0001` starts with `CREATE EXTENSION IF NOT EXISTS timescaledb;`.
- The migration that creates each hypertable also creates its retention and compression policies. A later change uses `remove_retention_policy` and then `add_retention_policy`.
- Every release 1 and release 2 migration runs in a transaction, without `-- no-transaction`.
- `bt-indexer migrate` uses one connection and exits on error.
- The read-only API role is granted with `ALTER DEFAULT PRIVILEGES FOR ROLE <migrate role>`. [D75](#d75-connect-as-a-writer-that-owns-the-database-and-a-reader-that-only-connects-and-name-neither-in-a-migration) replaces this: migration `0021` grants `SELECT` to `PUBLIC`, and `deploy/roles.sql` lets only the reader connect.

Writes:
- A new checkpoint row is inserted with `last_block = start_block − 1`, `NULL` in `last_block_ts` and `target_block`, and `blocks_per_sec = 0`, using `ON CONFLICT (worker) DO NOTHING`. Before migration `0016` the two columns held `to_timestamp(0)` and `start_block − 1` (finding C7 of [improvements](improvements.md)).
- `identities` writes changed rows only and deletes vanished ones.
- `sqlx::Error::Io`, `sqlx::Error::PoolTimedOut`, and SQLSTATE 40001, 40P01, 57014, 57P01, 57P02, and 57P03 are classed as `Retry`.
- The `UNNEST` column builder asserts equal array lengths.
- Columns map as `TIMESTAMPTZ` to `DateTime<Utc>`, `INTEGER` to `i32`, `BIGINT` to `i64` through `try_from`, `NUMERIC(39,0)` to `BigDecimal`, `BYTEA` to `Vec<u8>`, and `REAL` to `f32`.
- Queries are `sqlx::query!` with a committed `.sqlx/` cache.

Tests:
- Each test gets its own database, cloned from a migrated template database, on one container per test binary. Since finding H1 of [improvements](improvements.md), one server that `scripts/test-db.sh` starts can serve every test binary of a run.

**Reason.** Each rule answers a behaviour of TimescaleDB 2.31.0 on PostgreSQL 17.
- A database made from `template0` has no extension.
- A hypertable holds one retention policy. A second `add_retention_policy` fails with 42710, so a change removes the policy first.
- A failed `Migrator::run` keeps its advisory lock on the pooled connection, and a second run on another connection waits indefinitely.
- Default privileges apply only to tables that the named role creates.
- A checkpoint row without the three values fails with 23502.
- Replacing the whole identity set moves `updated_block` on every row.
- A lost connection arrives first as 57P01 and then as `Io(UnexpectedEof)`. 57P02 and 57P03 are in the list by class, because they also mean the server went away. `PoolTimedOut`, 40001, 40P01, and 57014 are transient, and a retry of the whole batch writes the same rows.
- `UNNEST` accepts arrays of unequal length instead of rejecting them, and a NULL reaches the column.
- A container per test takes 2.84 s, a database created and migrated per test takes 103 to 184 ms, and a clone of a migrated template takes 28 ms.

**Alternatives considered.**
- *Replace the identity set on each read.* One statement, but `updated_block` loses its meaning.
- *A container or a schema per test.* A container is 100 times slower than a template clone, and a schema per test needs a `search_path` in every connection.

## D17. Run every job on one runner, with no parallel backfill

**Decision.** One runner runs every job, from `prices` in release 1 to `events` in release 2. A job turns a block into rows. The runner reads blocks with bounded concurrency in block order, and one writer commits the rows and the job's checkpoint in one transaction. No job splits its range into parallel parts. D18 gives the runner's shapes, and D23 the concurrency defaults.

**Reason.** The event pipeline and the snapshot pipeline do the same thing, so one runner gives one place for backpressure, shutdown, failure handling, and progress. Parallel parts put no more calls in flight than one pipeline of the same total concurrency, under the same permits and rate cap. They therefore add code and no speed. Without them, every checkpoint is a contiguous frontier.

**Alternatives considered.**
- *Separate event and snapshot pipelines.* Two implementations of the same loop, with two sets of bugs.
- *Split a backfill into parallel block ranges.* No gain in throughput, and a checkpoint that can move past blocks no part has written.

## D18. Give every job one trait, and build the runner from a spawned read stage and a batching writer

**Decision.** The runner uses these shapes:

```rust
pub trait Job: Send + Sync + 'static {
    const NAME: &'static str;
    type Rows: Send + Sync + 'static;
    fn schedule(&self) -> Schedule;
    fn history(&self) -> History;
    fn read<S: BlockSource>(&self, chain: &Chain<S>, at: BlockRef) -> impl Future<Output = Result<Self::Rows, ChainError>> + Send;
    fn block_ts(rows: &Self::Rows) -> Timestamp;
    fn write(&self, tx: &mut PgTransaction<'_>, batch: &[Self::Rows]) -> impl Future<Output = Result<(), StoreError>> + Send;
}
pub enum Schedule { EveryBlock, Every(NonZeroU32) }
pub enum ToWriter<R> { Rows(BlockNumber, R), End }
pub fn spawn_read<J: Job, S: BlockSource>(job: Arc<J>, chain: Arc<Chain<S>>, n: BlockNumber)
    -> AbortOnDropHandle<Result<J::Rows, ChainError>>;
pub async fn retry_with_backoff<T, E, F, Fut>(policy: &RetryPolicy, token: &CancellationToken, retried: &Retried<'_>, op: F) -> RetryOutcome<T, E>
where E: HasDisposition + Display, F: FnMut() -> Fut, Fut: Future<Output = Result<T, E>>;
```

- `Chain<S: BlockSource>` is generic over its source, and so is `Job::read`.
- Each read is `tokio::spawn(async move { .. })` over `Arc<J>` and `Arc<Chain<S>>`, held in `tokio_util::task::AbortOnDropHandle`.
- The read side sends `ToWriter::End` before it drops its sender. A writer that sees the channel close without `End` returns `RunnerError::UpstreamClosed`.
- The writer's `next_event` is `select!` with `biased;`, then cancel, then deadline, then `recv`. The commit runs outside the `select!`.
- Rows alive peak at `batch_blocks + channel_capacity + concurrency`.
- In `retry_with_backoff`, only the backoff sleep selects on the token. It returns `RetryOutcome::Done`, `Failed`, or `Cancelled`, so a caller never guesses a cancel from an error. `Chain::call` turns `Cancelled` into `ChainError::Cancelled`, which holds the last error.
- A signal shutdown that has to abort a task at `shutdown_timeout` logs a warning that says how many tasks it aborted, and exits 0.
- A cancel during a commit backoff gives up the batch and exits 0. The writer stops cleanly on `RetryOutcome::Cancelled`. `Failed` stays an error, so a fatal error such as SQLSTATE 23505 during shutdown exits 1.

**Reason.** Each shape answers a constraint of the runner.
- Tests drive reads through `BlockSource`, so `Chain` is generic over the source. `Chain<S>` runs with a fake source.
- `tokio::spawn` needs a `'static` future, so each read owns its job and its chain through `async move` over `Arc`s.
- The batching writer holds `&[Rows]` across `write().await` in a spawned task, so `Rows` must be `Sync`.
- A plain `JoinHandle` detaches its task on drop, so a stopped read stage would leave reads running that hold their permits.
- A commit inside a `select!` branch is lost with its batch when another branch wins. With `recv` before the deadline, a busy channel never lets the deadline win, and the first commit holds 100,000 blocks against 1.
- `Every(0)` would divide by zero in `newest_scheduled`, hence `NonZeroU32`.
- In a test with a `batch_blocks` of 500, a `channel_capacity` of 256 and a `concurrency` of 32, a stalled writer holds rows alive at 788, which is 500 + 256 + 32.
- The shutdown exits are safe, because writes are idempotent and an abort rolls back its transaction. After a cancel in a commit backoff the next run writes the same blocks again, and the process exits 0 through the writer and the supervisor.

**Alternatives considered.**
- *A concrete `Chain` in `Job::read`.* A shorter signature, but a test source cannot drive it.
- *A `JoinHandle` per read.* It keeps permits after the read stage stops.
- *A commit inside a `select!` branch.* It loses the batch when another branch wins.
- *Exit 1 when shutdown aborts a task, or on a cancel during a commit backoff.* No data is at risk, and a warning says how many tasks were aborted.
- *Stop cleanly on any error once the token is cancelled.* A fatal error during shutdown would then exit 0.

## D19. Track the head by polling

**Decision.** The head tracker polls `chain_getFinalizedHead` every 3 s. It does not subscribe to finalized heads.

**Reason.** `BlockSource` has no subscription, so a tracker that subscribes cannot run on a test source. A subscription also ends on any socket drop. The reconnecting client yields one `DisconnectedWillReconnect` item and then ends the stream, and the plain client just ends it. Measured over 120 s, polling reached the same last head as a subscription, 2.1 s later on average and 3.5 s at most, and never went backwards. Each poll was one call of two node requests then. [D65](#d65-gate-each-node-request-not-each-call) counts the requests of a poll as they are now.

**Alternatives considered.**
- *Subscribe to finalized heads.* About 2 s fresher, but `BlockSource` cannot express it, and it would need its own resubscribe loop.

## D20. Measure lag and readiness against the schedule

[D46](#d46-make-readiness-mean-that-the-jobs-follow-the-head-and-report-each-jobs-history-apart-from-it) keeps the lag rule below and drops the history that readiness asked for next to it. [D70](#d70-derive-a-jobs-mode-and-use-one-rule-for-a-job-that-is-behind) replaces `max_lag_blocks` with `BEHIND_BLOCKS` and the table with `JobName`.

**Decision.** `newest_scheduled(schedule, head)` is the reference point. Percent done is `(last_block − start_block) / (newest_scheduled(schedule, head) − start_block)`, and 100 when the divisor is not positive. A job is behind when `last_block < newest_scheduled(schedule, head − max_lag_blocks)`. `bt-domain` holds one table from worker name to `Schedule`.

**Reason.** The checkpoint row does not hold the schedule, and the lag of an `Every(k)` job cannot be computed without it. Measured against the raw head, readiness fails the moment the head reaches the next scheduled block for the 100- and 500-block jobs, and stays failed until that snapshot commits. On synthetic heads, the rule above gives no false failure at 9,612,400 or 9,612,500, and real lag at 9,612,451 still fails. Percent done against the raw head prints 0.0 % for a caught-up `validators` job.

**Alternatives considered.**
- *Lag against the raw head.* No schedule table, but `/readyz` fails at every scheduled block for the 100- and 500-block jobs.

## D21. Call the node in two layers

**Decision.** A node call passes through two functions.

```rust
// crates/chain/src/source/subxt.rs. Used only by SubxtSource.
async fn classified<T>(method: &'static str, block: BlockNumber, spec: Option<SpecVersion>,
    request: impl Future<Output = Result<T, subxt::Error>>) -> Result<T, ChainError>;
fn classify(err: subxt::Error, method: &'static str, block: BlockNumber, spec: Option<SpecVersion>,
    elapsed: Duration) -> ChainError;

// On Chain<S>.
async fn call<T, Fut>(&self, method: &'static str, block: BlockNumber, request: impl FnMut() -> Fut)
    -> Result<T, ChainError>
where Fut: Future<Output = Result<T, ChainError>>;
```

- `SubxtSource` wraps each raw request in `classified`, which turns `subxt::Error` into `ChainError` by the arms of D22. No other code sees `subxt::Error`.
- `spec` is `None` for the calls inside `block_ref` and `finalized_head`, which run before any spec is known. `finalized_head` passes block 0.
- `Chain::call` wraps each `BlockSource` method in the retry. The `Gate` it passes to the method applies `rpc_timeout`, the permit, the rate token (D23), and the counters, `bt_rpc_disconnects_total` included, to each request ([D91](#d91-pass-the-request-gate-to-each-blocksource-method)).
- `Chain::for_worker(&self, worker: &'static str) -> Chain<S>` returns a `Chain` that labels its metrics with `worker`. `main` builds one per job with `J::NAME`, and one for the head tracker with `"head"`. They share the source, the metadata cache, and the limits behind `Arc`.

**Reason.** Each layer holds what only it can hold.
- `Chain<S: BlockSource>` is generic (D18), and every `BlockSource` method returns `ChainError`, so `Chain<S>` never holds a `subxt::Error`. Only `SubxtSource` does, so classification sits there.
- A hung call must time out on every source, `FixtureSource` included, so the timeout sits in the generic layer.
- A future runs once, so `call` takes a closure and makes a new future for each attempt.
- `classify` takes a block number and an optional spec, because a `BlockRef` does not exist yet for the call that makes it. `chain_getBlockHash` has a number and no hash, and `finalized_head` has neither.
- `chain.block_ref(n)` and `job.read(&chain, at)` carry no worker, so each `Chain` carries the `worker` label of `bt_rpc_requests_total`, `bt_rpc_in_flight` and `bt_rpc_permit_wait_seconds` itself.

The runner stages run with this shape on the keyed node, with a `SubxtSource` on the reconnecting client.

**Alternatives considered.**
- *One function that classifies, times out, and retries.* A generic `Chain<S>` never sees a `subxt::Error`, and a future passed in cannot be retried.
- *The timeout inside `SubxtSource`.* A hung call on `FixtureSource` would never time out.
- *A worker argument on every `Chain` method.* Every job's `read` would have to carry it.

## D22. Classify chain errors by what the node sends, and bound the client's waits with our own timeouts

**Decision.** `Disconnected`, `RateLimited`, and `Unknown` carry the `subxt::Error` they came from, boxed. `classify` (D21) has these arms:
- `DisconnectedWillReconnect` is `Disconnected`, wherever subxt nests it.
- The client's own `RequestTimeout`, in the reconnecting client's shape and the plain client's, is `ChainError::Timeout` with `after: elapsed`.
- A JSON-RPC error answer is read by its code and its message, in this order:
  - Code `-32029` or `-32004` is `RateLimited`. Both are in `RATE_LIMIT_CODES`, and `-32029` is the one the keyed node sends.
  - A message that holds `State already discarded` is `StatePruned { method, block }`.
  - A message that holds `UnknownBlock` or `unknown Block` is an unknown block.
  - Code `-32603` or `-32000` is `ServerError { method, block, code, message }`.
  - Any other answer is `Unknown`. That covers 4003 for a failing runtime API, 4002 for a `state_getKeysPaged` count above 1000, and every code with no arm.
- The two messages are matched under any code, and without regard to case.
- An unknown block is `BlockNotFound` when the block is at or below the highest finalized head that `finalized_head` has read on this `SubxtSource`. Otherwise it is `BlockPastHead`. A `null` in place of a block's hash, its header, or its `:code` hash follows the same rule.
- A `null` header for the hash that the node gave as its finalized head is `HeadNotFound`. So is an unknown-block answer to the two requests that read the head before its number is known.
- `ServerError`, `BlockNotFound`, and `HeadNotFound` are retried. `StatePruned` and `BlockPastHead` stop the process, and so does `Unknown`.
- A block above the finalized head of the node's latest answer is not looked up at all. D43 gives that rule and its two errors, `BlockNotFinalized` and `BlockPastHead`.
- `MetadataMissing` comes from the subxt error that means it. subxt's own `BlockNotFound` follows the rule for an unknown block.
- A decode error carries the spec of the metadata used for the decode. `DecodeError.spec` is `executed_by` for storage and events, and `state` for a runtime API result. `DecodeKind` derives `Debug, Clone, Copy, PartialEq, Eq`. Events decode with subxt 0.50.3's `decode_fields_unchecked_as::<T>()`.

The client is subxt's reconnecting client, behind the `reconnecting-rpc-client` feature, which the manifest names. It retries one URL forever and has no failover, so `chain.urls` holds exactly one URL, and a second one fails at load (D30). Our own timeouts bound every wait on it:
- Each call runs inside our `tokio::time::timeout` of `chain.rpc_timeout` (D21). A call made during an outage waits until then.
- `connect` builds the client with `ReconnectingRpcClient::builder().request_timeout(chain.rpc_timeout + 30 s)`, so our timeout fires first, and the `RequestTimeout` arm is a second line of defence.
- `connect` wraps the build in `tokio::time::timeout(chain.rpc_timeout, builder.build(url))`. On timeout it makes one plain `RpcClient::from_url` attempt and puts that attempt's error in the message. The message names the URL's index in `BT_CHAIN__URLS`, never the URL.

**Reason.** `Unknown` stops the process, so each error that a run can meet and outlive has an arm of its own.

The first version of this decision left every state error code and every server error as `Unknown`. It assumed one healthy archive node behind the key. Two starts on 2026-12-11 died on the first answer of another kind of node. A public archive node that lagged answered one call with `Internal error (-32603)`. A node that prunes state answered `UnknownBlock: State already discarded (4003)`. Finding B1 of [improvements](improvements.md) records both.

- `-32603` and `-32000` say that the node failed, not that the request is wrong. The same request can succeed on the next attempt.
- A block at or below a finalized head that the node reported exists. An answer that the block is unknown comes from a node that is behind that head, which one URL with several backends produces. A retry can reach a backend that has the block.
- A block above every head the process has seen may not exist. A command that is given such a number fails at once, and does not retry a block that will never come.
- `StatePruned` is not transient. A node that prunes state gives the same answer on every attempt, so a retry only delays the message. The remedy is an archive node in `chain.urls`, and a new URL takes a restart. The error therefore stops the process, and its message names the block and says that `chain.urls` needs an archive node. It is `StopProcess` and not `StopJob`, because one node serves every job.
- The node has no code of its own for a pruned state or an unknown block, so the message is the only evidence. A gateway in front of the node can pass the text on under a code of its own, so the message is matched under any code.
- `crates/chain/tests/node_errors.rs` sends each of these answers from a JSON-RPC server and asserts the variant and its disposition. The messages in it are written by hand after the two answers above, because the output of the two starts was not kept.

The other arms:
- A raw call in flight at a dropped socket fails with `DisconnectedWillReconnect`.
- The keyed node answers a rate limit with `-32029`. subxt's `is_rpc_limit_reached` matches only chainHead's `limitReached`, and subxt sends 1 request and gives up on `-32029`.
- Both clients have their own request timeout of 60 s, below `rpc_timeout`. A hung call fails at 60.00 s as `OtherRpcClientError(Client(RpcError(RequestTimeout)))`. With `request_timeout` above `rpc_timeout` the outer timeout fires first, and the arm turns the client's timeout into `Timeout`. When a node lists `archive_v1_*` methods, as the keyed node does, `runtime_apis().call_raw` tries `archive_v1_call` and then `state_call`, so it fails only after two client timeouts, 120 s at the default. Our outer timeout bounds it.
- An unknown hash, a pruned block, and a failing runtime API all answer code 4003 on the single-block reads, and an unknown block answers 4001 on `state_queryStorageAt`, so the code cannot tell them apart.
- `MetadataNotFound` comes only from `OfflineClient::at_block`, and a real call with no metadata registered returns it.
- `size_of::<subxt::Error>()` is 240 bytes, which trips `clippy::result_large_err` by value.
- A block number alone cannot fill `DecodeError.spec`, so `classify` takes the spec.

The client's waits:
- The reconnecting client retries forever inside `build` (`subxt-rpcs-0.50.3/src/client/reconnecting_rpc_client/mod.rs:331-334`), so without a timeout a wrong URL hangs at startup with no error. The URL can hold a key, so the error names only its index.
- After startup, a call on the reconnecting client whose handshake is rejected sees no error and waits until the outer timeout. The plain client returns an error at once.
- On the real gateway a wrong key gets `403 Forbidden` on the handshake. The reconnecting `build` stays pending, while the plain client returns `Rejected { status_code: 403 }` in about 0.3 s, and a wrong path gives 404 the same way. Neither error text holds the key or the host. Without the plain attempt, a wrong key waits the full `rpc_timeout` and reports only a timeout.
- A URL with no key is not rejected. It connects and runs at 10 calls a second, so it fails later with `-32029`, not at startup.
- The feature is opt-in. The client has no failover, and it holds a call through an outage.

**Alternatives considered.**
- *subxt's `is_rpc_limit_reached` for rate limits.* It never matches a JSON-RPC rate limit.
- *Keep every state error and server error as `Unknown`.* One answer of a node that lags stops every job.
- *Retry `StatePruned`.* The node answers the same until the retry policy gives up, and the operator learns the cause only then.
- *Retry every unknown block.* A command that is given a block number past the head would retry a block that does not exist.
- *Match the two messages only under 4003 and 4001.* A gateway that changes the code would turn a pruned state into a retry or into `Unknown`.
- *The client's default `request_timeout` of 60 s.* It fires before `rpc_timeout`, so the client, not our timeout, ends a slow call.
- *Move to the next URL after repeated failures.* subxt has no mechanism for it.
- *Call `build` with no timeout.* A wrong URL hangs the process with no error.
- *Report only the connect timeout.* A wrong key or path then waits 90 s and does not say which.

## D23. Cap the call rate with a one-token bucket, not only the calls in flight

**Decision.**
- `chain.rpc_max_per_second`, default `120`, sets a token bucket that every node call passes. The bucket holds at most one token, so calls start at least `1 / rpc_max_per_second` apart. A caller that finds no token takes the next free slot under the lock and sleeps until it, so callers are served in order.
- `chain.rpc_max_in_flight` defaults to `16`, and a job's backfill `concurrency` to `8`. A call takes its permit first and its rate token last.
- `chain.rpc_timeout` defaults to `90s` and covers the call only. The wait for a permit and a token is outside it and has no limit. `bt_rpc_permit_wait_seconds` shows that wait. D22 sets the client's own timeout above it.
- The bucket counts `BlockSource` calls. `finalized_head` is one call and two requests. [D65](#d65-gate-each-node-request-not-each-call) replaces this: the bucket, the permits, and the timeout count node requests.
- The bucket uses `tokio::time::Instant`, which advances on paused time in tests.
- `rand::rng()` is created inside the `backoff` call and never held across an await.

**Reason.** Measured on the keyed node on 2026-11-12, the limit is 200 calls a second per key (`x-ratelimit-limit-sec: 200`). A limited call answers JSON-RPC `-32029`, inside HTTP 429 over HTTP, and as a per-call error over WebSocket with the socket left open. 133 calls a second ran clean for 60 s. Permits alone do not bound the rate. A permit frees as soon as its call returns, and the p50 is 90 to 140 ms. The cap of 120 is 60 % of the limit, because the key is shared.

One `get_all_validator_baskets` call takes 8.7 to 33.5 s, depending on node load, and historic `state_call` latency varies from 0.3 s to 19 s for one call, hence 90 s.

The public archive node drew no limit error in three runs, the last of 47 calls mixing `state_getKeysPaged` and `state_call`. Release 1 runs on the keyed node.

The cap sets the floor of the release 1 backfill. About 757,672 calls take about 1 h 30 min to 1 h 45 min at 120 calls a second (649,384 calls at 2.53 `epochs` calls per block, 757,672 at 3.0). The `epochs` term of 3.0 calls per block, measured near the head, is an upper end, because a block at 9,260,000 took 2.53. [Ingestion](design/03-ingestion.md#estimate-the-backfill-time) gives the whole estimate.

The bucket, measured on 2026-11-13:
- With one token, a 1 s window at a cap of 120 holds 120 calls on paused time.
- On the keyed node, the most attempts started in any 1 s window was the cap plus one: 41 at 40, 11 at 10, 3 at 2, and 2 at 1.
- With the permit first, a caller that queues for a permit holds no token. At a cap of 10 with 2 permits, 12 readers and two slow calls, 10 calls started in one window.
- At a cap of 1 with 8 reads, each call waits 9 s for its token under a 5 s `rpc_timeout`. With the timeout around the call only, all 85 attempts succeed and the run exits 0.
- One `finalized_head` attempt takes one token and makes two node requests, counted through a proxy.
- `ThreadRng` is not `Send`, so a generator held across the backoff sleep would keep a read from being spawned. `backoff(policy, attempt, &mut rand::rng())` creates and drops it in one statement.

**Alternatives considered.**
- *Bound the load with permits alone.* The rate then grows as latency falls, and the node answers `-32029`.
- *A shorter `rpc_timeout`, such as 30 s.* The basket call alone takes up to 34 s.
- *A bucket that holds a second of tokens.* It absorbs bursts, but it lets twice the cap into one window.
- *The token before the permit.* Calls that wait for a permit keep their tokens, and a window holds twice the cap.
- *A timeout that also covers the wait.* It stops the process when the cap is far below demand.

## D24. Axum for the API

**Decision.** Serve the API with Axum 0.8 and `tower-http` middleware.

**Reason.** Axum runs on the same Tokio and `tower` stack as the rest of the workspace. `tower-http` provides tracing, request IDs, compression, and CORS as layers, and tower provides the request timeout (D25). `utoipa-axum` builds the router and the OpenAPI document from the same functions.

**Alternatives considered.**
- *Actix Web.* It works well, but it has its own runtime model and middleware system, separate from the `tower` stack the rest of the workspace uses.

## D25. Shed load on the compat routes, and do not rate-limit or cache in process

See [D38](#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal), which says what this decision becomes now that compatibility with the squid is not a goal. [D48](#d48-store-the-sums-behind-an-epoch-apy-and-bring-them-up-to-date-in-every-commit-of-the-epochs-job) stores the sums behind the epoch APYs when the `epochs` job writes, so the stake routes no longer sum raw rows per request. This decision left a cache out because tao-data-api cached each route, and that reason is gone. A response cache is still finding E4. [D49](#d49-let-in-no-more-requests-than-the-pool-serves) replaces the limit of 64 requests on 20 connections, and answers a pool that stays full with `server overloaded`. [D50](#d50-tag-each-answer-with-the-commits-it-was-computed-from-and-keep-its-encoded-bodies) adds the response cache that this decision left out.

**Decision.** The API limits concurrent requests on the compat routes and answers the overflow with 503 at once. The API pool's `acquire_timeout` is 2 seconds, shorter than the 10 second request timeout. Release 1 has no per-IP rate limit and no in-process response cache.

`HandleErrorLayer`, tower's `TimeoutLayer`, `load_shed`, and `GlobalConcurrencyLimitLayer` wrap the compat router only. Request ID, trace, metrics, propagate, CORS, catch panic, and compression wrap everything. `/healthz`, `/readyz`, and `/status` stay up under overload. A query cut by `statement_timeout` (SQLSTATE 57014) maps to `Unavailable`, 503 with `Retry-After: 1`. [API](design/05-api.md#middleware-stack) gives the layer order.

**Reason.** Without a limit, requests queue on the pool. 939 requests waited at once, and 600 timed out after 10 to 12 seconds. With shedding, at most 64 waited and the rest got 503 within 2 seconds.

The health checks sit outside the shed stack, because an orchestrator could otherwise restart a process that is only busy. At a limit of 4 and 8 held requests, `/pools` answers 503 while `/healthz` and `/status` answer 200.

A query cut by `statement_timeout` is load, not a bug, so it answers 503 and stays out of the error rate.

tao-data-api is one client behind one address, and it has its own per-client limiter. A per-IP limit at the indexer would throttle that one client. tao-data-api also caches each route for 5 to 15 minutes and lets concurrent requests wait on one refresh, so an indexer cache would save almost nothing.

**Alternatives considered.**
- *`tower_governor` per client IP.* It throttles the one real client, and behind a proxy every client shares one IP.
- *A `moka` cache keyed by block, with ETags.* It adds invalidation rules for a load that tao-data-api's own cache already absorbs.
- *One shed stack over every route.* Less wiring, but an overloaded process then answers `/healthz` and `/status` with 503.
- *A limit per route with the plain `ConcurrencyLimitLayer`.* It sheds within a route and limits each route separately, so the routes do not share one limit.
- *tower-http's `TimeoutLayer`.* Deprecated since 0.6.7, and it answers 408 with no body.

## D26. Set `Cache-Control` on successful compat responses only

See [D38](#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal), which says what this decision becomes now that compatibility with the squid is not a goal. [D50](#d50-tag-each-answer-with-the-commits-it-was-computed-from-and-keep-its-encoded-bodies) keeps the rule that an error carries no `Cache-Control`. It replaces the one `max-age=12` with a value per route, adds the `ETag`, drops the `map_response` layer, and gives the ops routes `no-store`.

**Decision.** `Cache-Control: public, max-age=12` goes on successful (2xx) compat responses only. A 400 or a 503 never carries it, and the ops routes never do. A `map_response` layer on the compat router sets the header when the status is a success.

**Reason.** A 400, or the 503 that a handler answers for a pool timeout, must not be cacheable, or a client could cache an error for one block time. The `map_response` layer sets the header on 2xx responses and on nothing else.

**Alternatives considered.**
- *`SetResponseHeaderLayer::overriding` on the compat router.* One line, but it marks errors as cacheable.

## D27. Hold amounts in `u128`, and write the format helpers lint-clean

See [D38](#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal), which says what this decision becomes now that compatibility with the squid is not a goal.

**Decision.** `AmountString` wraps a `u128` with `From<u64>`. The format helpers in `bt-domain` take their scale as a const generic, for example `fmt_scaled<const SCALE: u32>(value: u128)`, and pass `clippy::arithmetic_side_effects` as they stand.

**Reason.** `global_weighted_stake` is a `NUMERIC(39,0)` `u128`. A stored value of 18446744073709551620 serves only through `AmountString(u128)`, and a `u128` written as a JSON number fails tao-data-api's Zod schema. The helpers pass the lint and match the squid on 27,026 rows. A runtime `scale` panics at 39, and a `const SCALE` turns that into a compile error.

**Alternatives considered.**
- *`AmountString` over `u64`.* It cannot hold `global_weighted_stake`.
- *`#[expect(clippy::arithmetic_side_effects)]` on helpers that take a runtime `scale`.* It passes the lint, but it keeps the panic at a `scale` of 39.

## D28. Anchor APY on the indexed head and break rank ties by hotkey

See [D38](#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal), which says what this decision becomes now that compatibility with the squid is not a goal. [D40](#d40-annualize-a-yield-over-the-span-the-indexer-covers) keeps the anchor and sets where the window starts.

**Decision.** These are deliberate deviations from the squid.

- The APY routes anchor both the 30-day row filter and the annualizing window at the chain time of the newest block the job has committed, never at `now()`. Validator APY uses the `epochs` checkpoint and root APR uses the `baskets` checkpoint ([analytics](design/08-analytics.md#numbers-the-five-routes-serve)).
- `rank` in `GET /validators`, and the order of rows with equal stake, break ties by `hotkey`. `GET /validators/{hotkey}/subnets` breaks ties by `netuid`.

**Reason.** The squid filters epoch rows by wall-clock `NOW()` but annualizes over a window that ends at its indexed head. When it lags, it counts fewer epochs over the same window. When the indexer is caught up, our anchor matches the squid within about 24 seconds of window. When it lags, ours stays consistent with itself. The squid's `ROW_NUMBER()` has no tiebreaker, so its order for tied rows is arbitrary, and any fixed order is one it could return.

**Alternatives considered.**
- *Copy `NOW()`.* A lagging indexer would report a lower APY for no reason in the data.
- *No tiebreaker.* Rank would change between two identical requests, and golden tests could not pin it.

## D29. Return a null APY where the squid's SQL errors

See [D38](#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal), which says what this decision becomes now that compatibility with the squid is not a goal.

**Decision.** At a 100 % take with 10 or more earning epochs, the gross APY of that row is `null` and the net APY is computed. When the compounded value overflows, both are `null`. `compat diff` treats a squid 500 on those rows as expected. APY fields compare through `apy_matches`, never `==`. This is a deliberate deviation from the squid, like those in D28.

**Reason.** In both situations the squid's SQL raises an error, `division by zero` or `value out of range: overflow`, and the error fails its whole route. Where the squid returns a value, in 27 of 30 cases, our formula equals the squid's own SQL on PostgreSQL 17, with a largest relative difference of 1.0e-12. serde_json writes `0.0` where the squid writes `0`, and `serde_json::Value` treats the two as different.

**Alternatives considered.**
- *Copy the squid's error.* One row would fail the whole route.
- *Compare APY values with `==`.* `0.0` and `0` differ.

## D30. Read the node URLs, the database URL, and the API address from config

**Decision.**
- `chain.urls` holds exactly one URL, as a bare string or as a list of one. A string is split on commas. A value that holds two or more URLs fails at load. The message names `chain.urls`, gives the count, says that failover between nodes does not exist yet, and prints no URL. A test loads the bare form, and a test loads two URLs in both forms and reads the message.
- `database.url`, set as `BT_DATABASE__URL`, is a config key. `serve` reads the same key. The deployment gives `serve` the URL of the read-only API role, and `ingest` and `migrate` the URL of the writer role.
- `api.listen_addr`, default `0.0.0.0:8080`, is where `serve` binds.
- Tests do not call `std::env::set_var`. They use `figment::Jail`.
- `load()` boxes the figment error.

**Reason.**
- With `Env::prefixed("BT_").split("__")` and `urls: Vec<Url>`, `BT_CHAIN__URLS=wss://example.invalid:443` fails with `invalid type: found string "wss://example.invalid:443", expected a sequence for key "CHAIN.URLS"`, and only `BT_CHAIN__URLS=[wss://example.invalid:443]` loads. The key accepts both forms, so a bare URL loads too.
- The client connects to one URL and never moves to another (D22). The key used to accept several URLs and use only the first, so an operator who set two got no failover and no message (finding B3 of [improvements](improvements.md)). An error at load says so before any job starts. The key keeps its plural name and the config type still holds a list, so failover can come later without a new key.
- By the `__` rule, `BT_DATABASE__URL` is the key `database.url`. The API connects as a read-only role (D16), so `serve` gets a URL of its own from its environment.
- `serve` needs a bind address, and the compose table publishes 8080.
- `std::env::set_var` is `unsafe` in edition 2024, and the workspace sets `unsafe_code = "forbid"`.
- The figment error trips `clippy::result_large_err` by value.

**Alternatives considered.**
- *A list-only `chain.urls`.* A bare `export BT_CHAIN__URLS=wss://...` then fails at start.
- *Accept several URLs and use the first.* The second URL is never used, and nothing says so.
- *Accept several URLs and log a warning.* The process then runs in a state the operator did not ask for, and a warning at start is easy to miss.
- *Fail over to the next URL.* It is safe only for a block that the second node has finalized, so it waits for the work of finding B11.
- *A separate key for the API's database URL.* Each process already gets its own environment, so one key serves both roles.

## D31. Export ingest metrics on 9100 and serve metrics on 9101

**Decision.** `telemetry.metrics_addr` defaults to `0.0.0.0:9100`. `bt-indexer ingest` uses the default. `bt-indexer serve` overrides the default to `0.0.0.0:9101`.

**Reason.** Distinct ports let both processes run on one host without a collision. The service table in [quality](design/09-quality.md) gives `ingest` 9100 and `serve` 9101 for metrics.

**Alternatives considered.**
- *One port for both processes.* One default to remember, but two processes on one host would collide.

## D32. Name the crates `bt-<name>`

**Decision.** Directories are `crates/{domain,chain,ingest,store,api,telemetry,indexer}`. Packages are `bt-domain`, `bt-chain`, `bt-ingest`, `bt-store`, `bt-api`, `bt-telemetry`, and `bt-indexer`. Every command uses `-p bt-<name>`.

**Reason.** Every crate name must start with `bt_`. Cargo selects a package by its name, so a package named `bt-chain` does not match `-p chain`.

**Alternatives considered.**
- *A package named `chain` with `[lib] name = "bt_chain"`.* It works, but the package and the library then have different names.

## D33. Put the types that several crates name in `bt-domain`

**Decision.**
- `Head` lives in `crates/domain/src/head.rs`.
- `StoredRuntime`, a row of `runtime_version` with its metadata, lives in `crates/domain/src/runtime.rs`. It was `NewRuntime` until D44, when `chain` stopped returning it.
- `BlockState` and each job's rows struct (`Prices`, `Epochs`, `Baskets`, `Identities`, `Validators`) live in `crates/domain/src/rows.rs`, because both `bt-chain` and `bt-store` name them.
- `Timestamp(pub chrono::DateTime<Utc>)` lives in `crates/domain/src/time.rs`.
- `bt-store` never depends on `bt-chain`.

**Reason.** Any other home for these types breaks the layering of the [overview](design/01-overview.md#workspace-layout).
- With `Head` in `bt-ingest` and `Store::upsert_chain_head(&Head)` in `bt-store`, the two packages depend on each other. `bt-api` also reads `chain_head`, and it may not use `bt-ingest`.
- With `StoredRuntime` or `Epochs` in `bt-chain` and named by `bt-store`, `bt-api` depends on `bt-chain` through `bt-store`, which the overview forbids.
- With these types in `bt-domain`, the workspace is acyclic and layered as the overview says.

**Alternatives considered.**
- *Let `bt-store` depend on `bt-chain`.* `bt-api` then depends on the chain crate.
- *Give each store function its own tuple shape, such as `&[(BlockRef, Vec<EpochDividend>)]`.* Every job's write would need its own conversion, and `Head` and `StoredRuntime` would still need a shared home.

## D34. Keep one fixture per test case, and record it by running the job's own read

**Decision.**
- Fixtures follow the layout in [quality](design/09-quality.md), `fixtures/state/<case>.json` and `fixtures/metadata/<spec>.scale`.
- A state fixture is one recording per test case, named for the case, not the block, for example `prices_head.json` or `prices_4920351.json`. The block number is inside the file. Tests that replay the same requests share a case, as two tests share `stake_added_5228683.json`.
- Metadata fixtures are about 0.2 to 0.45 MB per spec, 201,451 bytes for spec 219 and 444,782 bytes for the largest, the V16 `490.scale`. They are committed only for the specs a test uses.
- A whole validator snapshot fixture is 56 to 117 MB and is never committed whole. The test uses a trimmed subset.
- `bt-indexer fixture record --block <n> --case <name> --read <job>` records a fixture. The reads are `block_state`, `prices`, `events`, `epochs`, `baskets`, `identities`, `validators`, and `delegates`.
- The recorder wraps the live source in `Recorder<S: BlockSource>` and runs the same `Chain` read that the test runs, so the fixture holds exactly the requests the test makes.
- It always fetches both metadatas of the block, for `Decodes::Storage` and for `Decodes::RuntimeApi`.
- `Chain::metadata` calls `source.block_ref(n − 1)` on a cache miss, because the storage metadata comes from the parent hash and `BlockRef` holds no parent hash.
- `FixtureSource` answers `block_ref(n − 1)` for a recorded block n with `BlockRef { number: n − 1, hash: [0; 32], spec: SpecAt { executed_by: e, state: e } }`, where `e` is the fixture's `executed_by`. Metadata calls never go in the fixture's `calls`.
- For paged reads, `FixtureSource` flattens the recorded pages and cuts them again at the requested size after `start`.

**Reason.**
- Recording every case grows `fixtures/` to 365 MB, almost all of it validator snapshots.
- The per-subnet price API needs one call per netuid, and only the job read knows the netuids. For map items, a prefix scan also records a different set of requests from the one `Chain::prices` sends. Recorded through the job read, all ten price fixtures replay offline.
- Reading `System.Events` asks only for `Decodes::Storage`. A recording with that fetch alone holds `252.scale` and lacks `257.scale`, which the negative test needs. The two files are 224,549 and 227,933 bytes.
- `Chain::metadata` asks for the parent block, so `FixtureSource` must answer for it.
- In `calls`, the two metadata fetches at an upgrade block would share one key, because specs 488 and 490 both serve V16 with the same argument.
- Cut again at the requested size, 129 `NetworksAdded` keys come back as 129 at page sizes 1, 10, 128, 129, and 1,000.

**Alternatives considered.**
- *One file per block.* Two cases at the same block would share a file.
- *Commit every recorded fixture.* 365 MB in the repository.
- *Record one storage item or runtime API at a time.* It cannot give a runtime API its arguments, and it records different requests from the ones the test makes.
- *Fetch only the metadata a read asks for.* An upgrade block then lacks the second spec's file.

## D35. Check D6 to D8 with offline fixture tests

**Decision.** M0 closes on the offline suite, `unshare -rn cargo test -p bt-chain --offline`. D6, D7, and D8 stay as written. Each of their claims maps to a test below, or to the research evidence that its decision cites. Where the product measured a different number, this entry gives it. Unit tests live beside their code in `crates/chain/src/`, and the fixture tests live in `crates/chain/tests/decode.rs`.

The tests behind D6:
- Storage at block n decodes with the metadata of the spec that executed n. `prices_upgrade_block_9478217` asserts that storage got the metadata of spec 488, fetched at 9,478,216. `upgrade_block_storage_metadata_9478217` removes `SubnetTAO` from the metadata of spec 490 and still gets 128 points. `delegates_u16_at_424` decodes the upgrade block of spec 432 with the metadata of spec 424.
- Events decode with the same metadata. `parent_metadata_decodes_upgrade_block` finds 4 `StakeAdded` at 5,228,683 with spec 252's metadata, and `own_metadata_rejects_upgrade_block` fails with spec 257's.
- Runtime API calls use the block's own state spec. `prices_upgrade_block_9478217` asserts that the price call got the metadata of spec 490.
- `SpecAt` keeps both specs. `version_table_gives_both_specs_at_the_dtao_upgrade` gives 219 and 233 at 4,920,350, and `delegates_u16_at_424` asserts 424 and 432 at 8,636,190.
- An item that the metadata in use does not declare is absent, and nothing substitutes a default. `an_undeclared_item_is_absent_even_with_bytes` checks the decoder. At the job level, `prices_upgrade_block_4920350` gets no points, `identities_before_290` and `baskets_before_441` get `Declared::Absent`, and `epochs_upgrade_block_4920350` and `epochs_without_alpha_dividends_declared` get `Declared::Absent` for the epochs and no dividends.
- A row that requires an absent item is not written. The reads above return no rows. No M0 test checks the write itself.
- The provided reserves are optional. `prices_from_290` and `prices_before_423` read them, `prices_before_290` and `prices_from_423` read without them, and `provided_reserves_add_to_the_plain_reserves` checks the sum.
- `SubnetEmaTaoFlow` is optional. No job reads it yet, so no test covers it.
- `TotalHotkeyAlphaLastEpoch` is optional. `epochs_pre_261` asserts `None` for every dividend, and `epochs_post_261` and `epochs_before_432` assert a stake for every dividend.
- A declared item with no stored key reads its metadata default, which is not always zero. `a_declared_item_with_no_value_reads_its_metadata_default` decodes `Delegates` to 11,796 and `TaoWeight` to 971,718,665,099,567,868 from the metadata of spec 424.
- No item that release 1 reads changes shape across specs 475 to 490. `docs/shape-changes.md` has no row after spec 464, and the `diff.rs` tests check the comparison, for example `same_metadata_has_no_changes` and `delegates_becomes_per_u16_at_432`.
- The key counts at upgrade blocks, the scan of 106 upgrade blocks, the value comparison at 17 upgrade blocks, and the claim that one subxt hook cannot serve two specs rest on the research evidence that D6 cites. The fixtures check one upgrade block of each kind: 4,920,350 for absent storage, 9,478,217 for a release 1 upgrade, and 5,228,683 for events.

The tests behind D7:
- Metadata comes from `Metadata_metadata_at_version`, decoded as `Option<Vec<u8>>`. Every fixture test fetches its metadata through `Chain::metadata_bytes`, which `FixtureSource` answers, and `metadata_is_served_by_spec_and_noted` checks that answer.
- The version is the highest after dropping `4294967295`. `metadata_bytes_asks_for_the_highest_version_without_unstable` asks for 15 from `[14, 15, 4294967295]` and 16 from `[14, 15, 16]`. The fixtures do not check this rule, because `FixtureSource` lists only the version its file holds.
- The metadata for events comes from the parent hash. `prices_upgrade_block_9478217` asserts the fetch at 9,478,216, and `parent_metadata_decodes_upgrade_block` decodes with it.
- The committed metadata files agree with the versions by era. Specs 219 to 290 are V15, and specs 385 to 490 are V16. The full list per spec, the API counts of V15, and the equality of V15 and V16 rest on the research evidence that D7 cites.

The tests behind D8:
- `first_block` is the upgrade block, and the spec executes from the next block. `version_table_gives_both_specs_at_the_dtao_upgrade` and `version_table_gives_specs_between_upgrades` check both.
- Bisection over `:code` finds the true upgrade block. `sparse_reader_gets_true_first_block` finds it for a reader that starts late, and `finds_upgrades_two_blocks_apart_one_at_a_time` finds two upgrades 2 blocks apart.
- The table holds every row of `fixtures/specs.csv`, from the base row of spec 219 at 4,920,349. `version_table_seed_holds_every_spec_since_dtao` checks it.
- The rows up to spec 490 equal the table that the bisection of 2026-11-12 found. No test checks this.
- Baskets drop `weights` at spec 464. `baskets_with_weights`, `baskets_head`, and `basket_summary_loses_weights_after_459` check it.
- `Delegates` becomes `PerU16` at spec 432, and the `NetUid` newtype starts there. `delegates_u16_at_424`, `delegates_at_432_first`, and `delegates_becomes_per_u16_at_432` check the first. `identities_before_432` and `validators_before_432`, against `identities_head` and `validators_head`, check the keys.
- The check of each new head and the persisted table are D44's. Its tests are the `upgrades_to` tests in `crates/chain/src/upgrades.rs`, `crates/chain/tests/specs.rs`, the tests of `crates/chain/tests/node_upgrades.rs`, and `crates/ingest/tests/head.rs`.

Every storage and runtime API row of `docs/shape-changes.md` has a fixture test on each side that a job reaches, with these exceptions:
- `current_alpha_price` takes a `NetUid` from spec 432. `prices` calls it only where `current_alpha_price_all` is not declared, which is specs 290 to 385, so no job reaches its side from 432.
- `SubnetMovingPrice`, `TaoWeight`, `TotalHotkeyAlpha`, and `IdentitiesV2` appear at spec 233. `validator_inputs` fails by design when an item is undeclared, and the `validators` job keeps the latest snapshot only, so it never reads a block before 233.
- The event rows belong to release 2. Only `StakeAdded` has a decoder. Its change at 257 has `parent_metadata_decodes_upgrade_block`, `own_metadata_rejects_upgrade_block`, and `stake_added_gains_the_fee_at_257`, and its shape from 233 decodes at 5,228,683. No fixture holds a `StakeAdded` before 233 or from 432. The other 106 event rows are fixture tasks of release 2's `events` job. The listed events move in the event enum at 12 specs (233, 252, 273, 290, 320, 334, 365, 372, 385, 411, 423, and 441), change fields at 233, 257, 385, 432, and 441, appear at 233, 257, 276, 290, 334, 432, and 441, and leave at 423.

Release 1 reads specs 475 to 490, so it exercises the fixtures `prices_head`, `baskets_head`, `identities_head`, `validators_head`, `epochs_post_261`, and `prices_upgrade_block_9478217`, which `upgrade_block_storage_metadata_9478217` also reads. Every other fixture serves release 2.

The results differ from D6 to D8 in these places:
- `fixtures/specs.csv` holds the base row and 113 upgrades, 233 to 498, so it has 114 rows and not 107. The chain upgraded 7 times after the research table of 2026-11-12, from 491 at 9,520,960 to 498 at 9,638,795. The file has no row for spec 496, because no block's state reports it.
- The bisection ran sequentially in 843 s, against about 1 minute of bisection and 11 minutes of version checks in D8.
- The events that we list move in the event enum, or gain a field, at the same 13 upgrade blocks where D6's scan found that a block's own metadata fails: the 12 specs above, and 257, where `StakeAdded` and `StakeRemoved` gain the fee.
- One validator snapshot at 9,490,000 took 276 node requests, 131 key pages and 145 queries, for 8,127 delegates. The research probe counted 286, because it scanned `Delegates` twice and counted the block hash lookup. A whole snapshot recorded 43.5 MB at 9,490,000 and 94.8 MB at 8,636,190, against the 56 to 117 MB of D34.
- Subnet 1 held 1,052 dividend keys at 4,999,997, more than one page of 1,000, so `epochs` needs paged reads as well as `validators`.

**Reason.** A rule with no test can break without notice. M0 asks for each claim of D6 to D8 to rest on a test that runs with no network, or on cited evidence when no offline test can check it.

## D36. Sum the APY and APR terms in SQL

See [D38](#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal), which says what this decision becomes now that compatibility with the squid is not a goal. [D40](#d40-annualize-a-yield-over-the-span-the-indexer-covers) changes the sums: the root window no longer holds a span, and the statements take the start of each span as a parameter. [D48](#d48-store-the-sums-behind-an-epoch-apy-and-bring-them-up-to-date-in-every-commit-of-the-epochs-job) moves the epoch sums from the request to the commit of the `epochs` job, and removes the two epoch statements and the measurable test below. The root APR statement stays as this decision describes it.

**Decision.** PostgreSQL sums the rows behind `thirty_day_apy` and `thirty_day_apy_gross`, and the API process reads one row of sums for each stake.

- For a stake on a subnet, the sums are the count of earning epochs, `Σ ln(1 + y)`, and `Σ ln(1 + y / (1 − take))`. The type is `EpochSums`.
- For a stake on root, they are what the squid's lateral computes: the count of snapshots, the count of priced ones, the largest share price step, the span in seconds, and the window yield. The type is `RootWindow`.

`bt-domain` still owns every rule of [analytics](design/08-analytics.md#epoch-apy). `epoch_apy` takes the sums and applies the 10-epoch rule, the measurable rule, the null gross at a take of 100 %, the zero window, the annualizing power, and the null for a value that is not finite. `root_apr` takes the window and applies its four conditions. `bt_test_support::apy::epoch_sums` and `root_window` build the same sums from rows in Rust. The tests in `crates/domain/tests/apy.rs` keep the squid's cases through them, and `stake_apys_equal_the_domain_values_of_the_same_rows` compares both routes with them on one seed.

The statements follow these rules.

- **Every statement stops at its checkpoint's `last_block`**, as the reads did before, so a commit of a job between two statements cannot change a served value.
- **The gross sum divides by the take that the stake statement read**, which is passed as a parameter. Stake, take, and gross therefore come from one read of `validator` ([API](design/05-api.md#write-each-read-so-it-uses-an-index)).
- **The SQL cannot raise the squid's two errors** (D29). The take enters the division only below 1, a stake of 0 gives a yield of 0, and `exp` and the power run in Rust.
- **The two routes share one path in the API and keep one statement each.** A subnet's rows lie together in the table and are read through `(netuid, ts DESC)`. A hotkey's rows lie on a page each and are read through the primary key with `netuid = ANY($netuids) AND hotkey = $1`. PostgreSQL keeps one generic plan for one statement text, so one text cannot serve both.
- **The subnet statement joins the takes with a `LEFT JOIN`.** An inner join lets the planner start from the stakes and read each hotkey through the primary key. On the load test's largest subnet that plan read 74,836 pages and took 42 to 52 ms. The `LEFT JOIN` reads 1,598 pages and takes 29 ms.
- **The root statement takes one window for each hotkey, ordered by time.** One window over every hotkey sorts 83,376 rows by hotkey first and took 123 ms against 98 ms. The change of `rate_bits` is exact in `numeric` before it becomes a `float8`. `shares` goes through `bigint` where it fits, because the conversion from `numeric` to `float8` took as long as the rest of the statement.
- **The API's connections run no parallel workers** (`max_parallel_workers_per_gather = 0`). PostgreSQL plans the epoch sums in parallel on a connection's first five runs. Each such statement takes dynamic shared memory, and with 20 at once the 64 MB of `/dev/shm` of the database container ran out. In the first seconds of a route's load, 54 requests failed with `could not resize shared memory segment`. With the setting, the same load failed none. The ingest pool keeps the server's setting.
- **The checkpoints come from one read, and the reads after it run at the same time.** The hotkey route sends 5 statements and waits for 3 in a row, where it sent 6 one after another.

**Reason.** One request read 71,162 to 83,376 rows, 2.5 to 8.3 MB, into the API process to sum them. On the load test's machine the limit was the port that Docker Desktop forwards, at about 160 MB a second ([README](../README.md#load-test-on-generated-rows)). The reference squid sums in SQL.

With the sums in SQL, the same load test answered 9,633 and 10,874 of 12,000 requests on the largest subnet, where it answered 1,924 and 1,970. It answered 2,714 and 3,111 on root against 870 and 939, and 3,918 and 3,924 for the validator of rank 1 against 1,997 and 2,013. All three still miss a p99 of 100 ms at 200 requests a second at those sizes. PostgreSQL's CPU is now the limit.

The sums cost PostgreSQL more than the reads they replace: 29, 98, and 70 ms against 14, 74, and 58 ms with the rows made ready to send (`EXPLAIN (ANALYZE, SERIALIZE BINARY, TIMING OFF)`, median of 5 runs). The change pays where moving the rows costs more than that difference. It did on the load test's machine. It is not measured on the machine that closes M3.

PostgreSQL adds the terms in an order of its own, so an APY can differ from the Rust sum in its last digit, and between two plans of one statement. On the load test, 21 of 678 values differed, by at most 5 parts in 10^15. Tests compare APYs with a tolerance ([API](design/05-api.md#write-the-response-types-by-hand)).

Two inputs change their answer. A change of `rate_bits` between two snapshots that does not fit an `i128` gave a null APR and now gives a number, because `numeric` has no such limit. A value of `shares` or `rate_bits` beyond the Rust integer types, which the `baskets` job cannot write, failed the request and no longer does.

**Alternatives considered.**
- *Keep the sums in Rust.* The rows a request moves stay the limit wherever moving them is slow.
- *The squid's SQL as it is.* Its root lateral divides in `numeric` and converts `shares` from `numeric` twice for each row. That arithmetic took 270 to 295 ms on the load test's rows, against 98 ms. Its epoch lateral raises `division by zero` at a take of 100 % (D29).
- *One statement for both routes*, with the stakes as pairs of netuid and hotkey. It reads every pair through the primary key, which is the 74,836 pages above for a subnet.
- *A covering index on `epoch_dividend`.* It brought the hotkey's read from 94 to 31 ms in one trial before this change ([README](../README.md#what-limits-each-number)). No migration adds one.
- *A response cache.* D25 stands. tao-data-api caches these routes for 15 minutes.

## D37. Leave `ValidatorPermit` and `Keys` out of the validator snapshot

See [D38](#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal), which says what this decision becomes now that compatibility with the squid is not a goal.

**Decision.** The `validators` job reads neither `SubtensorModule.ValidatorPermit` nor `SubtensorModule.Keys`. No compat route needs them. This answers the open question of [step 54](plan/07-shadow-run.md#step-54-featcli-diff-the-validator-and-identity-routes-against-the-squid).

**Reason.** The squid reads both items in its validator snapshot. At its commit 9e1ac38 of 2026-12-09, they reach no value that tao-data-api keeps.

- `ValidatorPermit`, resolved to hotkeys through `Keys`, sets one flag on a stake row, `has_validator_permit`. None of the five route queries selects that column.
- `Keys` of netuid 0 also gives the root uid of a basket snapshot. The stake routes send it inside `basket`, a key that tao-data-api's schemas strip.
- Whether a `validator` row or a stake row exists is decided before the permit step, from `Delegates` and a stake above 0. We use the same rule (`crates/domain/src/validators.rs`). The values that tao-data-api keeps come from other storage items.

A hotkey without a permit therefore has the same rows and the same kept values on both sides. If a route did filter by the permit, `compat diff` would report our rows for those hotkeys as Extra on the stake routes.

The search found one difference that these two items do not cause. The squid counts `active_subnets` over the subnets in `NetworksAdded`. We count over root and the netuids that have a `SubnetMovingPrice` entry. The two counts agree while every added subnet has a moving price. `compat diff` compares `active_subnets` on `/validators`, so the shadow run checks it.

**Alternatives considered.**
- *Read both items, as the squid's snapshot does.* The snapshot is the most expensive read, and these reads would fill a flag and a uid that no client receives.

## D38. Drop compatibility with the squid and tao-data-api as a goal

**Decision.** The indexer no longer has to answer as the reference squid does, and tao-data-api is no longer its only client. The old route paths, the old response shapes, and the bodies that the old golden tests pinned constrain nothing. Each value the API serves is defined from chain data in [analytics](design/08-analytics.md), not from another indexer's code.

The API moves to one `/v1` prefix, and the operations routes stay unversioned. [API](design/05-api.md#move-every-route-under-v1-planned) gives the planned routes and the response conventions. Until finding E5 of [improvements](improvements.md) lands, `serve` keeps the five original routes with their current paths and shapes.

The earlier decisions change as follows.

- **D1** is superseded.
- **D2** stands for a new reason. No route of release 1 reads an event, a fact, or a position.
- **D14** stands for a new reason. Each window covers what the release 1 routes read. To be revisited by finding C1, which makes the start of each job configurable.
- **D15** stands. It rejected Redis by pointing at D25, and finding E4 revisits caching.
- **D25** is split. Shedding load stands for its measured reason, because requests that queue on the pool fail late. The missing per-client rate limit is to be revisited by finding E7, the missing in-process cache by finding E4, and the admission limit by finding E1.
- **D26** is split. Setting `Cache-Control` on 2xx responses only stands for its own reason, because a client must not cache an error. The single `max-age=12` for every route is to be revisited by finding E4.
- **D27** stands for a new reason. An integer amount is a decimal string, so a client never loses digits above 2^53, and a `u128` holds `global_weighted_stake`. The format helpers are to be revisited by findings A2, A5, and G2.
- **D28** stands for a new reason. Anchoring the windows at the job's checkpoint keeps the values of a lagging indexer consistent with its own rows, and the tiebreaker makes the order and `rank` deterministic. The start of the window is to be revisited by findings A1 and A11.
- **D29** stands for a new reason. At a 100 % take the gross APY has no finite value, and neither has a compounded value that overflows, so both are null. Its part about `compat diff` is superseded, because the command is deleted.
- **D36** stands for its measured reason. The root window it sums is now our own definition in [analytics](design/08-analytics.md#root-apr). Finding S1 moved the epoch sums to the commit of the `epochs` job ([D48](#d48-store-the-sums-behind-an-epoch-apy-and-bring-them-up-to-date-in-every-commit-of-the-epochs-job)).
- **D37** stands for a new reason. No value that the API serves reads `ValidatorPermit` or `Keys`, and the validator snapshot is the most expensive read.

D5, D9, D10, and D13 cite the squid as evidence or as history, not as a requirement, and stand unchanged.

**Reason.** Under the old goal, the squid's quirks were requirements. The routes serve `"0"` when no day-old price exists, a simple APR in the APY field at netuid 0, stake ordered by raw alpha across subnets with different prices, and text trimmed with JavaScript's whitespace set. A client other than tao-data-api reads each of them as a defect. The code that compared our answers with the squid's, `compat diff`, the Zod schemas, and the shadow-run script, is deleted in commit `0b7c271`. The 24-hour shadow run of [stage 7](plan/07-shadow-run.md) has no record in this repository.

**Alternatives considered.**
- *Keep the five routes frozen and add a native API beside them.* Two sets of routes and response types to keep, and the old routes keep every quirk.
- *Finish the 24-hour shadow run first.* It would prove a goal that no longer applies.

## D39. Record each netuid's registration, and bound every read by it

**Decision.** The `epochs` job reads `SubtensorModule.NetworkRegisteredAt` for every netuid at every block and keeps the newest registration of each netuid in `subnet` ([storage](design/04-storage.md#subnets)). Every API read of a netuid's rows keeps only the rows at or after `subnet.registered_block`. A netuid with no `subnet` row has no rows that count.

**Reason.** The chain gives the netuid of a removed subnet to a new one. From block 8,636,145 to block 9,260,479, about 87 days, 11 of 128 netuids changed their registration block (`fixtures/state/epochs_before_432.json` and `epochs_post_261.json`). A read keyed by netuid alone gave the new subnet the old subnet's epochs for 30 days, and the old subnet's last price as its day-ago price.

`epochs` writes the table for three reasons.

- It already reads the netuid set at every block, and the new keys go into the `state_queryStorageAt` call it already sends. The read costs no request.
- Of the two jobs that read every block, it keeps the longer history. A subnet that is registered after the start of `epochs` is therefore read at its registration block, which gives the time of the registration with no read of old state ([D40](#d40-annualize-a-yield-over-the-span-the-indexer-covers)).
- One job writes the table, so no two transactions write the same rows.

The read is strict. With no `subnet` row the indexer does not know which subnet the rows belong to, so it serves `null`.

**Alternatives considered.**
- *Let `prices` write the table too.* `/pools` would then be bounded even while `epochs` is behind `prices`. It makes two writers of one table, and the time of a registration would depend on which job read it first. Today the bound on `/pools` is as fresh as the `epochs` checkpoint.
- *A separate read with its own fixture.* The recorded fixtures of `epochs` would stay valid, at the cost of one more request per block.
- *Key the fact tables by `(netuid, registered_block)`.* Every row would name its subnet, and both hypertables would need a new primary key. The bound gives the same answers with one small table.
- *Use no bound for a netuid with no `subnet` row.* The reads would work before the first commit of `epochs` after the migration, and would serve the rows of an unknown subnet.

## D40. Annualize a yield over the span the indexer covers

[D48](#d48-store-the-sums-behind-an-epoch-apy-and-bring-them-up-to-date-in-every-commit-of-the-epochs-job) keeps every rule below. It changes where the epoch sums are computed: the `epochs` job builds the spans in `bt-domain` and stores the sums, and a request no longer reads the registrations in a statement of its own.

**Decision.** A yield is annualized over the covered span, and the response carries that span.

- The span ends at the anchor of D28, the `last_block_ts` of the job's checkpoint. It starts at the latest of three times: the anchor minus 30 days, the `start_block_ts` of the job's checkpoint, and the registration of the subnet when the subnet was registered after the job's `start_block` ([analytics](design/08-analytics.md#the-covered-span)).
- `checkpoint.start_block_ts` is the chain time of the first block the job committed. The job's first commit sets it.
- The time of a registration is `subnet.seen_ts`, the time of the first block at which `epochs` read it. A subnet registered at or before the job's `start_block` is covered from the job's start. The indexer reads no old state to date a registration.
- A span under 7 days gives `null`. The constant is `MIN_SPAN_SECS` in `bt-domain`. The minimum of 10 points stays.
- The root APR follows the same rule with the `baskets` checkpoint, and is annualized over the covered span, not over the time from its first snapshot to its last.
- Both stake routes serve one `yield` object, `{"kind", "net", "gross", "window_seconds", "points"}`, in place of `thirty_day_apy` and `thirty_day_apy_gross`.

**Reason.** The window used to start at the earliest row the database held for the netuid. That is the right start for a new subnet and the wrong one for a young database, and the code could not tell them apart. After 12.3 hours of data, the route served an APY of 0.716 for a stake, annualized from those hours, with nothing in the body to say so. The only guard was the minimum of 10 epochs, which a subnet with a tempo of 360 blocks reaches in 12 hours.

The start of a job's history and the registration of a subnet are both facts the indexer holds, so the span no longer depends on which rows happen to exist. The window also no longer starts at the first epoch's own time while counting that epoch's dividend. A row exactly at the start of the span does not count.

Seven days hold about 140 epochs of a subnet with a tempo of 360 blocks. A shorter span turns a few days of dividends into a yearly figure that moves with every epoch.

The statements of D36 change in three ways. Each takes the start of its span as a parameter, because the span differs per subnet. The API reads the registrations of the netuids first and builds the spans in `bt-domain`, which adds one statement to a request. The root window no longer returns the time from its first snapshot to its last.

A checkpoint row from before the column has no start time. Migration `0008` gives the row of `prices`, `epochs`, or `baskets` the time of the earliest row the job stored at or after its `start_block`. That time is never before the true start, so the span is never longer than the history.

**Alternatives considered.**
- *Keep the first stored row as the start, and add a minimum span.* A young database would still annualize over its own hours once it passed the minimum, and the first epoch's dividend would still count over a window that starts at that epoch.
- *Read the time of `start_block`, or of a registration block, from the node.* It is exact for an old row, and it reads old state, which a node that prunes state does not have.
- *Fill `start_block_ts` at the next commit of an old row.* A database with 30 days of history would serve `null` for 7 days after the upgrade.
- *Annualize the root APR over its own snapshots, and require them to span 7 days.* A fund then has a rate over its own days, and `window_seconds` would differ per fund. The epoch APY treats a hotkey that earned for only a part of the span as earning nothing in the rest, and the root APR now does the same.
- *Serve `null` for a hotkey with no earning epoch.* A hotkey with stake on a subnet that ran 10 or more epochs in the span earned nothing, which is a measured 0.

## D41. Allow one ingest process per database, and fail a commit that is behind its checkpoint

**Decision.** One `ingest` process writes a database. Two guards enforce it.

- `bt-indexer ingest` takes a session advisory lock at start with `pg_try_advisory_lock(INGEST_LOCK_KEY)`, on a connection of its own that it holds until it exits. When the lock is taken, the process exits with code 1 and says that another ingest is running against this database. It does not wait.
- Every commit first locks the job's `checkpoint` row with `FOR UPDATE` and compares `last_block` with the last block of its batch. A row above the batch fails the commit with `StoreError::StaleCommit`, which stops the process. A row at the batch's last block means an earlier attempt committed the batch, so the commit writes nothing and succeeds. A missing row is `StoreError::NotFound`.
- `lock_checkpoint` returns a `LockedCheckpoint`, and `LockedCheckpoint::advance` is the only code that moves a checkpoint row. Its `UPDATE` keeps `WHERE last_block < $new`.

**Reason.** Nothing stopped a second `ingest` on the same database. The checkpoint could not move back, because its update had `WHERE last_block < $new`. But the update's row count was ignored, and the rows of the commit were written first. `replace_validators` deletes both validator tables and inserts the batch's snapshot, and `sync_identities` has no block condition either. A process that was behind therefore put an older validator set under a checkpoint that said it was current. A rolling deploy and a second `docker compose up` both start such a process.

The lock gives the operator a clear error at start, before a second process reads the node or writes a row. A session lock needs no cleanup. The server frees it when the connection ends, so a crash leaves nothing behind.

The lock alone is not enough. It holds only while its connection lives, and a process whose lock connection dropped keeps running. The check in the commit holds in that case too. It does not depend on the lock, and it runs in the transaction that writes the rows, so the comparison and the write cannot come apart. `FOR UPDATE` matters. Without it, two commits can both read a `last_block` below their batches, and the one that is behind writes its rows before the other moves the row.

Two processes that stay in step do no harm. Each batch is written by the commit that reaches the row first, and the other finds the row at its batch's last block and writes nothing.

The check cannot require the update to change one row. A commit whose reply was lost has already changed it, and the writer makes that commit again with the same batch.

**Alternatives considered.**
- *The advisory lock alone.* A dropped lock connection, or a pooler in transaction mode between `ingest` and PostgreSQL, ends the session lock while the process runs on.
- *Take the lock on a pooled connection.* The pool closes a connection that is idle or broken and opens another, and the lock goes with the first.
- *Wait for the lock instead of exiting.* A second process would sit idle with nothing in its log, and a deploy that left the old process running would look healthy.
- *Compare each snapshot table with its stored `snapshot_block`.* It protects `validator` and leaves every later table to repeat the rule. The checkpoint row covers every job with one statement.
- *Fail when the checkpoint update changes no row.* The retry after a lost reply changes none, and it must succeed.
- *A transaction-level advisory lock per commit.* It serializes two commits and does not tell the one that is behind to stop.

## D42. Bound a retry by time without a success, and poll the head again after a failed poll

**Decision.**

- `RetryPolicy` holds `first`, `max`, and `give_up_after`. It holds no count of attempts. `retry_with_backoff` makes an operation that fails with a `Retry` error again until the operation has gone `give_up_after` without a success. The time counts from the start of the first attempt. It then returns the last error, and the process stops as before.
- An attempt that began before the time ran out runs to its end. The last wait is cut, so that the last attempt begins when the time runs out.
- `chain.rpc_retry_for`, default `10m`, is that time for a node call. `ingest.commit_retry_for`, default `2m`, is that time for a commit. The writer no longer takes the node's policy.
- `chain.rpc_max_retries` is removed. A config that still sets it fails at load, and the message names `chain.rpc_retry_for`.
- The wait starts at 200 ms and doubles with full jitter, as before. Its cap is 60 s, up from 30 s.
- Each wait after the first logs one warning with the worker, the operation, the block, the number of the attempt that failed, and the error. The first wait logs nothing.
- `bt_job_retrying{worker}` is 1 while at least one node call or commit of the worker waits for its next attempt, and 0 otherwise. A job's `Chain` and its writer share one `Retrying` value, which counts the waits and sets the gauge under one lock.
- The head tracker polls again at the next tick after a poll that failed with a `Retry` error, and logs a warning. It ends the run on an error of another class, or once no poll has succeeded for `chain.rpc_retry_for`.

**Reason.** A count of attempts is not a length of time. With 8 attempts, errors that returned at once used up the policy in under 30 s of backoff, and a call that timed out took up to 8 times 90 s. A short outage of the node stopped every job. A restart of PostgreSQL had to fit in the node's count, because the writer took the same policy. A time says how long an outage the process rides out, and an operator can set it from how long a restart of the node or of the database takes.

The bound stays. D22 retries a server error and an unknown block, and a node can answer either on every attempt. With no bound such a node would hold a job forever while `up` stayed 1. After the time the process stops, the container's supervisor starts it again, and the restart shows.

Both defaults are judgments, not measurements. 10 minutes is meant to cover a restart of the node or of the gateway in front of it. 2 minutes is meant to cover a restart of PostgreSQL. Once the server is back, the pool recovers in 262 ms, so the time is spent waiting for the server.

A call that waits for minutes asks the node again at most once per cap. With 16 calls in flight, a cap of 60 s asks a node that is coming back half as often as a cap of 30 s did.

A retry used to leave no trace in the log. The 12-hour run of the audit retried more than 150 node calls and logged no warning (finding F2 of [improvements](improvements.md)). A call limited by the node succeeds on its second attempt in under 0.4 s, so the first wait is routine and logs nothing. A second failure is not routine. The gauge gives an alert one yes or no per job, where a count of waiting calls would depend on the job's concurrency.

A poll of the head is idempotent, and the next one comes 3 s later, so a failed poll costs nothing. The node calls of a poll already retry inside `Chain::call`. The write to `chain_head` does not, so one pool timeout in the tracker used to stop every job. The tracker takes the node's time and no setting of its own. While no poll succeeds, the published head stands still, no job reads past it, and `bt_chain_finalized_block` shows it.

`crates/chain/src/retry.rs` tests the bound and the gauge on paused time. `crates/ingest/src/head.rs` tests the tracker's rule the same way, and `crates/ingest/tests/crash.rs` tests the commit's own bound and the warning against PostgreSQL.

**Alternatives considered.**
- *Keep the count and raise it.* The time it stands for still differs by more than 20 times between an error that returns at once and a timeout.
- *Retry with no limit.* A node error that repeats on every attempt holds the job forever, and nothing restarts the process.
- *One policy for node calls and commits.* The node and the database fail and recover in different times.
- *Keep `chain.rpc_max_retries` as an alias.* No time is an honest translation of a count, and a key that is read and ignored misleads.
- *A gauge that counts the waiting calls.* Its value depends on the job's concurrency, so one threshold does not fit every job.
- *Log the first wait too.* A rate limit then writes a warning for every call it delays.
- *End the run on the first failed poll.* It stops every job for an error that the next poll, 3 s later, does not meet.

## D43. Read the head block at its finalized hash, and look up a lower block only below the node's finalized head

**Decision.**

- `finalized_head` returns the head as a `BlockRef` with the hash that `chain_getFinalizedHead` gave. The head tracker publishes that `BlockRef`, and stores the block's time with its number in `Head`, the row of `chain_head`.
- The read stage reads the head block at the published `BlockRef`. It sends no `chain_getBlockHash` for that block. `run_range` looks up the last block of its range first, because that block stands for the head.
- `SubxtSource` keeps two finalized heads per client: the highest one any answer reported, and the one of the latest answer. The latest one can be lower, when the URL reaches a node that is behind.
- `block_ref(n)`, `code_hash(n)` and `spec(n)` look `n` up by number only when `n` is at or below the head of the latest answer. Otherwise the source asks the node for its finalized head, with `chain_getFinalizedHead` and `chain_getHeader`, and looks `n` up only if that head is at or past `n`.
- A block above that head is `BlockNotFinalized(n)`, which retries, when the highest head is at or past `n`. It is `BlockPastHead(n)`, which stops the process, when no answer has reported such a head. Neither sends a lookup.
- The hash is not stored in `chain_head`.

**Reason.** A node answers `chain_getBlockHash(n)` from its best chain. Above the node's finalized head that block can be abandoned. The head tracker used to publish a number, and each job asked for the hash of that number. Behind one URL with several nodes, the job's request could reach a node that had not finalized the block. The rows of an abandoned block are wrong, and `ON CONFLICT DO NOTHING` never corrects them. Finding B11 of [improvements](improvements.md) records it. No fork was observed. In the run of 2026-12-11 one endpoint answered two calls for the head from nodes at different specs, so the nodes behind one URL do differ.

The two rules are chosen by their cost in requests.

- The published hash costs nothing and saves one request for each job that reads the head block. It is exact whichever node answers, because the hash is the one the node finalized. In live mode almost every read is the head block.
- The check for a lower block costs nothing in the steady state. The tracker's poll already asks for the finalized head every 3 s, and the source keeps that answer. A lookup at or below it sends one request, as before. The source asks again only when the block is above the latest head, which happens when a command reads a block before any head, or when the node fell behind.

A read that the node is behind for retries, because the node catches up. A block past every head the client has seen may not exist, so a command that is given such a number fails at once, as D22 decided for an unknown block.

The check for a lower block has a limit, which [chain data](design/02-chain-data.md#read-a-block-at-the-hash-the-node-finalized) states. It trusts the latest answer of one client until the next answer. A URL that moves to a node that is behind can serve one lookup from that node before the next poll shows it. The reconnecting client does not report a reconnect, so the source cannot drop what it knows at that moment.

`chain_head` keeps no hash, because no reader needs one. A restart reads a head from the node before it reads any block.

**Alternatives considered.**
- *Ask for the finalized head before every lookup.* It adds two requests to each block, and the two answers can still come from two nodes.
- *Prove each hash by its ancestry.* A walk of headers from the finalized hash down to the block is exact for any node. It costs one request per block of distance, which a backfill cannot pay.
- *Keep only the highest head.* The jobs read at or below a head that this client reported, so the check would always pass and would catch no node that is behind.
- *Put the hash in `Head` and in `chain_head`.* The reader would still need the block's specs to build a `BlockRef`, and the stored hash would have no reader.
- *Fail a read that the node is behind for.* The node catches up within seconds, and a stop would end every job.

## D44. Learn a runtime upgrade from the head, and keep the one spec table in the database

**Decision.**

- `runtime_version` is the spec table of a run. `load_specs` reads it into memory at the start. `fixtures/specs.csv` only completes the history below what the table holds. An empty table takes every row of the file. A table whose first row is one of the file's rows takes the rows it lacks. Any other table is left as it is.
- The table is complete from its first row through the last head stored in `chain_head`. That head is the last head whose spec was checked, and it survives a restart.
- The head tracker checks each new head before it publishes it. `finalized_head` returns the head's state spec. When the table gives the head's block that spec, the tracker makes no further request. Otherwise `Chain::upgrades_to` searches by the bisection of D8 between the last stored head and the new one. With no stored head it starts at the table's last row. It starts at that row too when the row is above the stored head, which a crash between the two writes leaves.
- The tracker stores each upgrade it finds as a row with no metadata, adds it to the table in memory, and then stores and publishes the head.
- A row's metadata is fetched when a read first decodes with the spec, at the block that read is for. `Runtimes::report_fetched` hands it to a task of `ingest`, which stores it. Reads that miss one spec at the same time fetch it once. Migration `0009` makes `metadata` nullable.
- No job learns specs at its start. A job whose next block is at or before the table's first row fails at the start.
- `serve` still takes the first block of the `baskets` job from `fixtures/specs.csv`, because it must answer before any `ingest` has run. That row is fixed history, and `ingest` reads the same row from the table. [D46](#d46-make-readiness-mean-that-the-jobs-follow-the-head-and-report-each-jobs-history-apart-from-it) removes this read, because readiness no longer asks how far back `baskets` reaches.

**Reason.** Following the head needed the state of old blocks, which finding B2 of [improvements](improvements.md) measured.

- Each new head hashed `:code` at the head and at the last known upgrade block. That block grows older with every head. In a 12-hour run, one of the two calls per head read a block that was 7,837 blocks behind by the end, and its value never changes.
- A start searched from the last row of `fixtures/specs.csv`, which is compiled into the binary. The file was about 60,000 blocks behind the chain on 2026-12-11, and every older binary searches further back.
- The metadata of a spec was fetched at the spec's upgrade block.

A node that keeps only recent state can serve none of the three, and a start on such a node failed. The head read already holds what the check needs. A spec never goes down, so a head that reports the table's spec proves that no upgrade lies between the last checked head and this one. A search is needed only when the spec differs, and then only over the blocks since the last checked head, because the table is already complete below it.

The table needs one owner for that rule to hold. With the file merged into the table in memory at each start, the table a run used was not the table the database held, and it changed with the binary. Now a row exists in the database or it is not in the table. The file still saves a first start from a search of the whole chain, which took 843 s (D35). The file only adds rows that a search would also find, so its age no longer changes what a run asks the node.

A job used to learn the specs of its next range at its start, with two `:code` hashes for each row in the range. That read state at each row's upgrade block, which is old state on every restart. The table is complete through the last stored head, and the tracker covers every later block before a job may read it, so those hashes proved nothing new.

Metadata is about 0.45 MB a spec, and release 1 decodes with few specs (D8). A row therefore holds none until a read needs it. Fetching at the block of that read needs no state that the read does not need itself.

What still needs an archive node:

- A backfill, which reads each block of a job's history.
- A restart across an upgrade, when the node no longer has the state of the last stored head.
- A first start after an upgrade that the file lacks, because the search starts at the file's last row.

Each stops the run with `StatePruned`, whose message names the block (D22). That is acceptable, because none of them is the steady state, and the message says what to change.

A crash is safe at each step. A row stored without its head is found again as the start of the next search. A metadata that was fetched and not stored is fetched again by the next run.

**Alternatives considered.**
- *Keep the hash of `:code` at each head and compare it with the last one.* It costs two requests a head, and the head read already returns the spec.
- *Record the block where a spec was first seen as its upgrade block.* It is wrong for a head that jumps several blocks, and D8 rejected it for a reader that skips blocks.
- *Start an empty table from the first head, with no file.* A first start then needs no old state. A backfill below that head would have to search the whole chain, and the table would need a way to hold a part it has not searched.
- *Fetch the metadata of a new spec when the upgrade is found.* A search after a long stop then fetches metadata for specs that no job decodes with, and a first start would fetch it at blocks that only an archive node has.
- *Store a fetched metadata inside the read.* `chain` may not depend on `store` (D8).
- *Keep the two hashes per row at a job's start.* Every restart then reads state at the last upgrade block.

## D45. Configure each job's start, store the setting with the checkpoint, and find a window by chain time

This decision replaces the fixed histories and the margin of [D14](#d14-give-each-job-a-history-window). The windows, as defaults, and the retention policies of D14 stay.

**Decision.**

- Every job has `jobs.<name>.start` and `jobs.<name>.enabled`. A start is `head`, `block:<number>`, `window:<duration>`, or `full`. The defaults give a new database the histories of D14: `window:2d` for `prices`, `window:31d` for `epochs` and `baskets`, and `head` for `validators` and `identities`. `jobs.prices.history` is removed, and a value for it is an error that names the new key.
- A job keeps a history or a snapshot, which `Job::keeps` says. A snapshot job reads only the newest scheduled block, so it takes `head` alone. Any other start for it is an error when the settings load. So is a `block:` below the first dTAO block.
- A window start is the first block whose chain time is at most the window before the time of the head. `WindowSearch` in `bt-domain` picks the blocks to read the time of, and `Chain::first_block_of_window` reads them. The first probe assumes 12 s a block. Each later probe takes the block time between the last two blocks read. After 6 probes the search halves what is left. The margin of 7,200 blocks is gone.
- The setting is stored as text in `checkpoint.start_setting`. Each start compares the configured setting with the stored one. When they differ, `ingest` exits with an error that names the job and both settings and says how to go on. A row from before the column takes the configured setting and logs that it did.
- `ingest` refuses a start that reaches back further than the retention policy of the job's table keeps, for every job whose table has a policy.
- `bt-indexer checkpoint show` prints the rows. `checkpoint reset <job>` deletes a job's row, and the rows the job stored stay. `checkpoint set <job> <block>` moves a job back inside its history. `reset` and `set` take the ingest lock of [D41](#d41-allow-one-ingest-process-per-database-and-fail-a-commit-that-is-behind-its-checkpoint), refuse while an `ingest` holds it, and change nothing without `--yes`.
- `ingest` writes `jobs.<name>.enabled` for every job to the table `job` at each start. A job that is off does not start. `/readyz` does not count it, and `status` and `GET /status` show it as disabled.

**Reason.** A real run needed every job to start at the head, and no setting said so. The operator inserted `checkpoint` rows with SQL. `epochs` and `baskets` held their 31 days as constants, and only `prices` had a setting. The first row of a job was inserted with `ON CONFLICT DO NOTHING`, so a setting that changed later did nothing and logged nothing.

The margin of one day covered the drift of the block time from 12 s. It made the start depend on a guess. It also made a window of `0s` start a day back. The chain holds the time of every block, so the start can be exact. A window of 31 days then starts at the first block of those 31 days, and the history a yield needs is there from the first commit of the backfill's end.

The search costs 2 probes on a chain with a block every 12 s, and 4 on one that misses one slot in 200 or that stood still for 3 days inside the window. Those counts are tests in `bt-domain`. A probe is 2 node requests while the metadata of the block's spec is stored. The three default windows of a new database cost 20 to 40 requests in all, once. The search reads no block far below the window, so it fetches no metadata that the backfill does not need, and a node that keeps a little more state than the window can serve it. A node that keeps no old state fails it with `StatePruned`. That is right, because the backfill that follows needs the same state. `head` is the start for such a node.

The settings are compared, and not the blocks, because `head` and `window` give a new block at every start. A changed setting is an error and not a warning, because the two readings of it disagree about the data. One keeps a history that no longer matches the settings. The other throws work away. The operator has to choose, and the error names both ways.

`reset` keeps the stored rows. Each row is a fact about one block, and it stays true after the job starts again somewhere else. No reader takes a row outside the new history for a part of it. The span of a yield starts at the new `start_block_ts` ([D40](#d40-annualize-a-yield-over-the-span-the-indexer-covers)). The gap check counts from the new `start_block`. A snapshot table is replaced by the next snapshot. When the new start is earlier than the old one, the rows above it save the API from serving nothing for the hours of the backfill, and the backfill meets them with `ON CONFLICT DO NOTHING`. Deleting is the part that cannot be undone, and it would need a rule for `subnet`, which `epochs` writes and every route reads.

`set` only moves a job back, inside its history. A block left unread inside a history would count, in the span of a yield, as a block that earned nothing, and nothing in a response would say so. A move back cannot do that, because writes are idempotent. The time of the block it moves to is not stored. `set` therefore clears `last_block_ts`, and a yield that ends at that time is `null` until the next commit sets it, instead of being measured to a time the rows do not reach.

`reset` and `set` need the ingest lock because a running `ingest` holds each checkpoint in memory. Its next commit locks the row, and fails on a row that is gone or below its own batch.

`serve` and `status` do not load the settings of `ingest`, and may run with another environment. A job that is turned off and never ran has no checkpoint row to mark. So the switch is stored in a table of its own, and one process writes it.

**Alternatives considered.**
- *Halve the range from the first dTAO block to the head.* It takes 23 probes for any window. It reads state from every part of the chain, so a window of 2 days would need a full archive node, and it fetches the metadata of specs that no job decodes with.
- *Keep the estimate of 12 s a block and the margin.* The start then depends on the true block time, and no response can say which blocks of the window are missing.
- *Compare the start blocks.* `head` and `window` give another block at every start, so every restart would look like a change.
- *A flag of `ingest` that resets the checkpoint.* A flag that stays in a unit file or a compose file would reset the job at every start.
- *Take a changed setting and log a warning.* The job would keep its old start under a setting that says otherwise.
- *Delete the job's rows in `reset`.* It cannot be undone. It empties the routes for the time of the next backfill. It would also delete `subnet` rows that bound every read of a netuid ([D39](#d39-record-each-netuids-registration-and-bound-every-read-by-it)).
- *Let `set` move a job forward.* It leaves a hole inside the history that the span of a yield cannot see. `block:<number>` and `reset` start a new history there, which the span does see.
- *Read the time of the block in `set` from the node.* The command would need the node URL, the spec table, and the state of an old block, to fill a time that the next commit sets within seconds.
- *Let `serve` read `jobs.<name>.enabled` from its own settings.* Two processes with different environments would disagree, and `/readyz` would then wait for a job that never starts.
- *Let a snapshot job take any start.* It skips to the newest scheduled block whatever the start says, so the setting would promise a history that the job never reads.

## D46. Make readiness mean that the jobs follow the head, and report each job's history apart from it

This decision replaces the history part of the readiness rule that [D20](#d20-measure-lag-and-readiness-against-the-schedule) measures. The lag rule of D20 stays.

**Decision.**

- `/readyz` answers 200 when three things hold. The database answers `SELECT 1` within one second. The database holds exactly the migrations of the binary. Every job that `ingest` runs has committed a block and is not behind, by the rule of D20 and, since [D70](#d70-derive-a-jobs-mode-and-use-one-rule-for-a-job-that-is-behind), `BEHIND_BLOCKS`.
- A job with no checkpoint row is not ready, and neither is a job whose row has committed nothing. A job that `jobs.<name>.enabled` turns off does not count ([D45](#d45-configure-each-jobs-start-store-the-setting-with-the-checkpoint-and-find-a-window-by-chain-time)).
- How far back a job's history reaches is not part of readiness. `GET /status` reports it for every job as `history_seconds`, the chain time from the first block the job committed to the last. The gauge `bt_history_seconds{worker}` carries the same value. Both sit next to the job's `start` setting, which is the history the operator asked for.
- `history_seconds` is `null`, and the gauge has no series, while one of the two times is not known.
- `bt_api_ready` and the `CompatReadyFalse` alert keep their names and still follow `/readyz`.
- `serve` no longer reads `fixtures/specs.csv`, and `AppState` no longer holds the first block of `baskets`.

**Reason.** `/readyz` answered 503 until each job's `start_block` lay far enough behind the head: 7,800 blocks for `prices` and 223,200 for `epochs` and `baskets`. A run that started at the head answered 503 for its whole 12 hours while every data route answered 200, and it would have done so for 31 days. A load balancer that reads `/readyz` would have kept that deployment out for a month. D45 makes a start at the head a setting, so the case is a supported one.

A probe has to say whether to send traffic. The routes can answer as soon as the jobs follow the head. What a short history changes is the value of a yield, and the response says so. A yield whose covered span is under 7 days is `null`, and `window_seconds` gives the span behind every other yield ([D40](#d40-annualize-a-yield-over-the-span-the-indexer-covers)). So the change hides no short history from a client. Before D40 the 503 was the only signal, which is why this decision comes after it.

The old rule held its lengths as block counts in a table of its own, next to the 31 days in two jobs and the 30 days of a yield. The counts assumed 12 s a block. A window start is now found by chain time, so a default start failed the block count until the head had moved on by the blocks that missed slots cost. The new rule holds no length. The need of a job is its own `start` setting, and `/status` shows the setting and the history side by side.

`history_seconds` is one subtraction over two columns of the checkpoint row. The span of a yield is built from the same two columns, so `/status` and `window_seconds` agree: for a subnet older than the job's history, `window_seconds` is the smaller of `history_seconds` and 30 days.

A job that has committed nothing is not ready, although its lag can be inside the limit. A job that starts at the head has a row one block below its first block before its first commit, and its table is empty. The old rule asked this of `validators` and `identities` only, because the other jobs had to hold a window.

The schema check is new in the probe. `serve` checks the migrations once, at its start. A migration that runs later, under a newer `ingest`, leaves the old `serve` reading a schema it does not know. Its probe now fails, and the load balancer takes it out.

**Alternatives considered.**
- *Keep the history in `/readyz` and shorten it to the 7-day minimum.* A start at the head would still answer 503 for 7 days, with every route answering.
- *Add a second probe for a complete history.* No client can act on it. A client that needs a yield reads `null` or `window_seconds` in the response it already has.
- *Report whether the history is complete, as a flag per job.* The flag needs a length per job, which is the table this decision removes. The lengths that matter are those of the values, 24 hours for a price change and 7 and 30 days for a yield, and [API](design/05-api.md#report-readiness-apart-from-history) lists them next to the field.
- *Report the history of `epochs` and `baskets` only, cut at the 30 days of a yield.* It would be exactly `window_seconds`. It would also need a list of the jobs that feed a yield, and it would say nothing about `prices`.
- *Set the gauge in `ingest`, next to `bt_start_block`.* The writer does not keep the two times of its row current in memory. `serve` already reads the table every 10 seconds for `bt_api_ready`.
- *Alert on a short history.* A start at the head is a setting. The alert would fire for 7 days on a deployment that works as configured.
- *Leave the schema check to the start of `serve`.* A rolling upgrade then leaves old processes in the pool, answering 500 from statements against changed tables.

## D47. Record every epoch a subnet runs

**Decision.**

- The `epochs` job writes one row to `subnet_epoch (ts, block_number, netuid)` for every epoch that a subnet runs, whether the epoch paid a hotkey or not ([storage](design/04-storage.md#subnet-epochs)). The row goes into the transaction that commits the block, with the epoch's dividends and the checkpoint.
- `Epochs::ran_epoch` carries the netuids from the chain read. The read already holds them, because it reads `LastMechansimStepBlock` of every netuid to find the epochs. It sends no new request.
- A subnet is measurable when `subnet_epoch` holds at least 10 of its epochs in the covered span ([analytics](design/08-analytics.md#epoch-apy)). The test no longer reads `epoch_dividend`.
- `subnet_epoch` is a hypertable with the 7-day chunks and the 33-day retention of `epoch_dividend`. Its primary key is `(netuid, ts)`, and it has no other index.
- Migration `0011` fills the table from the distinct `(netuid, block_number, ts)` of `epoch_dividend`.

**Reason.** `epoch_dividend` rejects a dividend of 0, so an epoch that paid nobody left no row. The count of a subnet's epochs was rebuilt from every hotkey's dividend rows, as the count of their distinct times. That count could not tell an epoch that paid nobody from no epoch. A subnet that ran 10 such epochs was not measurable, and a stake on it was served `null`, as if the indexer did not know whether the subnet ran. It did run, and the stake earned nothing, which is a 0.

The count also read the dividend rows of 10 epochs per subnet per request, through the `(netuid, ts DESC)` index. An epoch pays about 60 hotkeys, so the new table holds one row where the old read met about 60.

The table follows the retention of `epoch_dividend` because a yield reads an epoch only together with the dividends of the same span. A plain table would keep a row for every epoch for ever, about 930,000 rows a year, for no reader.

The migration can only know the epochs that paid a hotkey. For the history a database already holds, the measurable test therefore gives the answer it gave before. Every epoch the job reads after the migration is stored.

**Alternatives considered.**
- *A plain table with no retention.* It is simpler to create. It grows without a bound, and its old rows have no reader.
- *Allow a dividend of 0 in `epoch_dividend`, and store one such row per epoch.* The row needs a hotkey that the epoch does not have, and every sum would have to skip it.
- *Count the epochs from `Tempo`.* The chain can run an epoch early or defer it ([chain data](design/02-chain-data.md#detect-an-epoch-from-chain-state)), so the count has to come from the epochs the chain ran.
- *Leave the old epochs out of the migration.* Every subnet would count as having run no epoch, and each yield of 0 would turn to `null` until 10 new epochs were stored.

## D48. Store the sums behind an epoch APY, and bring them up to date in every commit of the `epochs` job

**Decision.**

- `stake_yield` holds, per `(netuid, hotkey)`, the sums behind an epoch APY: the count of earning epochs, `Σ ln(1 + y)`, `Σ ln(1 + y / (1 − take))`, and the take that the gross sum used. `yield_span` holds, per netuid, the count of the subnet's epochs in the covered span and the times of the first and the last ([storage](design/04-storage.md#stake-yields)).
- The `epochs` job writes both in the transaction that commits a batch. `refresh_stake_yields` in `bt-store` reads the job's checkpoint row and the `subnet` rows, builds each subnet's span with `Span::covered`, and counts the subnet's `subnet_epoch` rows in it. It sums a subnet's dividends again when that count, or the time of the first or the last epoch, differs from the subnet's `yield_span` row, or when a `stake_yield` row used another take than `validator` holds. It writes nothing for any other subnet.
- The rules of [D28](#d28-anchor-apy-on-the-indexed-head-and-break-rank-ties-by-hotkey) and [D40](#d40-annualize-a-yield-over-the-span-the-indexer-covers) do not change. The span ends at the checkpoint's `last_block_ts`, and `window_seconds` is computed from the checkpoint row when a request is read. Every part of an epoch APY is as of the last commit of the `epochs` job.
- The writer moves the checkpoint row before it calls `Job::write`, in the same transaction, so that the job computes its spans from the row the API reads.
- Each stake route sends one statement for its rows. The statement joins `checkpoint`, `subnet`, `yield_span`, and `stake_yield` to the stake, and `Stake::epochs` carries the `EpochWindow` of the row. The root APR keeps its own statement.
- `EpochWindow` holds the count of the subnet's epochs, and `bt-domain` decides from it whether the subnet is measurable. The number 10 no longer appears in SQL.
- Migration `0012` creates both tables empty and drops the `(netuid, ts DESC)` index of `epoch_dividend`. The first commit of the job after the migration sums every subnet.
- The sums statement runs with `plan_cache_mode = force_custom_plan`. `refresh_stake_yields` sets it for its own statements and then gives the transaction back the mode it had.

**Reason.** A request for the stakes of a subnet summed every dividend row of the subnet's 30 days. On generated rows shaped like netuid 24 of the chain, with 598,000 rows of one subnet in the span, 1,000 paid hotkeys, and 594 stakes, the sums took 370 ms. The stakes, the registration, and the measurable test of the same request took 2 ms together. The answer changes only when a commit of `epochs` changes the subnet's rows. The one statement that replaces all four took 1.4 ms. For a hotkey with stake on 128 subnets the sums took 68 ms, and the new statement 0.5 ms. Each figure is the median of runs 7 to 12 of a prepared statement in `psql`, with `max_parallel_workers_per_gather = 0`, in three sessions, and the rows were in memory. The load test over HTTP of the [README](../README.md#load-test-on-generated-rows) was not repeated.

A stored sum goes stale in two ways. A new epoch lands on the subnet. An old epoch leaves the 30 days, which happens when the checkpoint moves past the epoch's time plus 30 days, with no write to the subnet. The job therefore does not key the work on the epochs of its batch. It compares what the rows say with what it stored, for every subnet, in every commit. The epochs of a subnet inside its bounds are a run of consecutive epochs, so the count and the two end times name the set. The job writes an epoch's dividends with the epoch, so the same set has the same dividends.

One comparison then covers every cause, and none needs a rule of its own. A netuid that is registered again moves the bounds, so the old subnet's epochs fall out of the set, and the commit that stores the registration drops its sums. `checkpoint set` moves the checkpoint back, and the next commit sees a smaller set. `checkpoint reset` gives the job a new start, and the next commit sees the set of the new span. Before that commit, a request reads a checkpoint with no time and serves no value, as before. A crash loses the transaction, and the commit that is made again computes the same rows, because the work reads stored rows and replaces rows.

The served values are those of the old read path. Before the old path was deleted, a test computed both for every stake row of four seeds in 33 states each: the seed, 20 positions of the checkpoint as epochs left the window, 4 positions below stored rows, 4 starts of the job, changed takes, a netuid registered again, a missing `subnet` row, and a checkpoint with no start time. The 2,112 rows agreed, 774 of them with a value. The kind, `window_seconds`, and `points` were equal, and the values agreed to 12 digits. With the refresh left out after one move of the checkpoint, 8 rows differed. On the generated rows, the stored sums of the 1,000 hotkeys of one subnet differ from sums taken again over the raw rows by at most 3 parts in 10^15.

The gross sum cannot be stored without a take, because `Σ ln(1 + y / (1 − take))` is not a function of `Σ ln(1 + y)`. The old path took the take from `validator` in each request. The job now stores the take it used and sums again when `validator` holds another, so a request serves the gross sum for the take as of the last commit of `epochs`. The take that the request reads still decides whether gross is `null`, which it is at a take of 100%.

The job stores the sums of every hotkey that earned, also of one with no stake row. The `validators` job writes the stake rows in its own transactions. If `epochs` kept only the hotkeys with a stake row, a hotkey whose stake row appeared later would be served a yield of 0 until the subnet's sums were computed again. The rows are few: 8,620 on the generated rows.

The work costs the job these times on the generated rows, 5,172,000 dividend rows of 128 subnets: 34 ms for a commit that changes nothing, 305 ms for a commit that sums the 598,000 rows of one subnet again, 55 ms for one that sums a subnet of 36,000 rows, and 2.9 s for the first commit after the migration, which sums all 128. Each is the median of 7 or more runs, apart from 3 runs of the last. At the head, a subnet is summed again about twice per tempo, once for the epoch that lands and once for the one that leaves.

The generic plan that PostgreSQL keeps for a prepared statement from its sixth run expects a few rows per subnet. On the 598,000 rows it sorted them on disk and took 520 ms, against 305 ms with a plan for the subnet. Planning takes 2 ms.

No read uses the `(netuid, ts DESC)` index of `epoch_dividend` any more. Without it the sums read the subnet's rows through the primary key, in 302 ms against 288 ms, and each insert maintains one index less.

**Alternatives considered.**
- *Sum again only when a new epoch lands, with the span ending at that epoch.* It is one rule. `window_seconds` would stand still between two epochs, and the served numbers would differ from those of D40. A subnet that stops running epochs would keep its last yield for ever, where its epochs should leave the window one by one.
- *Keep sums per day and add the days of the window in a request.* The window would start at a day boundary and not 30 days before the anchor, or a request would add raw rows at both ends.
- *Add each new epoch to the stored sums and subtract each epoch that leaves.* The floating-point sums drift over months, and a crash between two writes needs a marker to say which epochs a sum holds.
- *Store the take, or the gross yield, on each `epoch_dividend` row*, as finding S1 proposed. The take at an epoch is a new read of chain state at every epoch block. The take in the database at the time of the write is the head's take during a backfill, and 0 before `validators` has committed. Either changes the served gross, which divides by the validator's present take.
- *Fill both tables in the migration.* The migration would hold a second copy of the span rule in SQL. The first commit reaches the same state with the code that every later commit runs.
- *One rule per cause: a new epoch, an epoch that leaves, a registration, `checkpoint set`, `checkpoint reset`, a take.* Six rules, each a place for a stored sum to go stale without a test noticing. The comparison is one rule and costs 34 ms per commit.
- *Keep the sums in the request and add a response cache.* A cache serves the second request fast. The first after each block still sums the raw rows, and finding E4 plans the cache apart from this.

## D49. Let in no more requests than the pool serves

**Decision.**

- `CONNECTIONS_PER_REQUEST` in `bt-api` is the most connections of the data pool that one request holds at a time. It is 1. Every data route awaits its reads one after another, and each read takes a connection for one statement.
- The pool serves `api.db_max_connections / CONNECTIONS_PER_REQUEST` requests at once. `ApiConfig::validate` fails when `api.max_concurrent_requests` is above that number, with an error that names both keys, and `serve` calls it when it loads its settings.
- The default of `api.max_concurrent_requests` is 20, the default of `api.db_max_connections`. It was 64.
- A read of the API takes its connection through `Store::conn`. When no connection comes within the acquire timeout and the pool is at its full size, the read fails with `StoreError::PoolBusy`, and the request answers `server overloaded`, 503 with `Retry-After: 1`. When the pool has room left, the database gave no connection, and the request answers `database unavailable` as before.

**Reason.** The limit let in 64 requests onto 20 connections, so 44 of them waited on the pool for up to the acquire timeout of 2 seconds. The load test of the [README](../README.md#load-test-on-generated-rows) shows that wait as a p99 just above 2 seconds. A request that gave up on the pool answered `database unavailable` while the database was up. On a pool of 2 with both connections busy and the old limit of 64, the third request waited the 2 seconds for that answer. With the limit at 2 it answers `server overloaded` in under a second.

Finding E1 counted 3 connections per request. Since [D48](#d48-store-the-sums-behind-an-epoch-apy-and-bring-them-up-to-date-in-every-commit-of-the-epochs-job) a stake route sends its statements one after another, so the number is 1. A test sends every data route through a pool of one connection, with a root stake among the rows. A route that held two connections at once would wait for the second until the acquire timeout and fail the test.

The limit does not make a full pool impossible. A request whose client hangs up is dropped, and its place in the limit is free at once. sqlx does not reuse its connection before the statement on it has ended, which takes up to the `statement_timeout` of 5 seconds. The next request is let in and can find every connection busy. That is load, so it gets the answer of a request over the limit. A test starts two requests on a pool of 2, lets their statements wait for a lock, and drops both. The next request answers `server overloaded` after the acquire timeout.

sqlx reports a full pool and a database that refuses connections as the same `PoolTimedOut`, because it tries a refused connection again until the acquire timeout. Mapping every `PoolTimedOut` to `server overloaded` would tell a client that the server is busy while the database is down. The size of the pool tells the two apart. A caller that timed out while it waited for a busy connection sees the pool at its full size. A caller that timed out while it connected has given its place back before it sees the error, so the pool is below its size.

**Alternatives considered.**
- *A semaphore with one permit per connection.* Finding E1 rejects it for a request that holds 3 connections. With 1 connection per request it is the limit that exists, set to the size of the pool.
- *Derive the limit from the pool and drop `api.max_concurrent_requests`.* An operator can want fewer requests at once than connections, for the CPU that encoding takes. The key stays, and the check keeps it within the pool.
- *Map every pool timeout to `server overloaded`*, as finding E1 proposed. A database that is down would then read as an overloaded server, and no request would log an error.
- *Keep every pool timeout as `database unavailable`.* The limit removes the queue on the pool, but not the full pool that dropped requests leave behind.
- *Hold a request's place in the limit until its connection is back in the pool.* The place would have to outlive the request, in a task that waits for the abandoned statement. The acquire timeout already bounds the wait at 2 seconds.

## D50. Tag each answer with the commits it was computed from, and keep its encoded bodies

**Decision.**

- `Resource` names one answer of a data route: the route and the parameters that select its rows. `Resource::feeds` lists the jobs whose rows it reads: `prices` and `epochs` for the pools, `validators` for the validators, `validators`, `epochs`, and `baskets` for both stake routes, and `identities` for the subnet identities.
- The version of an answer is, for each of those jobs, the `last_block` and the `updated_at` of its checkpoint row, or the fact that it has no row.
- Every data handler calls `respond::answer`. It reads the checkpoint rows first, in one statement, and then the rows of the answer.
- A success carries `ETag: W/"<16 hex digits>"`, a hash of the build, the resource and the version, under a fixed key, so every process of one build gives the same tag. A request whose `If-None-Match` holds the tag answers 304 with no body, and reads nothing after the checkpoint rows.
- A success carries `Cache-Control: public, max-age=N`. N is the seconds until the first of the feeding jobs is due to read its next block, at 12 seconds a block from the chain time of its last block. It is at least 12 and at most the job's interval times 12.
- A success carries `Vary: accept-encoding`. An error carries no `ETag` and no `Cache-Control`, as [D26](#d26-set-cache-control-on-successful-compat-responses-only) set. The ops routes send `Cache-Control: no-store`.
- `ResponseCache` keeps, for each resource, the JSON of one version and its gzip. `api.response_cache_bytes` bounds it, 64 MiB by default. Each resource counts for its bodies plus 256 bytes, and past the bound the resource asked for longest ago is dropped.
- Requests that ask for one answer at one version share one read. The first reads and encodes, and the others wait for its body.
- The routes, their paths, and their bodies do not change. [API](design/05-api.md#answer-304-to-a-client-that-holds-the-newest-answer-and-encode-each-answer-once) gives the details.

**Reason.** `/validators` and `/v1/subnet-identities` change every 100 blocks, which is 20 minutes, and every request read the rows, encoded 576,372 bytes, and compressed them. In the load test gzip took 57% of the server's busy samples on `/validators`. A client that polled got the whole body each time, because no response carried a validator.

[D25](#d25-shed-load-on-the-compat-routes-and-do-not-rate-limit-or-cache-in-process) left a cache out because the one consumer cached each route. That consumer is no longer the goal ([D38](#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal)).

*The version.* A job writes its rows and its checkpoint in one transaction, so the checkpoint rows of the feeding jobs name the state of every row the answer reads. One job is not enough for most routes. The pools join `subnet`, which `epochs` writes, and with `prices` alone a registration would change the day-ago values under an unchanged tag. A stake row takes the stake and the take from `validators`, the sums from `epochs`, and the root APR from `baskets`. A test moves each of the five jobs in turn and checks, for six routes, that the tag changes for exactly the jobs the route reads.

The block alone does not name a state. `checkpoint set` moves a job back to a block that it committed before, and the snapshot tables then hold newer rows than they did at that block. `updated_at` is set by every commit, and `checkpoint set` leaves it, so the pair of block and time is new after a move back. A test moves a job on and back and gets a new tag.

*The order of the two reads.* The checkpoint rows are read first. If a commit lands before the rows are read, the body is newer than its tag says. The cost is one 200 that a later conditional request did not need. With the rows read first, the body would be older than its tag, and the server would answer 304 for it until the next commit. The cache has the same property: a body kept under a version is never older than that version.

The root APR is now computed at the `baskets` checkpoint of that first read, which is the one in the tag. The stake rows read the `epochs` checkpoint in their own statement, as [D48](#d48-store-the-sums-behind-an-epoch-apy-and-bring-them-up-to-date-in-every-commit-of-the-epochs-job) set.

*A weak tag.* The JSON and its gzip are two byte sequences. A strong tag promises equal bytes, so each encoding would need a tag of its own. A weak tag promises the same answer, which is what `If-None-Match` compares, and no route serves a byte range.

*The build in the tag.* The tag hashes the rows' version, not the body. A new build can encode the same rows into another body, as findings E5, A5, and A6 will. With a tag that only named the rows, a client that holds the old body would get 304 until the next commit, which is 20 minutes on `/validators` and without end while `ingest` is stopped. So the hash also takes the crate version and the text of `openapi.json`, which a test keeps equal to what the code serves. A build that changes the shape of a body gives other tags. Two server processes of one build behind a load balancer give the same tag, so a client that moves between them still gets its 304. [D89](#d89-hash-the-build-commit-into-every-etag) adds the commit of the build to the hash.

*`max-age`.* A fixed 1,200 seconds on `/validators` would let a client serve a snapshot for up to 20 minutes after the next one landed. The value counts down to the block at which the job reads next, so the worst case stays near one block time, as it was with `max-age=12`. The job commits a block some seconds after its chain time, when the block is finalized and read. In that gap the value is 12, and a client asks again and gets a 304. The server's clock enters this value and no other. The lower and upper bound keep a wrong clock from giving 0 or a value past the interval.

*The cache.* A 304 needs no body, so it serves a client that polls. The cache serves the others: a 200 at a version that another request has already encoded sends the kept bytes. One version per resource is enough, because a request always asks for the newest one. The bound is in bytes because the bodies range from 2 bytes to 576,372. The 256 bytes per resource stand for the key and the map entries, so that a flood of distinct hotkeys with empty answers is bounded too. A unit test asks for 256 hotkeys on a bound that fits 10, and the bytes never pass the bound.

*One read for requests at once.* When a job commits, every request in flight for that route misses the cache. Each would read the rows, encode them, and compress them, on up to 20 connections at once, for the same bytes. A body is a `tokio::sync::OnceCell`. `get_or_try_init` runs the first caller's read and lets the others wait. A caller that fails or is dropped leaves the cell empty, and the next caller runs its own read. A test holds the first request's statement with a lock, sends a second request, and finds one read counted and two equal answers. With the sharing taken out, the same test counted two reads.

*The cost.* Every data request now reads the checkpoint rows, five rows through one statement, also when its body is kept. A stake request with a root stake read them before.

**Alternatives considered.**
- *A tag from the hash of the body.* It is exact, and it needs the body. A 304 would cost the read, the encoding, and the hash, or it would depend on the cache still holding the body. A tag from the version answers 304 for any hotkey after one small statement.
- *A strong tag per encoding.* It allows byte ranges, which no route serves, and it doubles the tags a test and a client must tell apart.
- *The block of one checkpoint as the tag*, as finding E4 proposed. Most routes read two or three jobs, and a block number comes back after `checkpoint set`.
- *A key that each process draws at its start.* No tag then matches across a restart, which covers every change of encoding. It also makes every revalidation at another replica a full 200, which defeats the tag behind a load balancer. The API document covers a change of shape without that cost. A change of encoding that leaves the document as it is, such as another number format, still needs a new crate version.
- *A fixed `max-age` per route*, 12 for a route of an every-block job and 1,200 for a snapshot route. It is simpler, and it doubles the worst age of a snapshot.
- *`moka` or another cache crate.* It brings eviction by weight and shared loads in one type. The cache here is about 150 lines over a `HashMap`, a `BTreeMap`, and `OnceCell`, and adds no dependency beyond `flate2`, which `tower-http` already built.
- *Let `CompressionLayer` compress each response.* It keeps one code path, and it compresses the same 576,372 bytes for every request.
- *Keep each cached answer for a fixed time, without reading the checkpoints.* A hit would need no statement. A body would then be served after its rows changed, for up to that time.
- *No sharing between requests at once.* The cache stays simpler by one `OnceCell`. Every commit of `validators` then costs up to 20 reads and compressions of the same list.

## D51. Serve the data routes under `/v1`, with one row per subnet and stakes named as stakes

**Decision.** Every data route sits under `/v1`, and the operations routes have no version. Four routes replace the five of the first design, and the old paths answer 404, with no alias and no redirect.

| First design | Now |
|---|---|
| `GET /pools`, `GET /v1/subnet-identities` | `GET /v1/subnets` |
| `GET /validators` | `GET /v1/validators` |
| `GET /subnets/{netuid}/validators` | `GET /v1/subnets/{netuid}/stakes` |
| `GET /validators/{hotkey}/subnets` | `GET /v1/validators/{hotkey}/stakes` |

- **A subnet row.** `GET /v1/subnets` lists each netuid that has a `subnet_price` row at the newest block. The row holds the pool fields, and `identity`, an object with snake_case keys, or `null` for a subnet whose owner set none. One statement reads both, and the join to `subnet_identity` goes through its primary key.
- **An identity with no pool is not served.** That holds for root, which has no pool, and for a subnet that was removed since the last `identities` snapshot, for up to 100 blocks.
- **A malformed hotkey answers 400.** `GET /v1/validators/{hotkey}/stakes` answered `200 []` for a string that is not an SS58 address with prefix 42. It now answers 400 with a problem body.
- **The module is `v1`.** `crates/api/src/compat` is `crates/api/src/v1`, and the code and the documents say "data routes" where they said "compat routes".

**Reason.** [D38](#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal) dropped the old client, so nothing needs the old paths. One prefix gives every route the same version rule. `/subnets/{netuid}/validators` listed every hotkey with stake, validator or not, so the name said the wrong thing. `/pools` named a table of the chain and not a resource of the API, and a client that lists subnets had to join two routes by netuid to print a name next to a price.

**Alternatives considered.**
- *Keep the old paths as aliases or redirects.* Each alias is a second contract to test and document, for a client that no longer exists.
- *List the union of pools and identities, with every pool field nullable.* Root would appear when it has an identity. Every amount of every row would then be `string or null` in the schema, for a row that almost never occurs, and the list could not be read through one index.
- *Put `pool` and `identity` in two nested objects, both nullable.* It serves the union without nullable amounts. It moves every pool field one level down for the same rare row.
- *Identity fields at the top level of the row.* A subnet with no entry and a subnet whose owner left every field empty would both show eight nulls.
- *Answer 400 for a malformed hotkey later, with finding E6.* The new routes have no client yet, so the stricter answer costs nothing now, and E6 has less to change.

## D52. Put every list in one envelope, and say in `as_of` where each job stood

**Decision.** Every list of a data route is `{"data": [...], "as_of": {...}, "next_cursor": null}`. `as_of` follows one rule on every route.

- `as_of.sources` has one entry for each job whose rows the answer reads: the last block the job committed, and the chain time of that block. The jobs are those of `Resource::feeds`, which also give the `ETag` its version.
- `as_of.block` and `as_of.time` are those of the source with the lowest block.
- A job that has committed no block is `null` in `sources`. With no source that has committed, `block` and `time` are `null`.
- `time` is `null` next to a block while the checkpoint row does not hold the time of its block.

`Resource::feeds` now names only the jobs a route reads. The stakes on a subnet read `validators` and `epochs`, and at netuid 0 `validators` and `baskets`. Before, both listed all three.

The body under 32 bytes that was sent without gzip no longer exists, so that rule is gone.

**Reason.** No response said which block its data was from, so a client could not see a stopped `ingest` or line up two routes. Most routes read two or three jobs that stand at different blocks. `/v1/subnets` reads prices from the newest block and identities from a snapshot up to 100 blocks older. One block for the whole answer has to be the oldest, or it would claim a freshness that part of the answer does not have. The oldest alone hides that the prices are newer, so each source is listed too. A client that needs one number takes `as_of.block`. A client that compares routes takes the source it cares about.

The stakes of a subnet off root never read `baskets`, which commits every 500 blocks. With `baskets` among the sources, `as_of.block` of such a route would be up to 500 blocks behind every value in it, and each commit of `baskets` would give the route a new `ETag` for the same body.

`as_of` is computed from the checkpoint rows that the request reads first, the same rows as the `ETag`. A job that commits between that read and the read of the rows leaves rows one commit newer than `as_of` says, in that one answer. The rows are never older than `as_of`, which is the direction that matters to a client that checks for staleness.

**Alternatives considered.**
- *`as_of` with `block` and `time` only, the oldest.* It is the smallest envelope. On a stake route it would hide which of three jobs is behind, which is what finding A6 asks to show.
- *Only the per-source blocks, with no `block` at the top.* It is exact, and every client has to compute the minimum itself to answer "how old can this be".
- *The newest block.* It makes the answer look fresher than its oldest part.
- *A block on every row.* Rows of one answer never differ per source, so it repeats one value per row.
- *Read the checkpoints and the rows in one `REPEATABLE READ` transaction.* `as_of` would be exact also when a job commits between the two reads. Each read of the store would have to take a connection from its caller, and a request would hold one connection across all its statements. That is a change to every read of `bt-store`, and it is left for a later finding.
- *Keep `baskets` among the sources of every stake route.* It is one list for two routes, at the cost described above.

## D53. End every amount's name in its unit, and give a stake its value at the pool price

**Decision.** Every integer amount of a data route is a string of decimal digits under a name that ends in its unit: `_rao`, or `_alpha_raw` for raw alpha of the row's subnet.

| Was | Now |
|---|---|
| `price`, a decimal string in TAO per alpha | `price_rao`, rao per whole alpha |
| `total_tao` | `tao_reserve_rao` |
| `total_alpha`, the reserve plus the alpha outside the pool | `alpha_reserve_alpha_raw` and `alpha_out_alpha_raw` |
| `market_cap`, a decimal string in rao with 9 fraction digits | `market_cap_rao`, floored |
| `stake`, raw alpha, or rao at netuid 0 | `stake_alpha_raw` and `stake_value_rao` |
| `global_weighted_stake`, `global_nominators` | `weighted_stake_rao`, `nominators` |

- **A stake's value.** `stake_value_rao` is `stake_alpha_raw × price / 10^9`, floored, at the subnet's price in `subnet_price` at the newest block of that table, which is the `price_rao` of `/v1/subnets`. At netuid 0 the stake is TAO, and the value is the stake. It is `null` when the subnet has no price there.
- **The order.** The stakes of a hotkey are ordered by `stake_value_rao`, the largest first, then by netuid, with a `null` value last. The stakes on a subnet keep the order by `stake_alpha_raw`, which is the order by value at one price.
- **The yield.** A stake's yield stays the object that [D40](#d40-annualize-a-yield-over-the-span-the-indexer-covers) defined, whose `kind` says `apy` or `apr`. No bare field holds either.
- **The stake routes read `prices`.** It is a source of their `as_of` and part of their `ETag`, except at netuid 0.
- **`fmt_scaled`, `rao_to_tao`, and `market_cap` are gone from `bt-domain`.** `alpha_value` gives the market cap and a stake's value.

**Reason.** `stake` was raw alpha on a subnet and rao at netuid 0, in one array, sorted by the raw number, so the list of a hotkey compared amounts of different units. `market_cap` was a rao amount with a fraction, and `price` a TAO amount, in a body where every other amount was whole rao. A client had to know each field's unit from the documents. With the unit in the name, a field can be read without them, and a wrong unit shows in the name.

The value uses the pool price because it is the price a client sees next to it in `/v1/subnets`, so `stake_value_rao` can be checked from two served numbers. The moving price is not stored.

**Alternatives considered.**
- *Value a stake at the moving price, as `weighted_stake_rao` does.* The values of a hotkey's stakes would then add up to its `weighted_stake_rao`, except at root, where that figure multiplies by the TAO weight. The `validators` job would have to store each term, and the value would differ from the served price times the served stake.
- *Name the validator's figure `stake_value_rao` too.* It is a different number: moving price, and root stake times the TAO weight. Finding S6 replaces it with the chain values it derives from.
- *Keep `total_alpha` as one field.* The unit suffix alone would do. The two parts are what the chain stores, and a client that counts only the alpha stakers hold needs `alpha_out` on its own.
- *Keep the fraction of the market cap.* An amount with a fraction cannot be an integer string, and a fraction of a rao has no use.
- *Order the stakes of a hotkey in SQL.* The value needs the product of two columns of two tables. A hotkey has at most one row per subnet, so the sort runs over about 130 rows in the handler.

## D54. Page the lists by a cursor on the sort key, and store the rank with the snapshot

**Decision.**

- **Three lists are paged.** `GET /v1/subnets`, `GET /v1/validators`, and `GET /v1/subnets/{netuid}/stakes` take `limit` and `cursor`. `limit` is 100 by default and 1,000 at most. A value outside 1 to 1,000 answers 400.
- **The cursor is the sort key of the last row,** as an opaque hex string that starts with one byte for the list. The keys are the netuid, the rank, and the stake with the hotkey. The next page is read after that key through the index that orders the list.
- **A cursor holds no snapshot and does not expire.** When a job commits between two pages, the second page comes from the newer rows, after the same key. The client sees the change in `as_of`, and reads again from the first page if it needs one consistent list.
- **`rank` is a column.** The `validators` job writes `validator.rank` in the statement that inserts the snapshot: the position from 1 by `global_weighted_stake`, the largest first, and equal ones by hotkey, and NULL for a stake of 0. Migration `0013` adds the column and a unique index on it, ranks the stored rows, and drops the `(global_weighted_stake DESC, hotkey)` index.
- **`min_stake_rao`** on `GET /v1/validators` keeps the validators whose `weighted_stake_rao` is that much or more. It does not change a rank.
- **Two routes return one item.** `GET /v1/subnets/{netuid}` and `GET /v1/validators/{hotkey}` answer `{"data": {...}, "as_of": {...}}`, and 404 with a problem body for an item that does not exist. A validator with a stake of 0 is served there with a `rank` of `null`.
- **`GET /v1/validators/{hotkey}/stakes` is not paged.** A hotkey has at most one row per subnet.
- **The page and the filter are part of `Resource`,** so of the `ETag` and of the cache key. The cache is bounded in bytes, with 256 bytes counted for each key.

**Reason.** `GET /validators` returned 3,481 rows and 576,372 bytes on every request, and 2,526 of those rows held less than 1 TAO. A client that wanted one validator downloaded all of them. gzip of that body took 57% of the server's busy samples in the load test.

A cursor on the sort key reads a page from its place in the index, so a late page costs what the first one costs, where `OFFSET` reads and drops every row before it. The rank of a row cannot be computed from one page, so it is stored. With the rank stored, the list is one range of a unique index, and the rank is also the cursor.

A limit above the maximum answers 400 and is not cut down. A client that asks for 5,000 rows and gets 1,000 with no error has to notice the cursor to know that rows are missing. With 400 it learns the maximum on its first request.

A cursor that named its snapshot would have to fail when the snapshot moved, every 100 blocks on the validators, and a client in the middle of a list would have to start over each time. Most clients show a list and do not need it consistent across pages. Those that do can tell from `as_of`.

**Alternatives considered.**
- *`OFFSET` and `LIMIT`.* It is simple and gives random access. Its cost grows with the page number, and a row inserted before the offset shifts every later page.
- *A cursor on `(global_weighted_stake, hotkey)` for the validators,* with the rank computed by a window function. The window has to read every row above the page. A stored rank reads only the page.
- *Clamp a `limit` above the maximum.* It never fails a request, and it hides that rows are missing.
- *A cursor that carries the block of its snapshot and answers 409 or 410 when the snapshot moved.* It makes every paged read consistent, and it fails honest clients every 20 minutes. It can be added later as an opt-in parameter without changing the cursor's meaning.
- *base64 for the cursor.* It is shorter by a quarter. Hex needs no dependency and no padding rules, and the longest cursor is 82 characters.
- *Keep the `(global_weighted_stake DESC, hotkey)` index.* No read uses it after this change, and the table is rewritten every 100 blocks.
- *Page the stakes of a hotkey.* Its order is by a value computed from two tables, so it has no index to page on, and it has about 130 rows at most.
- *`min_stake_alpha_raw` on the stakes of a subnet.* Finding E3 names a stake filter for the validators. The stakes of a subnet are ordered by stake, so a client that wants only the large ones stops following the cursor.


## D55. Refuse input a route cannot read, and answer 404 for a list whose parent does not exist

**Decision.**

- **A malformed path value answers 400.** A netuid is the decimal digits of a number from 0 to 65,535. A hotkey is an SS58 address with prefix 42.
- **A query parameter that the route does not take answers 400,** and so does a parameter given twice. The names a route takes are those its `IntoParams` type documents in `openapi.json`. A route that takes none reads `NoQuery`. The ops routes ignore a query string.
- **One rule decides between 404 and an empty list.** A route that returns one item answers 404 when the item does not exist. A list under a netuid or a hotkey answers 404 when it has no row and the route of that netuid or hotkey answers 404 too. Root always exists. Every other empty list answers 200 with an empty `data`.

**Reason.** A typo answered like a real empty result. `/validators/notahotkey/subnets` returned 200 `[]`, and a filter with a misspelt name returned the whole list without the filter. A client could not tell "no stake" from "wrong name".

The parent of a list is checked through the route that serves the parent, so a client that gets 404 on a list gets 404 on its parent too. A subnet is served when it has a pool at the newest block. Root has no pool and holds the root stakes, so it is the one exception. The check runs only when the list is empty, so a list with rows costs no extra statement. A subnet that has stake and no pool is still served, so a stopped `prices` job does not hide its stakes.

The names of the parameters come from the same type that documents them, so the document and the check cannot differ.

**Alternatives considered.**
- *Answer 200 with an empty list for every well-formed netuid and hotkey.* It needs no extra read, and a netuid typo such as 99 for 9 still looks like a subnet with no stake.
- *Treat a netuid as existing when the `subnet` table holds it.* The `epochs` job writes that table, it keeps a netuid after its subnet is removed, and it is empty when `epochs` is off.
- *Ignore an unknown parameter, as most HTTP APIs do.* A client that sends `min_stake=1` gets every validator and no sign that the filter did nothing.
- *Check the query names in one middleware, with a table from route to names.* The table would be a second copy of the documented parameters, and a handler would not show what it accepts.

## D56. Name each kind of error by one fixed `type` URI

**Decision.**

- **Every problem body names its kind in `type`,** by one of eight URIs: `/problems/invalid-parameter` (400), `/problems/not-found` (404), `/problems/method-not-allowed` (405), `/problems/overloaded` (503), `/problems/unavailable` (503), `/problems/not-ready` (503, from `/readyz`), `/problems/timeout` (504), and `/problems/internal` (500).
- **The URIs are fixed.** A new kind gets a new URI, and a URI keeps its meaning while `/v1` is served. `ProblemType` in `bt-api` holds them, and `openapi.json` lists them as that schema's `enum`.
- **`title` and `status` stay,** as the reason phrase and the number of the HTTP status.
- **A 400 carries `invalid_params`,** one entry with the parameter's name and the sentence of `detail`. The handler writes that sentence, never the framework.
- **`Retry-After: 1`** goes with `overloaded` and `unavailable`, the two kinds a client should retry soon.
- **No `instance`.** The request id stays in the `x-request-id` header.

**Reason.** `type` was `about:blank` on every error, so a client had to parse `detail` to tell a busy server from a down database, and the detail for a bad netuid was the framework's text, which named a Rust type. One URI per kind gives a client one field to branch on, and leaves `detail` free to change.

Two 503s need different handling. A client retries `overloaded` and `unavailable` after a second. A load balancer reads `not-ready` and takes the process out of its pool, and a second later says nothing about when it comes back. So `not-ready` is its own kind and carries no `Retry-After`. A 405 is a client error that is neither a bad parameter nor a missing resource, so it has its own kind too.

The URIs are relative references. They resolve against the server that sent them, and the server serves no page at them, which RFC 9457 allows. An absolute URI would name a host that the deployment chooses, and a client compares the text, not the host.

The request id is in a header that every response carries, so a copy in the body adds nothing. `instance` must be a URI reference, and a client may send any text as `x-request-id`.

**Alternatives considered.**
- *Serve a page at each URI.* It helps a person who follows the link, and it adds a route that every deployment must keep. The table in the API document and the `ProblemType` schema say the same.
- *Absolute URIs under a project domain.* They would tie every error to a domain that this repository does not own.
- *`unavailable` for a `/readyz` failure.* A client of the data routes and a load balancer would read one URI two ways.
- *The request id as `instance`.* It needs the request inside `IntoResponse`, and it would copy client text into a field that must be a URI reference.

## D57. Check every served answer against the document, with every object schema closed

**Decision.**

- **One test checks the answers of every route against `openapi.json`:** the status is listed for the route, each listed header is present, the content type is the listed one, and the body matches the schema. It covers a 200 and a 304 of each data route, each 400 and 404 a route lists, the 503 of a database that is down, and every ops route. It fails when a listed route and status was not seen, except a 500 and a 504.
- **The check closes every object schema** with `additionalProperties: false`. The published document does not.
- **What every route shares is in `components`:** the headers that a layer sets, and the 500, 503, and 504 problems. `openapi::split` adds them, so a handler's attribute names only its own answers.
- **The validator is `jsonschema`, as a dev-dependency.**

**Reason.** The document is generated from the handlers' types, and still can differ from what they send: a hand-written `Serialize`, a `value_type` that names another type, a header that a layer sets, or a status that a layer answers. No test compared a served body with the document, so such a difference would reach a client that generated its code from the document.

A schema without `additionalProperties` accepts any extra key, so an open schema would pass a body with a key the document does not name. Closing the schemas in the test catches that key. The published document stays open, because `/v1` allows a new field, and a client that validated strictly against a closed document would break on it.

**Alternatives considered.**
- *Close the schemas in the published document,* with `#[serde(deny_unknown_fields)]` on each type. Every new field would then be a breaking change for a strict client.
- *Compare each body with a snapshot.* A snapshot pins values, not the document, and the route tests already pin values.
- *Check only the successes.* The problem bodies, the 304, and the headers of a layer are where the document and the server parted before.

## D58. Run the accept loop with a header-read timeout and a connection cap

**Decision.**

- **`bt_api::serve` runs the accept loop,** with hyper's HTTP/1.1 `Builder`, a `TokioTimer`, and `GracefulShutdown` from `hyper-util`, in place of `axum::serve`.
- **`api.header_read_timeout`,** default 10 s, closes a connection whose request head has not arrived in full within it. It counts from the connection's start and from the end of each response, so it is also the idle timeout of a keep-alive connection.
- **`api.max_connections`,** default 512, caps the connections open at once. The loop takes a slot before it accepts, so a connection over the cap waits in the listen backlog.
- **The loop serves HTTP/1.1 only.**
- Both settings are refused at load when they are 0.

**Reason.** hyper applies a header-read timeout only when a timer is set, and `axum::serve` 0.8.9 sets none. The 10-second request timeout covers a handler, not the time a client takes to send its request. A client that sent its headers one byte at a time held a connection, a task, and a file descriptor for as long as it liked, and nothing capped the count of such connections.

hyper starts the header-read timer for the next request as soon as a response ends, so the idle timeout and the header-read timeout are one timer. A separate idle timeout would need a wrapper around the connection's IO, and a value that differed from the header-read one would not change what a slow client can hold. One setting says what the server does.

The cap is taken before `accept`, so the kernel holds the next connection instead of the server accepting it and closing it. A client then waits for a slot, as it waits for a busy server, and an over-full backlog refuses it.

HTTP/2 over cleartext needs its own timeouts for streams and pings, and no client of this server uses it. A reverse proxy that speaks HTTP/2 to clients speaks HTTP/1.1 to its upstream.

**Alternatives considered.**
- *Require a reverse proxy, and leave the server without timeouts.* A first run on a laptop, a test deployment, and a proxy that is misconfigured would each be open to a slow client. The proxy is still the place for a per-client limit ([E7](improvements.md#e7-the-defaults-expose-the-server-to-every-interface-with-permissive-cors-and-no-rate-limit)).
- *`hyper_util::server::conn::auto::Builder`, which serves HTTP/1.1 and HTTP/2.* It needs the HTTP/2 timeouts as well, for a protocol that no client uses here.
- *Accept every connection, and close one over the cap at once.* The client sees a reset instead of a wait, and the server spends an accept on it.
- *A default timeout of 30 s, hyper's own.* An idle keep-alive connection would hold its slot three times as long. A proxy that keeps upstream connections closes them sooner than 10 s when told to.

## D59. Give `serve` a shutdown deadline, a second signal, and its timeouts as settings

**Decision.**

- **`serve` reads `shutdown_timeout`,** the key that `ingest` reads, default 30 s. On a signal it stops accepting, closes the idle connections, and waits for the requests in flight up to that time. Past it, it logs one warning with the number of requests it dropped, and returns.
- **A second SIGTERM or SIGINT ends the wait at once,** in `ingest` and in `serve`, with an error and exit code 1.
- **The three timeouts of a request are settings:** `api.request_timeout` (10 s), `api.statement_timeout` (5 s), and `api.acquire_timeout` (2 s). `ApiConfig::data_pool` and `ApiConfig::ops_pool` give both pools of `serve` the last two.
- **Load refuses** a statement or acquire timeout that is 0 or not shorter than the request timeout, and `api.max_concurrent_requests = 0`.

**Reason.** `axum::serve` waited for every request with no limit. A request that hung, or a client that read its answer slowly, held `serve` up until the orchestrator killed it with no log line. A deadline that logs the count tells the operator what was lost. A second signal is how an operator says "now", and it was ignored.

The three timeouts were constants. An operator whose database answers slowly, or whose proxy gives up sooner, could not move them. They depend on each other: a pool or statement failure must answer 503 before the request timeout answers 504, or the client gets the wrong error and waits longer. Load checks that order instead of trusting it. A concurrency limit of 0 sheds every request, which no operator wants.

**Alternatives considered.**
- *A key of its own, `api.shutdown_timeout`.* The two commands stop on the same signal in the same deployment, and one key keeps one answer to "how long does a stop take".
- *Abort the connection tasks at the deadline.* The process exits right after, which ends them, and a test of `serve` keeps them only as long as its runtime runs.
- *Exit with code 0 on a second signal.* The stop did not finish, and an orchestrator that restarts on failure should know.

## D60. Benchmark the data routes in process, on generated rows, in a profile of their own

**Decision.**

- **`crates/api/benches/routes.rs` is a `criterion` benchmark** of the expensive data routes through the router, with the response cache off. It creates `bt_bench` on the server of `BT_TEST_DATABASE_URL`, fills it from `scripts/load-seed.sql`, and computes the epoch APY sums with `refresh_stake_yields`.
- **It runs in the `perf` profile,** which inherits `release` and builds into `target/perf`.
- **The seed is shaped like the largest subnet:** 598,000 `epoch_dividend` rows in its 30 days, 1,000 stakes, and 3,500 ranked validators. It is plain SQL, so `psql` and the benchmark run the same file.

**Reason.** The only benchmark built the `/v1/subnets` body with no database, and the routes that missed the latency target had no guard. A request's cost on these routes is its statements and the encoding of its body, so the router with a real pool measures both and nothing of the network. The cache is off, because a cached answer measures a copy of bytes.

A release build replaces `target/release`, where a running binary may live. The `perf` profile gives the same optimization in its own directory, and it took 1.2 GB.

**Alternatives considered.**
- *A script that takes a server URL and sends requests with `oha`.* It also measures HTTP, and it needs a built server, which is the release build this avoids. `scripts/load.sh` remains for that.
- *Seed with the Rust store functions, as the jobs write.* The seed would be slower and would need the chain types for every row. Plain SQL writes 1.2 million rows in 15 s.
- *Keep the cache on.* It measures a hit, which costs the same on every route.

## D61. Bind to loopback by default, allow only `GET` and `HEAD` in CORS, and leave the per-client limit to the proxy

**Decision.**

- **Every listener binds to `127.0.0.1` by default:** `api.listen_addr` at `127.0.0.1:8080`, and `telemetry.metrics_addr` at `127.0.0.1:9100`, which `serve` moves to `127.0.0.1:9101`. A deployment sets the address its proxy or its Prometheus reaches, such as `0.0.0.0:8080` in a container. `config/default.toml` says what an operator sets in production. This replaces the defaults of D30 and D31, and keeps their ports.
- **CORS allows any origin, `GET` and `HEAD` only,** with any request header and every response header exposed.
- **`serve` has no per-client rate limit.** The reverse proxy in front of it limits each client and terminates TLS. The shed layers of D49 stay the only limit in `serve`.

**Reason.** The data is public and read-only, so an open port leaks nothing. The cost of `0.0.0.0` as a default was that a first run on a laptop, or a test host, served the expensive routes and the metrics to its whole network without anyone choosing to. A loopback default is safe when nothing is set, and the setting that opens it is one line that names the address.

A preflight for `DELETE` was allowed, because `CorsLayer::permissive()` allows every method. The API answers only `GET` and `HEAD`, so CORS now says so. Any origin stays: a dashboard on any site may read public data.

A limit per client needs to know the client. Behind a proxy, every request comes from the proxy's address, so `serve` would have to trust `X-Forwarded-For`, which a client can forge when no proxy rewrites it. The proxy sees each client's address and already holds the connection, so it limits there for free. A limit inside `serve` would also sit beside the concurrency limit of D49, which counts the pool's connections for all clients. Two limits with different units would shed a request for either reason, and a 429 from one and a 503 from the other would both reach the client. Leaving the per-client limit to the proxy keeps `serve`'s answer to load one rule: it serves what the pool serves, and sheds the rest at once.

Docker Desktop lets a container reach a loopback listener of the host at `host.docker.internal`. A listener on `127.0.0.1:18999` of the host answered `wget` from the Prometheus container of `deploy/compose.yaml` on 2026-12-12. So the bundled Prometheus scrapes the new defaults on macOS. On Linux, `host-gateway` reaches only an address bound beyond loopback, so the metrics address must name one.

**Alternatives considered.**
- *A per-IP token bucket in `serve`, such as `tower_governor`.* It needs a trusted forwarded header behind a proxy, and a second limit beside D49.
- *A global rate limit in requests per second.* The concurrency limit already holds the work to what the database serves, and a rate does not know how long each request takes.
- *Keep `0.0.0.0` and warn in the log.* A warning does not stop the exposure it describes.
- *Allow only listed origins.* The data is public, and an allow list would be one more setting that every client's operator asks to change.

## D62. Keep every column of a basket snapshot in the index of its primary key

**Decision.**

- **The primary key of `basket_snapshot` is `(hotkey, ts) INCLUDE (block_number, rate_bits, shares, nav_tao)`.** Migration `0014` replaces the key. It stays one index, and `ON CONFLICT (hotkey, ts)` works as before.
- **Autovacuum comes to a chunk of the table after every 1,000 inserts,** with `autovacuum_vacuum_insert_scale_factor = 0` and `autovacuum_vacuum_insert_threshold = 1000` on the hypertable. TimescaleDB copies both to every chunk, the existing ones and each new one.
- **The root APR statement is unchanged.**

**Reason.** The `baskets` job writes one snapshot of every hotkey at a time, so the rows of one hotkey lie on a heap page each. The root APR of a hotkey reads its 432 snapshots of 30 days, which was 432 heap pages and then a sort by `ts`. For 100 hotkeys `EXPLAIN` counted 44,874 buffers and 50.5 ms. In the index the rows of a hotkey are neighbours in the order of `ts`. With every column there, the same read counted 2,298 buffers, needed no sort, and took 34.5 ms. The index grew the table's size by about 15%, from 17.8 MB to 20.4 MB on 86,271 rows.

A read stays in the index only for the heap pages that a vacuum marked all-visible. The table only receives inserts. The default starts a vacuum after 1,000 inserts plus 20% of the chunk's rows. A chunk of 7 days stops growing at about 19,500 rows, so by that rule its last vacuum comes near 16,500 rows, and the rest stays unmarked until retention drops the chunk. With the two values a vacuum came within seconds of 1,200 inserts on the test server, and it marked every page.

What is left of the statement, about 0.35 ms per hotkey, is the arithmetic on each snapshot. Three other forms of it were measured on the same rows and none was faster by more than a tenth: one window over all hotkeys (41 ms), the change of `rate_bits` through `bigint` (33 ms), and arrays of the prices and rates in place of the window (34 ms).

**Alternatives considered.**
- *A second index with the columns, beside the primary key.* Every insert would maintain two indexes on the same key.
- *A reorder policy that clusters each chunk by the primary key.* It needs TimescaleDB's background workers, and it never covers the chunk that is being written.
- *Store the sums when the `baskets` job commits, as D48 does for the epoch APY.* It would take the read to the cost of one row per hotkey. It is a new table and a new step in the job, and it is not done here. It is the next step if the root route must be faster.

## D63. End a paged read only on a page with no key

**Decision.**

- **`read_all_pages` asks for the next page until a page holds no key.** A page with fewer keys than it asked for does not end the read.
- **Each page must start after the last key of the page before.** A page that does not is `ChainError::Unexpected`, which stops the process.
- **`FixtureSource::with_page_cap` returns at most a given number of keys a page,** so a test reads a recorded map through a source that caps.

**Reason.** A Substrate node returns full pages until a map ends, and rejects a count above 1,000 with an error. A provider or a proxy in front of it can instead cap the count without an error. The read then took the first capped page for the last one, and the validator snapshot or the dividends of an epoch lost entries with nothing in the log. No endpoint in use is known to do this (finding A4 of [improvements](improvements.md)). The rule costs one request and removes the assumption.

The cost is one `state_getKeysPaged` for each read of a whole map, which finds no key and fetches no value. Counted as calls on the recorded blocks, `prices` and `identities` make 1 more, `epochs` 1 more at every block and 1 more for each subnet that ran an epoch, `validators` 5 more, and `baskets` none. In the first backfill `epochs` made 3.70 calls a block and `prices` 4, so their counts rise by about a third and a quarter. The added call reads no value. How long the node takes for it was not measured. `prices` and `epochs` read `NetworksAdded` at every block, which finding B6 is about, and a read of it every 100 blocks would take most of this cost away.

With the new rule a source that returned its start key again would be asked for the same page forever, where a short page used to end the read. The order check turns that into an error. A retry would get the same page, so it stops the process.

**Alternatives considered.**
- *Trust a short page once the endpoint has returned a longer one.* A page of 1,000 keys shows that the endpoint does not cap at fewer, so a later page of 129 would be the end. It saves the request in the steady state. It also keeps state between reads, assumes a cap by count and not by bytes, and assumes that one URL reaches one kind of backend.
- *Fail on a short page that is not the last.* The read cannot tell which page is the last without the next request.
- *Leave it, because no endpoint does this.* The loss would be silent, and the indexer is meant to run against endpoints its authors have not seen.

## D64. Fail a storage answer whose keys are not the keys asked for, and retry it

**Decision.**

- **`SubxtSource::storage` compares the key set of a `state_queryStorageAt` answer with the key set of the request.** A key the answer leaves out, or a key that was not asked for, is `ChainError::StorageKeysMismatch { method, block, asked, missing, unasked }`.
- **The error retries.** Its disposition is `Retry`, beside `ServerError` in D22, and `chain.rpc_retry_for` of D42 bounds the retries.
- **A value is looked up without being removed,** so a key that a request names twice gets its value both times.

**Reason.** A node answers every key, with `null` for a key that has no stored value, and the decoder reads that `null` as the item's metadata default. The source also read a key that the answer left out as that `null`. A missing `TaoWeight` key in a keyed read then decoded as its default of 971,718,665,099,567,868, with no error. A node does not leave a key out, so this was a trap for an answer that a proxy cut or changed, not an observed defect (finding A8 of [improvements](improvements.md)). An answer with a key that was not asked for shows the same fault, so both fail.

D22 retries what says that the node failed and stops on what says that the request is wrong. Here the request is right and the answer is not whole. The next attempt sends the same request, and a node or a backend that answers in full ends the fault with no restart. An endpoint that cuts every answer fails every attempt, and after `chain.rpc_retry_for` the process stops with this error, which names the method, the block, and the counts. Either way no default is stored.

**Alternatives considered.**
- *Stop the process at once,* as `Unexpected` does for answers that contradict each other. A cut answer is more likely to pass than a pruned state or a wrong request, and the time bound already turns a fault that stays into a stop.
- *A `DecodeError`, which stops the job.* Nothing was decoded, and a retry of a decode reads the same bytes, which is not the case here.
- *Name the missing keys in the message.* A storage key is up to 98 hex digits, and a read asks for up to 1,000. The counts say what happened.

## D65. Gate each node request, not each call

**Decision.**

- **The rate token, the permit, the timeout, and the metrics of D23 apply to each node request.** `SubxtSource` sends every request through the gate of the `Chain` call that the request belongs to. `FixtureSource` sends each call through it as one request. [D91](#d91-pass-the-request-gate-to-each-blocksource-method) made the gate a parameter of each `BlockSource` method, where this decision first took it from a task-local value.
- **`bt_rpc_requests_total` and `bt_rpc_request_seconds` carry the method of the request,** and `Chain::calls` counts requests.
- **The retry stays around the call.** An attempt that fails at its third request sends all its requests again.
- **`chain.rpc_timeout` bounds one request.** A call of four requests can take four times as long.

**Reason.** One permit and one token covered one `BlockSource` method, and one method sends up to 4 requests: `finalized_head` sends 4, `block_ref` without a spec table 4, `code_hash` and `spec` 2, and a page of a paged read 2 (finding B5 of [improvements](improvements.md)). `chain.rpc_max_per_second = 120` is 60% of a provider limit of 200 requests a second (D23), so the real rate could pass the limit. The metric named only the first method of a call, so it undercounted. A test against the JSON-RPC test server with a cap of 20 a second sees 14 requests take at least 650 ms, where the call count let them through in about 100 ms.

The task-local value kept the `BlockSource` methods as they were, and a request sent outside a `Chain` call went out with no gate. [D91](#d91-pass-the-request-gate-to-each-blocksource-method) gives the reason for the parameter that replaced it.

**Alternatives considered.**
- *Take a token per call, weighted by the requests the method sends.* The count of a method varies: `block_ref` sends 1 request with a spec table and up to 6 without one.
- *Pass the gate to every `BlockSource` method.* Every source and every test source would take an argument that only `SubxtSource` uses.
- *Lower `rpc_max_per_second` to a quarter.* It would hold the real rate under the limit and waste three quarters of it in the steady state, where most calls send one or two requests.

## D66. Ask for the head's header only when its hash changed, and read a block's netuid set once

**Decision.**

- **`SubxtSource` keeps the finalized head of its latest answer:** its hash, its parent, its number, and its two specs. A `chain_getFinalizedHead` answer with the same hash needs no other request, so a poll that finds no new head sends 1 request instead of 4.
- **`Chain` keeps the netuid set of each of the last 32 blocks it read, keyed by the block's `BlockRef`, and its workers share it.** The first read of a block fills the set, and a read of the same block that starts meanwhile waits for it. `prices`, `epochs`, and `validators` at one block read `NetworksAdded` once.
- **Nothing else is shared between the jobs of a block.** A job reads the head block at the hash the tracker published (D43), and its keyed read carries `Timestamp.Now` in the same request, so neither the hash nor the time costs a job a request.

**Reason.** In the 12-hour run, 75% of the polls found no new head and still sent 4 requests, and `prices` and `epochs` each read `NetworksAdded` at every block (finding B6 of [improvements](improvements.md)). A block hash names one block, so the header, the specs, and the netuid set read for it stay true, and no value is read from an older block. Counted on the recorded `prices_head` block, the second job to read the block makes 2 calls instead of 4. On a node, one read of `NetworksAdded` is 3 requests, so a block that `prices` and `epochs` both read costs 3 fewer. Derived from the requests of each call, a new head and its two jobs went from about 26 requests to about 14 with the polls: 5 for the head, 5 for `prices`, 1 for `epochs` at a block with no epoch, and 3 for the polls that find nothing new.

**Alternatives considered.**
- *Read `NetworksAdded` every 100 blocks.* A subnet that registers or dissolves in between would be read with a stale set, and its reserves would decode as zeros or be missing for up to 100 blocks.
- *Take the netuid set from the price API.* It lists the subnets that have a price, not the subnets that exist, and `epochs` does not call it.
- *One block context that the head tracker reads and hands to every job.* A backfill reads blocks the tracker never sees, and a job that reads a block alone would still need the set.

## D67. List the next page while the values of the last come, and read the validator maps at once

**Decision.**

- **`StorageQuery::Prefix` returns one page of keys with no value.** It is one `state_getKeysPaged`. A `StorageQuery::Keys` read of the page's keys fetches the values.
- **`read_all_pages` lists page `k + 1` while it fetches the values of page `k`.** A read of `n` pages takes about `n + 2` round trips. A key listed with no value is still an error.
- **`validator_inputs` runs its independent reads at once:** `Delegates` then `Owner` then `IdentitiesV2`, `TotalHotkeyAlpha`, `StakingHotkeys`, `AlphaDividendsPerSubnet`, and `NetworksAdded` with the moving prices. `read_keys` sends its chunks at once.
- **The requests do not change in number,** and each passes the permits of `chain.rpc_max_in_flight` and the rate cap of D65. Every page is read at the block's one hash.

**Reason.** One snapshot logged 157 calls in 42.9 s, because the job read four whole maps one page after another, and each page waited for its keys and then for its values (finding B7 of [improvements](improvements.md)). On the recorded `validators_head` block in pages of 1 key, with every call taking 100 ms, the snapshot took 61 round trips before and takes 11 now. `FixtureSource` now counts a page as a key listing and a value read, as a node does, so the same read counts 96 calls where it counted 61. At most 5 reads run at once. A paged read has at most 2 requests in flight, and a keyed read sends one request per 1,000 keys, and the permits of `chain.rpc_max_in_flight` bound the total. The test asserts that no more calls than the permits are ever in flight.

**Alternatives considered.**
- *`DelegateInfoRuntimeApi.get_delegates` in one call.* The metadata of spec 490 declares it. Whether it returns everything the snapshot needs, and what it costs, was not measured, because that needs a node.
- *`archive_v1_storage`, which returns keys and values in one call.* Not every endpoint serves the new methods, and it was not measured either.
- *Fetch the values of several pages ahead.* One page ahead already hides the value read behind the next listing, and the listing is the part that cannot overlap.

## D68. Decode a runtime when a read needs it, and keep at most four

**Decision.**

- **`Runtimes` decodes a spec's metadata on a miss,** from a `MetadataStore` first, which `ingest` backs with `runtime_version`, and else from the node. `load_specs` decodes nothing.
- **The cache holds at most `DEFAULT_DECODED`, 4, decoded metadata,** and drops the spec used least recently. `Runtimes::with_capacity` changes the bound, for tests.
- **A store that fails to answer logs a warning, and the node is asked.** Stored bytes that do not decode are a `DecodeError` of the read that needed them, which stops the job, where they used to stop the start.
- **`Subtensor`, the event decoder's config, holds the one `Arc<RwLock<VersionTable>>`,** and reads it at each block.

**Reason.** `Runtimes::load` decoded every stored runtime at start into a cache with no eviction (finding B10 of [improvements](improvements.md)). Four rows exist today, and release 2 plans about 115 specs. A spec's metadata is about 440 KB as bytes. Its decoded size was not measured. The jobs of a run decode with the spec of the blocks they read: one or two specs at the head, and one more on each side of an upgrade in a backfill. A test with a capacity of 2 reads specs 475, 488, 488, 490, and 475, and counts 4 decodes and 2 decoded specs at the end. `Subtensor::new` copied the table when it was built, so blocks after a later upgrade would have been decoded with the old spec. No production code builds it today, and release 2 will.

**Alternatives considered.**
- *Keep the bytes of every stored runtime in memory and decode on a miss.* About 50 MB at 115 specs, for bytes the database already holds.
- *A cap in the config.* No run is known to need more than 4, and a miss costs one database read and one decode, not a node request.

## D69. Skip a job that was down longer than its window to the window

**Decision.** At each start, a job whose table has a retention policy compares the chain time of its next block with the time of the head. When the gap is longer than its bound, the job moves its `start_block` to the first block of the bound at the head, with nothing committed, and logs a warning. The bound is the job's window for a `window:` start, and the policy's age for every other start. The rows below the new `start_block` stay.

**Reason.** A windowed job went on from its checkpoint however old it was (finding C4 of [improvements](improvements.md)). After a stop of two months, `epochs` would read about 430,000 blocks, and retention would drop the rows of about 194,000 of them at its next run. C1 already refuses a first start that reaches past the policy. This closes the same hole for a resume. The window and not the policy is the bound of a `window:` start, because the blocks between the two are read only to be dropped two days later. A row with no time for its last block, as `checkpoint set` leaves it, has the time of its next block read from the node, so a repair below the window is not taken for a long stop.

**Alternatives considered.**
- *Keep the checkpoint and only log.* The job then spends hours on rows that retention drops, and its history has a hole at the start.
- *Fail the start and ask for `checkpoint reset`.* That is the same move done by hand, after the operator reads a message. A restart after an outage should not need a person.
- *Bound by the policy for every start.* Simpler, and a `window:31d` job would read 2 days of blocks whose rows live 2 days at most.

## D70. Derive a job's mode, and use one rule for a job that is behind

**Decision.**

- **A job's mode is derived, never stored.** `mode(schedule, last_block, head)` in `bt-domain` gives `Backfill` while `last_block < newest_scheduled(schedule, head − BEHIND_BLOCKS)` and `Live` otherwise. Migration `0015` drops `checkpoint.mode`. `Progress` carries the mode, so `status`, `GET /status`, `/readyz`, and the log line take it from `progress`.
- **One rule for "behind", with `BEHIND_BLOCKS` = 50.** It picks a job's settings, and `/readyz` fails a job that it puts in `Backfill`. The keys `ingest.live_threshold` and `api.max_lag_blocks` are removed, and a config that sets either fails at load with a message.
- **A job is named by the enum `JobName`,** with `as_str()` and `schedule()`. It replaces the five name and schedule pairs, `schedules()`, and `schedule_of`. A checkpoint row keeps its worker as text, because a test's job has a name no `JobName` has, and `Checkpoint::job` parses it.

**Reason.** The stored mode followed from the row and the head, and went stale as the head moved: `GET /status` showed a job 6,300 blocks behind as `live` (finding C6 of [improvements](improvements.md)). `Mode::next` took `self` and never read it. Two thresholds defined "behind", 20 blocks for the settings and 50 for `/readyz`, so a job could be in `live` and not ready. `serve` does not load the settings of `ingest`, so a setting that both must agree on cannot live in one of them. 50 keeps the `/readyz` rule. A job between 20 and 50 blocks behind now reads with the live settings, 4 at once and one block per commit, and catches up in seconds.

**Alternatives considered.**
- *Keep one key, read by both commands.* Each command would need the other's section, and two processes started with different files would still disagree.
- *Keep the stored mode and refresh it from the head tracker.* A second writer of the checkpoint row, for a value any reader can compute.
- *Give `Checkpoint` a `JobName`.* Every test job would need a variant, and a row of an unknown worker could not be read.

## D71. Write only the validator rows that changed

**Decision.**

- **`replace_validators` makes `validator` and `validator_subnet` equal to the newest snapshot by writing only the rows that differ.** It deletes the rows of the validators and the stakes that left the snapshot, and upserts the rows that are new or have another value. The comparison runs in SQL against the stored rows, in the transaction that commits the checkpoint, so a reader still sees one whole snapshot. No history of the snapshots is kept.
- **`snapshot_block` becomes `updated_block`,** the block of a row's last change, as on `subnet_identity`. The block of the snapshot is the `last_block` of the `validators` checkpoint, which `as_of` already serves.
- **The rank is compared like any other column.** It is computed over the whole snapshot, and a row is written when its rank moved, even with the same stake.
- **The unique index on `rank` becomes the constraint `validator_rank_key`, `DEFERRABLE INITIALLY DEFERRED`.** One write gives two validators each other's rank when they pass each other, and a unique index fails on the first of the two rows.

**Reason.** The job deleted every row and inserted the whole set every 100 blocks (finding S5 of [improvements](improvements.md)). The writes were measured on a scratch server with the snapshot that the live indexer stored at block 9,711,100, 3,876 validators and 13,623 stakes, written over by two next snapshots. The two tables were vacuumed and a `CHECKPOINT` ran before each write, as one does in the 20 minutes between two snapshots at the default `checkpoint_timeout` of 5 minutes.

| Next snapshot | Method | Rows written | WAL | Dead tuples |
|---|---|---|---|---|
| The live snapshot of block 9,711,200 | delete and insert | 34,998 | 11.08 MB | 17,499 |
| The live snapshot of block 9,711,200 | changed rows | 5,367 | 5.95 MB | 5,367 |
| 3% of the stakes changed | delete and insert | 34,998 | 11.03 MB | 17,499 |
| 3% of the stakes changed | changed rows | 812 | 3.88 MB | 812 |

On the chain, 3,109 of the 3,876 weighted stakes changed in 100 blocks, because `SubnetMovingPrice` moves at every block, and 2,233 of the 13,623 stakes changed. The rows that changed lie on most pages of both tables, so most of the WAL is the first image of each page after the checkpoint. Without a checkpoint before the write, the changed rows took 2.62 MB of WAL on the live snapshot and 0.39 MB on the 3%, where the delete and insert took 7.4 MB. The script is not in the repository. It wrote the same SQL as `replace_validators` from staging tables.

Writing the rank only when it differs costs the rows whose rank moves while their values do not. On the live snapshot that was 25 rows, and on the 3% it was 183. A validator that enters or leaves the ranked set high in the list moves every rank below it, so one such change writes up to every ranked row, as the old write did every time.

**Alternatives considered.**
- *A snapshot hypertable keyed by `(snapshot_block, hotkey, netuid)`, with a pointer to the current snapshot.* It keeps the history that release 1 does not need, and writes every row of every snapshot.
- *Compare in Rust after reading the stored rows,* as `sync_identities` does. It sends 17,499 rows to the process at every snapshot to find the few that changed, where SQL compares them in place.
- *`ON CONFLICT DO UPDATE ... WHERE` the row differs.* PostgreSQL locks each conflicting row before it evaluates the condition, and the lock writes WAL for every unchanged row.
- *A `fillfactor` of 50 on `validator`.* No index covers the weighted stake, so its updates could stay on their page. It cut the WAL of the live snapshot from 5.95 MB to 5.05 MB. It was left out, because the stakes of `validator_subnet` are in an index and cannot take that path, and the gain is small next to the first page images.
- *Store no rank and number a page with a window function.* [D54](#d54-page-the-lists-by-a-cursor-on-the-sort-key-and-store-the-rank-with-the-snapshot) rejected it, because the window reads every row above the page.

## D72. Name the validator figures for what they count, and store no inputs for them

**Decision.**

- **Migration `0018` renames `validator.global_weighted_stake` to `weighted_stake` and `global_nominators` to `nominators`,** with their checks. `ValidatorRow` takes the same names. The API fields `weighted_stake_rao` and `nominators` do not change.
- **[Storage](design/04-storage.md#validators) defines every column of both tables from the chain:** the storage item each value is read from, and for the three figures the formula over those items.
- **The three figures stay stored, and their inputs are not stored.** `SubnetMovingPrice`, `TaoWeight`, `StakingHotkeys`, and `AlphaDividendsPerSubnet` are read for the snapshot and dropped.
- **`active_subnets` keeps its name,** which the API serves, and storage defines it.

**Reason.** The columns carried names and definitions from the old goal (finding S6 of [improvements](improvements.md)). The finding's cost was that a new definition meant reading every snapshot again from an archive node. That cost needs a history of snapshots, and release 1 keeps none ([D71](#d71-write-only-the-validator-rows-that-changed)). A new definition takes effect at the next snapshot, at most 100 blocks after the deploy.

The figures cannot move to the API. The list is ordered and ranked by `weighted_stake`, and a page is one range of the stored rank ([D54](#d54-page-the-lists-by-a-cursor-on-the-sort-key-and-store-the-rank-with-the-snapshot)). `nominators` counts over every coldkey's `StakingHotkeys` list, and `active_subnets` over every dividend, which no table holds.

**Alternatives considered.**
- *Store the moving prices and `TaoWeight` of each snapshot,* so `weighted_stake` can be computed again in SQL from `validator_subnet`. With no history, the next snapshot computes it anyway, and no reader would read the prices. A moving price changes at every block, so the table would be rewritten whole at every snapshot.
- *Compute `weighted_stake` in a view.* Every page of the list would join the 13,600 stake rows to rank the validators, where the stored rank reads one range of an index.
- *Drop the figure.* The list would need another order, which is a product change and not a storage one.
- *Rename `active_subnets`.* It is the name the API serves, and a column named apart from its field adds a mapping for a reader.

## D73. Compress `epoch_dividend` after 7 days by subnet, and drop the two unused time indexes

**Decision.**

- **Migration `0020` drops `epoch_dividend_ts_idx` and `basket_snapshot_ts_idx`,** the `ts DESC` indexes that `create_hypertable` creates.
- **It compresses `epoch_dividend`** with `segmentby = 'netuid'` and `orderby = 'hotkey, ts'`, and a policy that compresses each chunk that ended more than 7 days ago.
- **Nothing in the code changes.** The sums of the `epochs` job and the writes of a backfill run against compressed chunks as they are.

**Reason.** `epoch_dividend` was the largest table and was not compressed, and both tables carried an index that no read used (finding S4 of [improvements](improvements.md)). The table has one reader, the sums of the `epochs` job, which take one subnet's rows of a span and group them by hotkey. Segments by `netuid` let that read open only the subnet's batches. The order by `hotkey, ts` follows the primary key, so a write that comes again finds the batches that can hold its key from their ranges. A hotkey's stake moves little from one epoch to the next, so `stake_at_epoch` compresses best in that order. On generated rows where each hotkey keeps its stake, the two orders came out the same, 85 MB with `hotkey, ts` against 80 MB with `ts DESC`, so the order was chosen for the reads. `EXPLAIN` of the sums and of the root APR, in both a generic and a custom plan, used the primary keys and never a `ts` index.

The measurements ran on a scratch server with 5,222,295 generated rows: 33 days of 127 subnets at a tempo of about 360, 55 paid hotkeys of 120 per epoch, and one subnet with 1,000 of 1,100. The 4 chunks that ended more than 7 days before the newest row were compressed, and the 2 newer ones were not, as the policy would leave them.

| | Before | After |
|---|---|---|
| Size of `epoch_dividend` | 990 MB | 371 MB |
| Sum of the large subnet, 599,000 rows | 471 to 617 ms | 211 to 287 ms |
| One day of a backfill 20 days back, 157,500 rows that are stored already, 15 batches | 1.25 s | 5.95 s |

Dropping the `ts` index alone took the table from 991 MB to 929 MB. A backfill pays for the compression: each batch looks for its keys in compressed batches. A backfill of 20 days costs about 2 minutes of writes instead of 25 s, against hours of reads from the node. A row that a compressed chunk lacks is written to the chunk uncompressed, 1,100 rows in 26 ms, and the policy compresses it at its next run. The rows stay stored once, and the sums read the same rows.

**Alternatives considered.**
- *Keep `epoch_dividend` uncompressed.* The sums would be slower, and the table about 2.7 times its compressed size.
- *Compress after 2 days, as `subnet_price` is.* The chunks are 7 days long, so a chunk could only be compressed 9 days after it started either way, and a backfill of a week would write into compressed chunks more often.
- *Compress `basket_snapshot` too.* It holds about 20 MB, and its reader reads only the index of its primary key, which [D62](#d62-keep-every-column-of-a-basket-snapshot-in-the-index-of-its-primary-key) built for that read.

## D74. Let a reader run on a later additive migration, and stop a migration that waits for a lock

**Decision.**

- **A process that writes runs only on the migrations of its binary.** That is `ingest` and the `checkpoint` commands, which call `check_version(SchemaUse::Write)`.
- **A process that only reads also runs on later migrations named `additive`.** That is `serve`, `/readyz`, and `status`, which call `check_version(SchemaUse::Read)`. A migration is additive when its file name starts with the version and then `additive_`, so that sqlx stores a description that starts with `additive `. A database that lacks a migration of the binary, holds a later one with another name, or holds an edited one stops both.
- **[Storage](design/04-storage.md#deploy-in-this-order) gives the deploy order.** An additive migration runs while the old `ingest` and `serve` run. A contract migration runs with both stopped. A breaking change is split into expand, migrate, and contract over releases.
- **`migrate` sets `lock_timeout = 5s` and `statement_timeout = 10min`.** A statement that reaches the lock timeout fails with `StoreError::MigrationBlocked`. A second connection reads `pg_blocking_pids` of the migrating session every 100 ms, and the error names each session that held the lock by pid, `application_name`, role, state, and query. `migrate` does not try again.

**Reason.** The check refused any database ahead of the binary (finding S7 of [improvements](improvements.md)). After a new `migrate`, an old `serve` that restarted could not start, and no binary could be rolled back. A reader only needs the tables and columns it reads to stay as they were, which an additive migration keeps. A writer that runs on a newer schema would write rows without what the newer binary expects in them, so the writer keeps the exact rule. The mark sits in the name, because the older binary cannot know the later file and reads only `_sqlx_migrations`, which holds the version, the description, and the checksum.

A migration had no lock timeout. Its `ALTER TABLE` waits behind a reader's open transaction, and while it waits every later query of that table waits behind it, so one slow reader stalled every request. The test holds `epoch_dividend` in an open transaction, as a long reader would. `migrate` stopped after 5 s, another session read the table meanwhile, and the error named the reader. The next `migrate` after the reader ended applied the migration.

**Alternatives considered.**
- *One rule for every process: a binary runs only on its own schema, and a deploy stops `serve` first.* Simple and honest, but every migration then costs a stop of the API, and `serve` cannot be rolled back.
- *Let every process run on a later additive migration.* An old `ingest` would fill a new column or table with nothing.
- *Mark compatibility in a table that each migration writes.* It holds the same fact as the name, and needs a table and a write in every migration.
- *Try a blocked migration again inside `migrate`.* The reader that held the lock is often a long query or a session left open, and a retry would hold the queue again. The operator reads the name of the session and decides.

## D75. Connect as a writer that owns the database and a reader that only connects, and name neither in a migration

**Decision.**

- **Two roles, neither a superuser.** The writer owns the database and every table, and runs `migrate`, `ingest`, and `checkpoint` with `database.url`. The reader may connect, and runs `serve` and `status` with the new key `database.read_url`. A superuser is needed once, for `deploy/roles.sql`, which also creates the TimescaleDB extension.
- **`deploy/roles.sql` takes the role names as psql variables.** It creates what is missing, gives the database to the writer, revokes `CONNECT` from `PUBLIC` and grants it to the reader, and gives the writer every table of `public` that another role owns. `deploy/compose.yaml` runs it on the first start of its volume, and `scripts/test-db.sh` on every start, through the same `deploy/initdb/roles.sh`.
- **Migration `0021` grants to `PUBLIC`.** `SELECT` on the twelve tables that `serve` and `status` read, and `ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO PUBLIC` for later ones. `runtime_version`, `epoch_dividend`, and `subnet_epoch` hold no grant. A later migration that creates a table no reader reads revokes the grant.
- **`serve` refuses to start when its role can write.** It asks `has_table_privilege` for every table of `public`, and the error names the role and the first table it can write.

This replaces the role setup of [D16](#d16-set-the-stores-rules-for-migrations-writes-and-tests), which granted with `ALTER DEFAULT PRIVILEGES FOR ROLE <migrate role> ... TO <api role>` from a script that no deploy file shipped.

**Reason.** Both processes connected as the superuser `bt` (finding S2 of [improvements](improvements.md)). A role name written in a migration would hold only for databases that use that name. `PUBLIC` names no role, and the setup decides who belongs to it by who may connect. The writer must own the tables, because DDL, `drop_chunks`, and `CALL run_job` need the owner, and TimescaleDB runs a policy job as the owner of its hypertable. The ingest lock is an advisory lock of the database, so it holds across roles, and `checkpoint reset` as the writer sees it.

A start that refuses a writer was chosen over a warning. A warning in a log is read after the fact, and a deploy that gives `serve` the writer's URL by mistake would serve with every right to change the data. Tests and benchmarks that build the server in code do not pass through the check.

The tests run the migrations as a writer that is no superuser, run the policy jobs of `subnet_price` as it, and hold the ingest lock as it. A role that only connects read every granted table, a compressed chunk among them, was refused on the three others and on every write, and served every data route and `/status`. `deploy/compose.yaml` was started under another project name: telemetry was off, `bt_writer` owned `bt`, and `migrate` and `status` ran as the two roles. `roles.sql` run over a database that the superuser had migrated gave the writer every table, the chunks, and the policy jobs.

**Alternatives considered.**
- *Grant to a role named in the migration, such as `bt_reader`.* An operator's database that names the role otherwise would get no grant, or a grant to the wrong role.
- *Read the reader's name from a setting of the database in each migration.* Every later migration would need a `DO` block that reads it, and a database set up after the migration ran would hold no grant.
- *Grant `pg_read_all_data` to the reader.* It reads every table, also those it has no need for.
- *Default privileges only, with no grant list.* The reader would read `runtime_version` and `epoch_dividend`, which it has no need for.
- *Warn and go on when `serve` can write.* See the reason above.

## D76. Keep the fact tables partitioned by `ts`, and bound a window by block number where the job's history is in blocks

**Decision.** `subnet_price`, `epoch_dividend`, `subnet_epoch`, and `basket_snapshot` stay hypertables on `ts`, with `ts` in each primary key. A window keeps its two kinds of bound. Its lower end is a chain time, `ts > anchor − 30 days`, which TimescaleDB uses to skip whole chunks. Its upper end, and the registration of a netuid, are block numbers, `block_number <= last_block` and `block_number >= registered_block`, which filter the rows of the chunks that remain. Nothing in the schema changes for release 1.

**Reason.** The finding (S9 of [improvements](improvements.md)) is that one window is bounded on two clocks, and that `block_number` has no index. The two clocks agree: the chain time of a block grows with its number, so each bound selects the same rows it would on the other clock. The cost of the block bounds is small today. The lower bound in `ts` already cuts the read to the chunks of the window, and inside them the primary key leads with `netuid` or `hotkey`, so a read takes one subnet's or one hotkey's rows. The block bounds then drop only the rows above the checkpoint, which exist only after `checkpoint set` moved a job back, and the rows below a registration. The sums of the largest subnet read 599,000 rows in 211 to 287 ms ([D73](#d73-compress-epoch_dividend-after-7-days-by-subnet-and-drop-the-two-unused-time-indexes)), and the `epochs` job runs them once per commit, not per request ([D48](#d48-store-the-sums-behind-an-epoch-apy-and-bring-them-up-to-date-in-every-commit-of-the-epochs-job)).

Partitioning by block number would make both bounds block numbers and the keys `(netuid, block_number)`. TimescaleDB then needs an `integer_now` function for its retention and compression policies, and the 30-day bound needs a block found from a time, which `Chain::first_block_of_window` does against a node and the store cannot do alone.

**What would make it worth changing.**
- A read that is bounded by blocks at both ends, such as a page of release 2 facts after a reorg, a repair of one block range, or a per-block history route, and that a `ts` bound cannot narrow to its chunks.
- A measured read of a window in which the block filter, not the `ts` bound, takes the time, such as a plan that reads a chunk's rows above the checkpoint in bulk.
- A chain whose block time changes so much that a fixed `ts` chunk holds very unequal numbers of blocks.

**What the change would be.** For each fact table, a new hypertable on `block_number` with chunks of 50,400 blocks, about 7 days at 12 s, an `integer_now` function that returns the highest committed block of the table's job, and a primary key that puts `block_number` where `ts` is. `ts` stays a column. Both window bounds become blocks: the job stores the first block of its window with each commit, as it stores `start_block_ts` today. A migration fills each new table from the old one, swaps the names, and moves the compression and retention settings. A hypertable cannot change its partition column in place. For `epoch_dividend`, 5.2 million rows, the copy would run while `ingest` and `serve` are stopped, as a contract migration ([D74](#d74-let-a-reader-run-on-a-later-additive-migration-and-stop-a-migration-that-waits-for-a-lock)).

**Alternatives considered.**
- *Partition by `block_number` now.* It costs a copy of every fact table and a function per table, for reads that are not slow.
- *Index `block_number` on each fact table.* No read narrows by block number alone, so the index would cost writes and space for no plan that uses it. [D73](#d73-compress-epoch_dividend-after-7-days-by-subnet-and-drop-the-two-unused-time-indexes) dropped the `ts` indexes for the same reason.
- *Bound both ends by `ts`.* The checkpoint is a block. After `checkpoint set` moves a job back, its table holds rows above the checkpoint, and a time bound would need the time of the checkpoint's block, which a row moved back does not hold. The block bound is exact.

## D77. Drop old chunks by the chain time of each job's commits

**Decision.**

- **Migration `0022` takes the retention policies of `subnet_price`, `epoch_dividend`, `subnet_epoch`, and `basket_snapshot` off their schedule.** Each policy stays, and its `drop_after` stays the age of its table.
- **After each commit, the writer of a job drops the chunks of its tables that the age leaves behind the chain time of the batch's last block.** `Job::HISTORY_TABLES` names the tables: `subnet_price` for `prices`, `epoch_dividend` and `subnet_epoch` for `epochs`, `basket_snapshot` for `baskets`. `Store::drop_expired` runs `drop_chunks` only on a table that has a chunk to drop, so most commits take no lock. A failure keeps the rows, logs a warning, and the next commit tries again.
- **The start check of C1 and the skip of D69 read the shortest policy among the job's tables.** Their rules do not change.

**Reason.** A policy counted its age from `now()`, and every window of the API from the chain time of the job's checkpoint (finding A7 of [improvements](improvements.md)). While `ingest` was stopped, `serve` went on serving windows anchored at the old checkpoint, and the policies dropped their oldest rows: after a stop of more than 3 days the 30-day windows held less than 30 days, and the root APR counted fewer snapshots than its `window_seconds` claimed. After 4 days `subnet_price` dropped its newest rows too, and `/v1/subnets` lost its prices. D69 covered the restart of a job and not the time it was stopped. Counting from the job's own chain time makes the 2 days of margin hold for any stop, because the window and the age move together, and only a commit moves them.

The test indexes recorded blocks of 2026-11-12, more than 4 days before the wall clock of the run. The commit kept those rows and one 3 days before them, and dropped the chunk of one 10 days before them. A stake route and the root APR on rows more than a year old answered the same bodies before and after the drops that the next commit of each job would make, and no retention policy was scheduled.

**Alternatives considered.**
- *Keep the policies on the wall clock, with a margin.* No margin covers a stop of any length, and a margin of weeks keeps weeks of rows that no window reads.
- *Clip the served window to what the policy left.* The values would be honest and shorter, and a stop of a few days would still lose history that nothing reads again.
- *A custom TimescaleDB job that reads the slowest checkpoint.* It would run on its own schedule, apart from the commit that moves the window, and a job of the database is harder to test and to see than a call of the writer.
- *Move the age into the code and remove the policies.* The start check of C1 and its error, which tells the operator to change the policy in a migration, read the policy today. Keeping the policy as the place of the age changes neither.
- *Drop inside the commit's transaction.* A drop that waits for a lock would hold the checkpoint row, and a failed drop would fail the commit. A drop after the commit can fail on its own.

A job that `jobs.<name>.enabled` turns off makes no commit, so its table keeps the rows it holds. It also gains none.

## D78. Refuse a key the binary does not read, and a count or a time outside its range

**Decision.**

- **`KEYS` in `crates/indexer/src/config/keys.rs` lists every key of every command, with what it takes.** A count takes a whole number between two bounds, a time a duration between two bounds, and every other key leaves the check to its own type, such as an address, a URL, or a start.
- **The load checks the merged layers against `KEYS` before it reads a command's sections.** A key that is not listed fails the load, from a file or from a `BT_` variable, and the error names the file or the variable and the nearest listed key. A count or a time outside its bounds fails with the key and the bounds. The removed keys of B4, C1, and E2 keep their own errors, which come first.
- **Every command checks every key, also the keys of sections it does not read.** `migrate` fails on a misspelt `api` key, so a typo shows the first time any command runs.

**Reason.** No config struct refused an unknown field, so a misspelt section or variable fell back to the default with no message (finding F6 of [improvements](improvements.md)). `deny_unknown_fields` on each struct cannot do it, because each command reads only its own sections from one shared file. A plain integer also loaded 0 where 0 serves nothing, as `api.max_connections` did. The bounds are wide. They catch a slip, such as a missing unit or a 0, and leave the tuning to the operator.

**Alternatives considered.**
- *`deny_unknown_fields` and `NonZero` types on each struct.* The structs of `migrate` and `status` would refuse the sections of `ingest` in the default file, and `NonZero` does not catch a time of `90` seconds written as `90`.
- *Warn on an unknown key and go on.* A warning in the first lines of a log that nobody reads at start keeps the silent default the finding is about.

## D79. Give each kind of failure its own exit code

**Decision.**

| Code | Meaning |
|---|---|
| 0 | Done, or stopped on a signal in time |
| 1 | Failed while it ran, such as a job whose node calls kept failing |
| 2 | The arguments do not parse. clap sets it |
| 3 | A stop on a signal was cut off, by the shutdown deadline or by a second signal |
| 69 | The start failed: the database, its schema, the node, or the listen address (`EX_UNAVAILABLE`) |
| 75 | Another `ingest` holds the lock of the database (`EX_TEMPFAIL`) |
| 78 | The settings do not load, or contradict what the database holds (`EX_CONFIG`) |

- **`Exit::of` in `crates/indexer/src/exit.rs` reads the code from the error.** A task that failed while the command ran is 1, whatever its cause. Otherwise the first mark in the chain decides: a figment error, a `jobs.<name>.start` that differs from the stored one, or a reader role that can write is 78. `StoreError::IngestRunning` is 75. A step of the start, which `Step` names, a connection to the node, a schema that does not match, or a database that does not answer is 69.
- **`Supervisor::run` returns `Stopped::CutOff` and `serve` returns `Drained::Dropped` when the deadline cut them off.** Both were `Ok` before, and the process exited 0.
- **`--version` prints the crate version and the commit** that `build.rs` reads from git, as `bt-indexer 0.1.0 (commit c2819a6ea27c)`. `--help` lists the layers of the settings and the codes.

**Reason.** Every failure exited with 1, so a supervisor could not tell a bad config, which a restart does not fix, from a node outage, which it may (finding F7 of [improvements](improvements.md)). The codes 69, 75 and 78 are those of `sysexits.h`, which systemd and many supervisors know. A restart policy can now stop on 78, wait on 75, and retry 69 and 1.

**Alternatives considered.**
- *Exit 0 after a stop that the deadline cut off, as before.* The writes are idempotent, so nothing is lost, but a stop that keeps hitting its deadline hides a hang, and the code is the one signal a supervisor reads.
- *A code per step of the start.* An operator reads the step from the log line, and a supervisor acts the same on each.

## D80. Define each rule of the domain from the chain or from a decision of this project

**Decision.**

- **`chain_text` trims with `str::trim`**, the Unicode `White_Space` set, after it replaces invalid UTF-8 and removes every NUL. The table of 25 code points of JavaScript's `trim()` is gone. A name or an identity field that ends in U+0085 now loses it, and one that ends in U+FEFF keeps it. Rows written before keep the old trim until the job writes them again.
- **`baskets` keeps reading every 500 blocks.** One `get_all_validator_baskets` call takes up to 34 s and about 444 KB. A span of 7 days still holds 100 snapshots, and the first interval of a span, which adds nothing to the root APR, is under 1% of it.
- **`nominators` keeps its definition**, the coldkeys whose `StakingHotkeys` list holds the hotkey, because it reads one chain item and needs no stake read.
- **The alert `CompatReadyFalse` is `ApiNotReady`.** A rule, a silence, or a route that names the old alert must change.
- **The module `format` of `bt-domain` is `pool`.** It computes the numbers of a pool and formats nothing.

**Reason.** These rules were kept because the reference squid had them (finding G2 of [improvements](improvements.md)). [D38](#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal) drops that goal, so each rule needs a reason of its own, written where the rule is defined. Unicode defines white space, and a byte order mark is not white space.

**Alternatives considered.**
- *Keep the JavaScript set.* It differs from Unicode in two code points, and its only reason was the squid.
- *Read baskets every 100 blocks, as `validators` does.* Five times the node time for a rate that changes little in 100 minutes.

## D81. Give each unit its own type, from the decode to the JSON field

**Decision.**

| Type | Holds | Where |
|---|---|---|
| `Rao` | A `u64` of rao: a price, a reserve of TAO, a NAV, a stake event's TAO | Every balance of TAO the chain stores |
| `RaoSum` | A `u128` of rao | `lifetime_volume`, `weighted_stake`, a market cap, a stake's value, `min_stake_rao` |
| `Alpha` | A `u64` of raw alpha | A reserve or an outstanding amount of alpha, a stake, a dividend |
| `Take` | A `u16` out of 65,535 | `Delegates`, `validator.take`, the epoch APY's gross |

- **The chain jobs wrap each integer they decode in its type,** and the store reads and writes each column through one function per type, such as `alpha_from_column` and `rao_sum_to_column`.
- **The types have no operators.** `RaoSum` has `checked_add` and `checked_sub`, and `Alpha` has `strict_add`. A sum of a `Rao` and an `Alpha`, or a comparison of the two, does not compile, and a doc test in `crates/domain/src/amount.rs` shows it.
- **A conversion is a named function:** `alpha_value(price, alpha)` gives the `RaoSum` of an amount of alpha at a price, `Alpha::root_tao` the TAO of a stake at netuid 0, `RaoSum::from(Rao)` widens, and `Take::fraction` gives the take as a fraction of 1.
- **`AmountString` takes only a typed amount,** through `From<Rao>`, `From<RaoSum>` and `From<Alpha>`. Its field is private. The served JSON and the OpenAPI document do not change.
- **A price stays a `Rao`,** the rao one whole alpha costs. `TaoWeight` and the `I96F32` bits of a moving price stay plain integers, because each is read in one function that states its scale.

**Reason.** Only `Rao` had a type, so two alpha amounts, or an alpha amount and a count, could be swapped without a compile error, and the take was a `u16` in one type and an `f64` in another (finding G3 of [improvements](improvements.md)).

**Alternatives considered.**
- *A generic `Amount<Unit>` with a marker type.* One type with one parameter reads the same at each use and adds trait bounds to every helper.
- *A separate JSON type per unit.* The field name already carries the unit, and the OpenAPI document would gain a schema per unit for one rule, digits in a string.

## D82. Make an item public only where another crate uses it

**Decision.**

- **The workspace sets `unreachable_pub = "warn"`,** and CI turns the warning into an error. `cargo fix` changed the 66 items it named to `pub(crate)`.
- **A reachable item that no other crate uses is `pub(crate)` too.** Each `pub` item that no other crate names was made `pub(crate)` in turn, and kept `pub` only where the build failed: a type in a public signature, or an item that a test or a benchmark of its own crate uses, because those build as crates of their own. Seven items lost `pub`.
- **The test helpers are one dev-only crate, `bt-test-support`,** with the modules `db`, `ingest` and `api`. It replaces the `#[path]` includes of `tests/support/mod.rs` from other crates, and the `dead_code` allows that each include needed.
- **The functions that compute in Rust what the store computes in SQL are in `bt_test_support::apy`:** `epoch_sums`, `root_window`, `EpochYield` and `BasketPoint`. They build `EpochSums` and `RootWindow` through their public fields. The tests of `bt-domain` that use them are integration tests, which link the same `bt-domain` as `bt-test-support` does.
- **Three `#[doc(hidden)] pub` hooks stay:** `bt_api::router_with` for the error tests, `bt_api::subnet_dtos` for the subnets benchmark, and `bt_chain::decode_total_hotkey_alpha` for the decode benchmark.

**Reason.** Test constructors and internal helpers were `pub`, so the public surface of each crate said nothing about what other crates rely on (finding G4 of [improvements](improvements.md)). A lint keeps the rule without a review.

**Alternatives considered.**
- *A `test-util` feature for the three hooks.* An item that the crate also uses itself would need a second, gated path to it, or a crate that depends on itself, for a test or a benchmark of the same crate.
- *Keep the `#[path]` includes.* Each includer compiled its own copy, and every item that one includer left unused needed `dead_code` allowed.

## D83. Deny every `as` cast, and round to `f64` in one place

**Decision.**

- **The workspace denies `clippy::as_conversions`.** It refused 47 casts, in code, tests and benchmarks.
- **An integer becomes an `f64` only through `bt_domain::ToF64`,** implemented for `u64`, `i64`, `i128` and `usize`, with tests. It is exact up to 2^53 and rounds to the nearest `f64` above. The APY and APR math, the price change, and every metric value use it.
- **A count becomes a `u64` through `u64::try_from`,** which saturates at `u64::MAX` in code and unwraps in tests. No supported target has a `usize` wider than 64 bits.
- **Six sites keep a cast, each under `#[expect(clippy::as_conversions, reason = "...")]` with its proof:** the quality of an `Accept-Encoding` item in thousandths, the EWMA rate as the `f32` its `REAL` column stores, a type override in one `sqlx` query that converts nothing, two test fixtures whose products stay below 2^53, and the row count of a benchmark, a `u32` times a `u16` widened to `i64` in a `const`, where `From` is not available.

**Reason.** The lints refused `unwrap` and indexing but allowed every `as`, so a later cast that truncated would pass CI (finding G5 of [improvements](improvements.md)). The narrower lints, `cast_possible_truncation`, `cast_sign_loss`, `cast_possible_wrap` and `cast_precision_loss`, are pedantic and would leave the lossless casts, which `From` states better. With 47 casts, denying all of them cost less than sorting them.

**Alternatives considered.**
- *Deny the four narrower cast lints.* They let a cast through when its types fit today, and a later change of a type turns it into a silent one.
- *Deny `arithmetic_side_effects` in every crate, as in `bt-domain`.* It is a separate rule about operators, and outside this decision.

## D84. Build the release for a long-running service, and check every dependency in CI

**Decision.**

- **`[profile.release]` sets `lto = "thin"` and `codegen-units = 1`.** The indexer runs for weeks, so it pays a slower build once for faster code. Thin LTO gives most of the gain of full LTO at a fraction of its link time.
- **It keeps `panic = "unwind"`.** `CatchPanicLayer` turns a panic in an API handler into a 500, and the supervisor reports a panicked job task as `RunnerError::TaskPanicked` before it stops the process. Both need the unwind.
- **It sets `debug = "line-tables-only"` and `strip = "none"`.** A backtrace and a profiler then name each function with its file and line, without the size of full debug info.
- **The `perf` profile inherits all of it,** so a benchmark measures the code that runs in production.
- **The workspace sets `rust-version = "1.99.1"`,** the toolchain that `rust-toolchain.toml` pins and CI builds with.
- **`deny.toml` holds the dependency policy, and CI runs `cargo deny --locked check`.** Every RustSec advisory and every yanked version fails the check, and an ignored advisory needs a reason in the file. A licence must be on a list of permissive licences that fit `MIT OR Apache-2.0`. Every crate must come from crates.io. A duplicate version warns and does not fail.
- **The advisory `RUSTSEC-2026-0543`, chrono unmaintained, is ignored.** sqlx 0.8 maps `TIMESTAMPTZ` to chrono's types, and no maintained release replaces it.

**Reason.** `Cargo.toml` had no release profile, so a release build had 16 codegen units, no LTO, and no line tables (finding H5 of [improvements](improvements.md)). Nothing checked the graph for advisories or licences. The first run of `cargo deny` found three advisories against `serde_json` 1.0.154, one against `url` 2.5.8, and four yanked versions, which `cargo update` fixed.

**Alternatives considered.**
- *`lto = "fat"`.* It links much slower for a small gain over thin LTO, and the gain was not measured here.
- *`panic = "abort"`.* A smaller binary, but a panic in one request would end the server.
- *Deny duplicate versions.* The graph holds several versions of `windows-sys`, `hashbrown` and others through upstream crates. A deny would need a skip list that changes with every upstream release.
- *`cargo audit`.* It checks advisories only. `cargo deny` also checks licences, sources and duplicates from one file.

## D85. Check a spec's metadata against the spec before it is used or stored

**Decision.**

- **`ingest` sets up no job before the head tracker has published its first head.** The tracker completes the spec table through each head before it publishes it. A job's setup reads blocks by number, and the source labels each with the specs of that table.
- **A fetched metadata is checked against its spec.** After the fetch, `Chain::metadata` reads the spec in the state of the block it fetched at. When the spec is not the one the table gave the block, the read fails with `SpecMismatch`, and nothing is cached or stored.
- **A stored metadata is checked when it is decoded.** It declares its spec in the `spec_version` of its `System` `Version` constant. When that is not the spec of its row, the read fails with `StoredMetadataMismatch`, and the operator clears the row.

**Reason.** The seed spec table could end below an upgrade inside a job's window. Before the head tracker added the upgrade, a job's setup read a block past it with the old spec as its label. The metadata fetched there was the new spec's, and it was cached and stored under the old spec. Later reads of the old spec's blocks then decoded with the wrong metadata, in that run and in every later one (finding RB1 of the final review). Waiting for the first head closes the cause, and the two checks stop any other path that labels a block wrongly from storing or using the wrong metadata.

**Alternatives considered.**
- *Check every stored metadata at start.* It decodes the metadata of every stored spec, about 0.45 MB each, on every start, including the specs that the run never reads. The check at decode time costs nothing more, and it runs before any value decodes with the metadata.
- *Check a stored row against the node at start.* It needs node requests per stored spec on every start.
- *Check fetched metadata by its `System` `Version` constant instead of a node request.* It saves two requests per fetch. The test fixtures serve real metadata under a made-up spec 0, so every test that decodes a made-up block would need new fixtures.
- *Replace a wrong stored row by itself.* The rows that the wrong metadata decoded stay wrong, so the operator has to act anyway, and a stop makes sure the operator sees it.

## D86. Run `migrate` only as the owner of the migrations table

**Decision.**

- **`migrate` refuses to run as a role that does not own `_sqlx_migrations`, once that table exists.** It checks before it applies anything, and the error names its role and the owner.
- **`deploy/roles.sql` sets the writer's default privileges.** It runs `ALTER DEFAULT PRIVILEGES FOR ROLE <writer> IN SCHEMA public GRANT SELECT ON TABLES TO PUBLIC`.

**Reason.** Migration `0021` runs `ALTER DEFAULT PRIVILEGES` without `FOR ROLE`, which covers only the tables that the role that ran it creates later. A database that a superuser migrated and `roles.sql` then gave to the writer had no such default for the writer, so a table of a later migration gave the reader no `SELECT`, and `serve` failed with `permission denied` (finding RS1 of the final review). A `migrate` as another role than the owner would also create tables that the writer does not own, which its policy jobs and its later migrations cannot change.

**Alternatives considered.**
- *Grant `SELECT` in each migration that creates a table.* It works for any role, but each new migration must remember it, and the tables would still belong to the role that ran it.
- *Change migration `0021`.* An applied migration does not change, and a new migration would again cover only the role that runs it.

## D87. Pass the role passwords to `deploy/roles.sql` in the environment

**Decision.** `deploy/roles.sql` reads the writer's and the reader's passwords with `\getenv` from `DB_WRITER_PASSWORD` and `DB_READER_PASSWORD`, the names that `.env.example` and `deploy/compose.yaml` use. No `psql` argument holds them. A role that exists keeps its password and needs none. A role that is missing and has no password stops the script with an error that names the variable. `deploy/initdb/roles.sh`, `scripts/test-db.sh` and the test support pass them the same way.

**Reason.** The passwords were `psql -v` arguments, which every process list and the shell history show (finding RS7 of the final review). The names do not start with `BT_`, because `bt-indexer` refuses every `BT_` variable that is not a setting.

**Alternatives considered.**
- *A `.pgpass`-style file.* It holds passwords to log in with, not passwords to set.
- *`\prompt`.* It needs a terminal, and the compose setup and the tests have none.

## D88. Let one `/status` request run at a time, and never shed `/readyz`

**Decision.**

- `/status` has shed layers of its own: a limit of one request at a time, `server overloaded` at once for the next one, and the timeout `api.request_timeout`. They are not the layers of the data routes, so a full data pool sheds neither `/status` nor `/readyz` ([D49](#d49-let-in-no-more-requests-than-the-pool-serves)).
- `/healthz` and `/readyz` have no limit and no timeout layer. `/readyz` still gives `SELECT 1` one second.
- `OPS_DB_CONNECTIONS` moves from the binary to `bt-api`, and the limit of `/status` is one less than it, so the ops pool keeps a connection that `/status` cannot take.

**Reason.** The ops routes shared a pool of 2 with no limit and no timeout (finding RA1 of the final review). A few hundred `/status` requests at once queued on the pool, `/readyz` waited past its one second for a connection and answered 503, the balancer dropped the replica, and `ApiNotReady` fired. A test sends 300 `/status` requests on a pool of 2 while every read of `checkpoint` waits for a lock. Without the limit `/readyz` answered `database: no answer to SELECT 1 within 1 s`. With it one `/status` ran, 299 answered `server overloaded`, and `/readyz` answered 200 once the lock was gone. `/status` is for operators and scripts, so one at a time is enough, and a client that gets the 503 tries again after the `Retry-After` of 1 second.

**Alternatives considered.**
- *Answer `/readyz` from the result that `refresh_gauges` computes every 10 seconds.* That check reads through the same pool, so a flood of `/status` would starve it too. `/readyz` would also be up to 10 seconds old, and it would need an answer for the time before the first result.
- *Put `/status` under the limit of the data routes.* A full data pool would then shed it, which D49 avoids, so an operator could not see where the jobs are while the API is busy.
- *A limit on `/readyz` too.* A shed probe reads as not ready, which is the failure this decision removes. A probe is cheap, and the orchestrator sends few.

## D89. Hash the build commit into every `ETag`

**Decision.** The hash behind every `ETag` also takes the commit the binary was built from, the `BT_GIT_COMMIT` that `crates/indexer/build.rs` sets. `bt-indexer serve` passes it with `AppState::built_from`. A state made without it, as the tests make, has the commit `unknown`, the value of a build outside git.

**Reason.** The hash took the crate version and the API document ([D50](#d50-tag-each-answer-with-the-commits-it-was-computed-from-and-keep-its-encoded-bodies)). A deploy that fixes how a value is computed changes neither, so clients got 304 for the old bodies until a job that feeds the route committed (finding RA5 of the final review). That is 20 minutes on `/v1/validators`, and without end while `ingest` is stopped. Every replica of one build has the same commit, so a client that moves between them still gets its 304, and a test checks both.

A build outside git, such as from a source archive, reports `unknown`. Two such builds of one crate version and one API document give the same tags, as before this decision. Build a release from a git checkout so that a fix reaches clients at once.

**Alternatives considered.**
- *A key that each process draws at its start.* D50 rejects it: no tag would match at another replica.
- *Mark a dirty tree in the commit.* A release is built from a clean checkout, and a test build changes with every edit for no gain.

## D90. Keep a client request id only when it is short and plain

**Decision.** `serve` keeps the client's `x-request-id` when the request has one value of 1 to 64 bytes, each an ASCII letter, a digit, `.`, `_` or `-`. Otherwise it removes it, and `SetRequestIdLayer` gives the request a UUID. The response carries the id that the logs carry.

**Reason.** The id goes into the span of the request, and so into every log line it writes. A client could send any length and any text there (finding RA7 of the final review). 64 bytes hold a UUID, a W3C trace id of 32 hex digits, and the ids that proxies such as nginx's `$request_id` make. The characters cover them, and none of them can break a log line or a log query. A client whose id is replaced still gets the id the logs carry, so it can quote it in a report.

**Alternatives considered.**
- *Always generate the id.* A proxy or a client that sets its own id could then not follow a request across the two logs.
- *Cut a long id to 64 bytes.* Two ids that start alike would read as one request.

## D91. Pass the request gate to each `BlockSource` method

**Decision.**

- **Each `BlockSource` method takes `gate: &Gate`.** `Gate` holds the limits, the worker label, and the count of requests of one `Chain`. `Chain` passes its own gate to each method it calls.
- **A source sends each node request through `Gate::send`,** which takes a permit and a rate token, bounds the request by `chain.rpc_timeout`, and records the metrics of D65. `SubxtSource` does it in `classified`, for each request. `FixtureSource` does it once per method call, as one request.
- **A source that wraps another passes the gate on.** `Recorder` and the `Counted` source of `chain validators` do.
- **A test that calls a source with no `Chain` builds a gate with `Gate::new(limits, worker)`.**
- The task-local value, `BlockSource::GATES_EACH_REQUEST`, and the path that sent a request with no gate are gone.

**Reason.** The gate reached `SubxtSource` through a task-local value that `Chain::call` set, and a request outside a `Chain` call went out with no permit, no token, no timeout, and no metric, and with no error (finding QC1 of the final review). A wrapping source did not set `GATES_EACH_REQUEST`, so `Chain` gated a `Recorder` or `Counted` source over a node once per call, and the requests inside the call went out ungated. A parameter makes the gate part of each method's contract, so neither case can happen.

**Alternatives considered.**
- *The source holds the gate that `Chain::for_worker` gives it.* Each worker would need its own source value that shares the node client and the caches of the others, so `SubxtSource`, `FixtureSource`, `Recorder`, and `Counted` would each move their state behind an `Arc`. The parameter changes the signatures and nothing else.
- *Keep the task-local value and fail a request outside a call.* The gate would still be hidden from the reader of a source, and a wrapping source would still have to know about it.

## D92. Build the image from a listed context and give it the commit as an argument

**Decision.**
- **`.dockerignore` excludes everything, then lists what the release binary compiles from.** These are the manifests, `Cargo.lock`, `.cargo`, `.sqlx`, `crates`, `config/default.toml`, `openapi.json`, and `fixtures/specs.csv`.
- **`rust-toolchain.toml` stays out of the context.** The tag of the builder image names the toolchain.
- **The build argument `BT_GIT_COMMIT` gives the binary its commit.** `crates/indexer/build.rs` takes the commit from that variable when the builder sets it, then from git, and otherwise writes `unknown`.
- **The binary keeps its symbols in the image,** as the release profile of D84 builds it.

**Reason.** A list of what to exclude lets a new file into the context until someone adds it to the list, and `.env` holds the node URL and the passwords. A list of what to include fails the build when a needed file is missing, which is seen at once.

`rust-toolchain.toml` asks for `clippy`, `rustfmt` and `rust-analyzer`. With the file in the context, rustup downloads them on each build of the dependency layer, and the build uses none of them. `rust-version` in `Cargo.toml` names the same toolchain, so Cargo refuses the build when the image's toolchain is older.

The commit is part of every `ETag` ([D89](#d89-hash-the-build-commit-into-every-etag)), and `--version` and the startup log print it. A context with `.git` would make every commit, fetch and stash a new context, and would send the whole history to the builder. One argument changes only the last layer.

**Alternatives considered.**
- *List what to exclude.* See the reason.
- *Mount `.git` as a second build context.* A plain `docker build .` would then give a different binary from a build with the mount, and the mount changes on every git command.
- *Strip the binary.* The image would be smaller, and a backtrace and a profile would lose their function names (D84).

## D93. Run the indexer in compose and scrape it there

**Decision.**
- **`deploy/compose.yaml` runs `migrate`, `ingest` and `api` from one image,** which it builds from the repository. `migrate` runs once per `up`, and the other two wait for it with `service_completed_successfully`.
- **Compose builds each service's database URL from the role passwords.** `migrate` has the writer's URL. `api` has only the reader's. `ingest` has both, because `status` reads as the reader.
- **`ingest` gets the node URL and the five `BT_JOBS__<NAME>__START` variables, each only when it is set.** Any other setting needs a compose override file.
- **Only the API port is published, on `PUBLISH_ADDR`.** The two metrics ports stay inside the compose network.
- **Prometheus scrapes `ingest:9100`, `api:9101` and `postgres-exporter:9187`.** It no longer scrapes the host, so it does not see an indexer that runs outside compose.
- **`postgres-exporter` connects as the reader, with its `wal` collector off.**
- **`ingest` and `api` have no healthcheck.**

**Reason.** One command should bring up a working indexer on a clean machine (roadmap M5). A one-shot `migrate` keeps the rule of [D86](#d86-run-migrate-only-as-the-owner-of-the-migrations-table): the migrations run once, as the writer, before any process reads the schema. `api` cannot write by mistake when it never holds the writer's URL.

A scrape target for the host beside the one for the service would always have one of the two down, and `IndexerDown` and `ApiNotReady` fire on `up == 0`. This replaces the part of [D61](#d61-bind-to-loopback-by-default-allow-only-get-and-head-in-cors-and-leave-the-per-client-limit-to-the-proxy) that had the bundled Prometheus scrape the host.

The reader can read every table, which is what the size and statistics collectors of the exporter need. Listing the WAL directory needs `pg_monitor`, and no panel reads that.

The image has no shell and no HTTP client, so a healthcheck would need a new subcommand. Prometheus already scrapes both processes, and `IndexerDown` and `ApiNotReady` report one that stops answering.

**Alternatives considered.**
- *Give `ingest` the whole `.env` with `env_file`.* The container would then hold the superuser's password and the Grafana password.
- *Keep the host targets, for an indexer run with `cargo run`.* See the reason. A developer who runs the binary on the host reads its `/metrics` directly.
- *A third role with `pg_monitor` for the exporter.* It is one more password to set, for the one collector that no panel uses.
- *A `health` subcommand for a compose healthcheck.* It is new code that only compose would call.

## D94. Compute every price before spec 391 from storage, in the chain's own steps

**Decision.** In release 2, the `prices` job has two price sources. Where the runtime API metadata declares `current_alpha_price_all`, from spec 391, the job calls it as before. For every older block it computes each subnet's price from storage, in the fixed-point steps of the runtime's own `current_price` (`pallets/swap/src/pallet/impls.rs`). It never calls `current_alpha_price`.

- **Three more items join the job's one `state_queryStorageAt`.** They are `SubtensorModule.SubnetMechanism` (key `Identity`), `Swap.SwapV3Initialized`, and `Swap.AlphaSqrtPrice` (both `Twox64Concat`). The last two are asked for only when the executing spec declares them.
- **The price is a `U96F32` first, then rao.** `bits` below is that number times 2^32, and the stored price is `bits × 10^9 / 2^32`. Each division drops the remainder.

  | Subnet | `bits` |
  |---|---|
  | `SubnetMechanism` is not 1 | `2^32`, a price of 1 |
  | `SwapV3Initialized` is true | `(AlphaSqrtPrice² / 2^64) / 2^32`, with `AlphaSqrtPrice` as its raw `u128` |
  | Not initialized | `tao_reserve × 2^32 / alpha_reserve`, or 0 when `alpha_reserve` is 0 |

- **A swap item that the executing spec does not declare means not initialized.** This is the case for every block up to the upgrade block 5,947,548, so the blocks before spec 290 need no formula of their own.
- **A result that does not fit its type is an error.** The chain saturates instead.
- **The source still comes from what the metadata declares, never from a spec number or from a stored key.** `AlphaSqrtPrice` and `SwapV3Initialized` keep 128 stored keys after spec 423 stops declaring them, with values that no longer change. The keys were still there at block 8,636,191, and gone at 9,490,862.
- **It replaces two parts of [D10](#d10-read-prices-from-the-runtime-api-not-from-v3-storage-math),** the calls of specs 290 to 390 and the formula `SubnetTAO × 10^9 / SubnetAlphaIn` before them.

**Reason.** The two ways give the same number, and one of them costs 5 calls a block where the other costs 133.

- **The prices are equal.** On 2026-12-16 a prototype compared this math with `current_alpha_price` at 36 blocks: the edges of the era, blocks next to them, and a block that each of the era's 31 mainnet specs executed. All 4,608 prices were equal, to the rao. That covers subnets with and without an initialized swap, 128 of them not initialized at 5,947,548 and 17 at 5,947,549.
- **The math is one function for the whole era.** `current_price` and its caller in `runtime/src/lib.rs` do the same steps in the source of all 31 specs.
- **The calls decide the time.** The era has 1,835,309 blocks. At 120 calls a second, 133 calls a block take 23.5 days and 5 calls a block take 21.2 hours, and both are floors. On the node of [the measurement](design/03-ingestion.md#the-price-era-of-specs-290-to-390-measured) the runtime API read 0.059 blocks a second and the math 1.79, so the era would take about 357 days or about 12.

Before spec 290 no runtime API gives a price to compare with. The chain used the same steps there: `get_alpha_price` (`pallets/subtensor/src/staking/stake_utils.rs`, read at specs 233, 252, 273 and 277) gives 1 for a subnet without a pool, 0 without alpha, and otherwise a division into 32 fractional bits. D10's formula divides once. On the 128 recorded prices of `prices_before_290` it is 1 rao off the chain's steps for 16, so a candle would change its rounding at block 5,947,548. No stored row changes, because release 1 reads nothing before spec 475.

D10 rejected this math because it repeats chain code that the runtime exposes, and because its result can differ by 1 rao. The era is over, so its code cannot change again, and the steps above do not differ.

**Not proven on the chain.** No sampled subnet had a mechanism other than 1, so that row of the table comes from the source alone. No sample was checked for an `alpha_reserve` of 0 either. Unit tests cover both.

**Alternatives considered.**
- *One `current_alpha_price` call per subnet.* It needs no math of ours. It costs 244,096,097 calls for the same numbers.
- *The same calls, sent at once instead of one after another.* The node's quota set the rate in the measurement, so more calls in flight do not help there. On a node with no quota the floor of 23.5 days stays.
- *Keep D10's formula before spec 290.* Two formulas and three sources would stay in the code, for prices that are 1 rao off the chain's.
- *Fewer points in this era, such as one block in ten.* The candles would have a hole in their resolution for 255 days, and the math makes it unnecessary.

## D95. Decode every era with the executing spec, with no special case for a value translated in place

**Decision.** The readers of R2.1 need no case for a value that a migration rewrote into another encoding. Storage and events decode with the executing spec, as [D6](#d6-decode-storage-and-events-with-the-executing-spec-and-runtime-apis-with-the-blocks-own-spec) sets. `metadata diff` gains the three items of [D94](#d94-compute-every-price-before-spec-391-from-storage-in-the-chains-own-steps), so that `docs/shape-changes.md` covers every item that R2.1 reads.

**Reason.** The check of 2026-12-16 covered every item that the `prices` job reads, `System.Events`, and the 22 events of `EVENTS`. It searched subtensor's migrations for a write to one of these items, at every mainnet spec from 219 to 498 that has a commit. It then read the stored bytes on both sides of each upgrade that could matter. Specs 240, 457 and 472 have no commit on subtensor's `main`, so their migrations were not searched.

| What changes | Where | What the chain shows |
|---|---|---|
| `SubnetVolume` from `u64` to `u128`, the one `translate` of an item that `prices` reads | Spec 233, block 4,920,350 | The map holds 0 keys at 4,920,350 and 64 keys of 16 bytes at 4,920,351. There was no value to translate |
| Netuids and amounts become `NetUid`, `TaoBalance` and `AlphaBalance` | Spec 432, block 8,636,190 | Every value keeps its length of 8 bytes across 8,636,189 to 8,636,191, and 16 for `SubnetVolume`. Values move by at most 0.1% between blocks, so none was read in another unit |
| The swap items `SubnetMechanism`, `SwapV3Initialized`, `AlphaSqrtPrice` | Specs 290 to 422 | No type change while they are declared |
| The fields of the events | The 13 upgrade blocks of [chain data](design/02-chain-data.md#find-every-shape-change-before-writing-a-decoder), and spec 432 | `System.Events` is written again in every block, so no migration can translate it. All 14 blocks decode with the executing spec's metadata and no error. So do all 1,126 blocks of a sample that takes every 5,000th block from 4,920,350 to 9,490,862, each upgrade block, and the block after it. A second sample continues to 9,676,554 in the same way, and its 52 blocks, across specs 490 to 498, decode with no error |

Some migrations did rewrite values in the same encoding. Each is the chain's own state from that block on, so the indexer stores what it reads and corrects nothing.

- `migrate_rao` (spec 233) creates the pools. `migrate_fix_root_subnet_tao` (290), `migrate_fix_root_tao_and_alpha_in` (306) and `migrate_fix_root_pot_shortfall` (459) correct root, which has no row in `subnet_price`.
- `migrate_cleanup_swap_v3` (423) adds the provided reserves to `SubnetTAO` and `SubnetAlphaIn`. All 129 provided values of both maps were 0 at block 8,486,592, so no reserve moved.
- `migrate_fix_rao_alpha_out_accounting` (446) raises `SubnetAlphaOut`. Between blocks 8,843,319 and 8,843,320 the sum over all subnets rose by 1,618,447 alpha, and one subnet's value by 0.7%. `alpha_out` in `subnet_price` has that step. The price does not depend on it.
- `migrate_alpha_v2` (473) lowers `SubnetAlphaOut` as it deletes dust, over many blocks.

**Two traps for a reader of the old eras.**
- A key can outlive its declaration. `SubnetTaoProvided` and `SubnetAlphaInProvided` keep 129 keys until block 8,636,190 and hold none at 8,636,191. `AlphaSqrtPrice` and `SwapV3Initialized` still hold 128 at 8,636,191, and none at 9,490,862. A reader asks the metadata whether an item exists, not the storage.
- Block 4,920,350 is the one block of the range that spec 219 executed, and 219's `StakeAdded` and `StakeRemoved` have two fields. That block holds 86 events, and none of them is one that we index, so no struct for that shape is needed. The decoder still fails on it, and does not guess.

This entry is here and not in `docs/shape-changes.md`, because `metadata diff` writes that whole file and the next run would drop a section written by hand.

**Alternatives considered.**
- *A check in the code that compares value lengths at each upgrade block.* The decoder already fails on bytes that are left over or missing.
- *Trust D6's samples.* They cover release 1's items and 7 older upgrade blocks. They did not cover the swap items, spec 432, or the source of the migrations.

## D96. Store a dividend before spec 261 with no stake

**Decision.** `epoch_dividend.stake_at_epoch` becomes nullable. A dividend that the chain recorded before it recorded the stake gets its row, with `NULL` in that column.

- **`NULL` means that the chain did not store the value.** `TotalHotkeyAlphaLastEpoch` first exists at spec 261, whose upgrade block is 5,328,895, so the first block that can hold a value is 5,328,896. From there on the reader always gives a stake, and a missing one stays an error.
- **A yield over a span that holds such a row is `null`.** The sums of `stake_yield` must carry that. Today the query takes `ELSE 0` when the stake is not above 0. It would count a missing stake as an epoch that earned nothing, and the APY would be too low, with no error.
- **The change lands with the job that needs it.** R2.1 does not read `epochs` before spec 261, because `jobs.epochs.start` stays `window:31d`. These change together, when `epochs` first gets a `full` start:
  - A migration drops `NOT NULL` from `epoch_dividend.stake_at_epoch` and from `stake_yield.log_growth`, and removes the 33-day retention of `epoch_dividend` and `subnet_epoch`.
  - `insert_epoch_dividends` writes `NULL` before spec 261. Today it returns `StoreError::Missing`, and the test `a_dividend_with_no_stake_at_epoch_stops_the_job_and_names_the_block` pins that. From spec 261 on it still does.
  - `EpochSums.log_growth` becomes an `Option`. `sum()` skips a `NULL`, so the query needs its own test for one, such as `bool_or(stake_at_epoch IS NULL)`.

**Reason.** A dividend is a fact that the chain stored, and the stake is a second fact that it did not store yet. Dropping the row would lose the first because of the second. `subnet_epoch` records every epoch that ran, so an epoch without rows in `epoch_dividend` reads as one that paid nobody, and that would be wrong for every epoch from block 4,920,351 to 5,328,895. [D6](#d6-decode-storage-and-events-with-the-executing-spec-and-runtime-apis-with-the-blocks-own-spec) already lists the item as optional, and the reader already gives `None`.

`ALTER TABLE ... ALTER COLUMN stake_at_epoch DROP NOT NULL` works on the compressed table. On TimescaleDB 2.31.0, in a transaction, it ran on a hypertable of 7 compressed chunks. An insert of `NULL` into a compressed chunk and into a new one then worked, and the existing 1,000 rows did not change. The query's `CASE` gave 0 for both `NULL` rows, which is the wrong yield described above.

**Alternatives considered.**
- *No row before spec 261.* The column keeps `NOT NULL`, and the table loses about 57 days of dividends. See the reason.
- *`TotalHotkeyAlpha` at the same block as a stand-in.* It is the stake after the epoch paid its dividends, not the stake that earned them, so one column would hold two meanings.
- *0.* The column allows it, and a real stake can be 0. Nobody could tell the two apart.
