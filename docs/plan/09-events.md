# Stage 9. Index events and full price history

> **History.** This plan is written before the code, as the other stages were. Where the two differ, [the design documents](../design) and [the decisions](../decisions.md) describe the indexer as it is. No step of this stage is done.

This stage closes roadmap [R2.1](../design/10-roadmap.md#r21-index-events), the first milestone of release 2. It adds the `events` job with its tables, and it gives `prices` its whole history. Release 1 must be merged, and steps 56 to 61 done.

The three questions of [the outline](release-2-outline.md#answer-three-questions-before-the-first-full-history-job) have their answers, and the steps build on them:

- Every price before spec 391 comes from storage ([D94](../decisions.md#d94-compute-every-price-before-spec-391-from-storage-in-the-chains-own-steps)).
- No value needs a special case at an upgrade block ([D95](../decisions.md#d95-decode-every-era-with-the-executing-spec-with-no-special-case-for-a-value-translated-in-place)).
- `stake_at_epoch` becomes nullable when `epochs` first reads before spec 261, which is after this stage ([D96](../decisions.md#d96-store-a-dividend-before-spec-261-with-no-stake)).

**The order.** The riskiest unknown comes first. One event that does not decode stops the job ([D11](../decisions.md#d11-stop-on-a-decode-error)), and the backfill takes days, so steps 62 and 63 build the decoder and run it over a sample of the whole range before any table exists. The sample also measures the rate that decides how long step 70 runs. Steps 64 to 66 build the job, steps 67 and 68 give `prices` its history, and steps 69 and 70 run both backfills.

**What a prototype measured.** The numbers are from 2026-12-16, on an Apple M1 Pro with 8 cores and 32 GB, against a public archive node. Your node gives other rates.

- A block costs 2 calls, its hash and one `state_queryStorageAt`. 600 blocks at six heights read at 5.1 to 5.5 blocks a second, 8 at once. At the median of 5.4, the 4,570,513 blocks from 4,920,350 to 9,490,862 take about 10 days.
- The decode took about 0.2 to 1.1 ms a block, so the node sets the rate and not the decoder.
- `prices` makes 5 calls a block before spec 391 and 6 from it, so both backfills together make about 33.7 million calls. That is 3.25 days at 120 calls a second, a floor. At the 8.9 to 10.8 answered calls a second of the public node it is 36 to 44 days. Run step 70 against a keyed node.
- A sweep read every 5,000th block from 4,920,350 to 9,490,862, each upgrade block, and the block after it. All 172,122 events of its 1,126 blocks decoded with the executing spec's metadata. So did the 11,624 events of 52 blocks from there to 9,676,554, which covers the specs up to 498. The sweep is a sample of 1 block in 4,059, so it lowers the risk and does not remove it.
- The sample held 25.6 transfers, 6.3 staking events, and 2.1 position events a block. In proportion, the whole range gives about 117 million rows of `transfer`, 29 million of `staking_action`, and 9.8 million of `position_event`, almost all of them `RootClaimed`. Transfers come in bursts: 100 blocks from 8,500,000 held 20,015 of them.
- The sample met 12 of the 22 indexed events. `NetworkRegisteredAt` led to a block with `NetworkAdded` and `NetworkRemoved`. Step 62 lists a block for each of these 14, and step 63 finds the other 8.

Plan R2.2 when this stage is done. The folder, the reconciler, and the `subnet` history are not part of it.

## Step 62. `feat(chain): read and decode a block's events`

- **Goal.** `Chain::events(at)` returns the rows that the `events` job writes for one block, for 2 node calls. It decodes every event of `EVENTS`, in every shape that [shape changes](../shape-changes.md) lists.
- **Files.** `crates/domain/src/event.rs`, `crates/domain/src/rows.rs`, `crates/domain/src/lib.rs`, `crates/chain/src/events.rs`, `crates/chain/src/events/shapes.rs`, `crates/chain/src/jobs/events.rs`, `crates/chain/src/jobs/mod.rs`, `crates/chain/src/items.rs`, `crates/chain/src/lib.rs`, `crates/chain/src/config.rs`, `crates/chain/tests/events.rs`, `crates/chain/tests/decode.rs`, `crates/chain/tests/specs.rs`, `crates/indexer/src/dev/fixture.rs`, `fixtures/state/events_*.json`, `fixtures/metadata/`, `docs/design/01-overview.md`, `docs/design/02-chain-data.md`, `docs/design/09-quality.md`.
- **Shape.**

  ```rust
  // crates/domain/src/rows.rs. One list per table.
  pub struct BlockEvents {
      pub state: BlockState,
      pub parent_hash: BlockHash,
      pub staking: Vec<StakingAction>,
      pub transfers: Vec<Transfer>,
      pub baskets: Vec<BasketFlow>,
      pub positions: Vec<PositionEvent>,
  }

  // crates/domain/src/event.rs. Every row holds its `event_index`.
  pub struct StakingAction {
      pub event_index: u32, pub extrinsic_index: Option<u32>, pub kind: StakingKind,
      pub coldkey: Coldkey, pub hotkey: Hotkey, pub netuid: NetUid,
      pub tao: Option<Rao>, pub alpha: Option<Alpha>, pub fee: Option<Rao>,
  }
  pub enum StakingKind {
      Added, Removed, Recycled, Burned,
      Moved { to: Hotkey, netuid: NetUid }, Transferred { to: Coldkey, netuid: NetUid }, Swapped { netuid: NetUid },
  }

  // crates/chain/src/events.rs. `md` is the metadata of the spec that executed `at`.
  pub struct Decoded { /* the four lists */ }
  pub fn decode_events(at: BlockRef, md: ArcMetadata, raw: Vec<u8>) -> Result<Decoded, DecodeError> { todo!() }

  impl<S: BlockSource> Chain<S> { pub async fn events(&self, at: BlockRef) -> Result<BlockEvents, ChainError> { todo!() } }
  ```

- **Who writes what.** You write the domain types, `events`, and the decoders of the staking events. The agent writes the other decoders after your pattern, extends `fixture record`, records the fixtures, and writes the tests. Review checks:
  - `decode_events` builds subxt's own `SubstrateConfig` for the one block. `set_metadata_for_spec_versions` gets the pair of `at.spec.executed_by` and `md`, and `set_spec_version_for_block_ranges` gets a range of one block. The prototype decoded the events of 4,920,350, 5,228,683, and 8,765,683 this way. The metadata of the block's own state failed at the first two.
  - Delete what this replaces, which is `stake_added_at`, `StakeAdded`, `raw_events`, and the `Subtensor` config. The spec comes from the `BlockRef`, so no second copy of the version table can go stale. The two tests at block 5,228,683 move to `decode_events`, and the [config section](../design/02-chain-data.md#give-subxt-the-spec-and-metadata) of the design changes with the code.
  - `System.Events`, `Timestamp.Now`, and `System.ParentHash` go into one `StorageQuery::Keys`. No header is fetched. The prototype compared the stored parent hash with the hash of the block before at 935 blocks, and all were equal.
  - A missing `System.Events` value is an error here. Every block stores at least the event of its timestamp extrinsic, so an empty answer is a failed read and not a quiet block.
  - The whole value is walked, and an event that we do not index still has to decode. A wrong length shifts every event after it.
  - An event that `EVENTS` lists and no arm handles is an error, and only an event outside `EVENTS` is skipped.
  - Only `StakeAdded` and `StakeRemoved` need two structs. They are tuples, and spec 257 appends the fee. The match is on the executing spec.
  - `ColdkeySwapped` and `RootClaimed` have named fields, so one struct with the fields that both shapes hold decodes both. Each still gets a fixture of each shape, before and from spec 385 and before and from spec 441.
  - Every other row of `docs/shape-changes.md` is an index change or a newtype, and the same struct decodes it. Events are matched by pallet and variant name, never by index.
  - `event_index` is `Event::index()`, the position in the block. `Event::event_index()` is the number of the variant in its pallet, and using it makes the primary key collide.
  - The kinds of `PositionEvent` name the chain's events one to one. The table has one `liquidity_changed` for the three liquidity events, so the store maps them in step 64. The sweep of step 63 can then tell them apart.
  - `extrinsic_index` is `Some` only in `Phase::ApplyExtrinsic`.
  - Tuple events put the coldkey first and basket events put the hotkey first. Each shape uses `Coldkey` and `Hotkey`, so a swap does not compile.
  - Spec 219's two-field `StakeAdded` gets no struct. Only block 4,920,350 could hold one, and it holds none ([D95](../decisions.md#d95-decode-every-era-with-the-executing-spec-with-no-special-case-for-a-value-translated-in-place)).
  - A fixture of a new spec needs its metadata file, and `items.rs` asserts that there are 17 of them.
  - The decode runs on the read task. Do not add `spawn_blocking` unless a profile shows that the decode limits the job.
- **Concepts.**
  - *Derived decoding by field name.* A struct with named fields that derives `DecodeAsType` takes the fields it names and skips the rest. A tuple struct must match the whole tuple. Trap: the two look alike in a test that has only one era. Source: [docs.rs, `DecodeAsType`](https://docs.rs/scale-decode/0.16.2/scale_decode/trait.DecodeAsType.html).
  - *Matching a tuple of strings.* `match (event.pallet_name(), event.event_name())` compares by value and needs a `_` arm, because the compiler cannot list every string. Trap: the arm for "not ours" also takes a name that you spelled wrong. Source: [the Rust reference, match expressions](https://doc.rust-lang.org/reference/expressions/match-expr.html).
- **Check.** `cargo test -p bt-chain --test events` passes `a_block_costs_two_calls`, `the_parent_hash_comes_from_storage`, and one snapshot test per fixture. These blocks hold 14 of the 22 events:

  | Block | Events |
  |---|---|
  | 4,935,350 | `StakeMoved`, `StakeRemoved` |
  | 5,090,350 | `StakeSwapped` |
  | 5,145,350 | `StakeTransferred` |
  | 5,228,683 | `StakeAdded` with no fee, at an upgrade block |
  | 6,135,350 | `LiquidityAdded` |
  | 6,645,350 | `AlphaBurned` |
  | 6,813,653 | `RootClaimed` with no `tao` |
  | 8,445,350 | `HotkeySwappedOnSubnet` |
  | 8,618,670 | `NetworkAdded`, `NetworkRemoved`, `Transfer` |
  | 8,770,350 | `BasketDeposited` |
  | 9,495,863 | `BasketClaimed`, `RootClaimed` with `tao`, `StakeAdded` and `StakeRemoved` with a fee |

## Step 63. `feat(chain): sweep a block range for events that do not decode`

- **Goal.** A development command runs `Chain::events` on every `k`-th block of a range, on each upgrade block, and on the block after it. It reports what does not decode, which events it met and where, and the rate. It needs no database. It also finds a block for each fixture that step 62 lacks.
- **Files.** `crates/indexer/src/dev/events.rs`, `crates/indexer/src/dev/mod.rs`, `crates/indexer/src/cli.rs`, `crates/chain/tests/events.rs`, `fixtures/state/events_*.json`, `fixtures/metadata/`.
- **Shape.**

  ```rust
  // crates/indexer/src/cli.rs, in ChainCmd
  Events { from: BlockNumber, to: BlockNumber, every: NonZeroU32 }
  ```

- **Brief for the agent.** Add `bt-indexer chain events --from <n> --to <n> --every <k>`. Build the chain with `node::chain_over` and `with_specs(VersionTable::seed())`, because `node::chain` has no spec table and asks the node for the specs of every block. Take the upgrade blocks from the same table. Read 8 blocks at once. Print one line per block that does not decode, one line per kind of row with its count and the first block that held it, and one summary line. Exit with code 1 when a block did not decode.
- **Who writes what.** The agent writes the command. You find the blocks for the missing fixtures. Review checks:
  - The command calls `Chain::events` and has no decoder of its own, so a clean sweep tests the decoder that the job uses.
  - A block that fails does not end the sweep. The command counts it and goes on.
  - The rate counts blocks, not requests.
  - 8 events still need a block: `AlphaRecycled`, `HotkeySwapped`, `ColdkeySwapped`, `NetworkDissolveCleanupCompleted`, `BasketStakedIn`, `BasketHoldingConverted`, `LiquidityRemoved`, and `LiquidityModified`. Sweep the specs of each again with a smaller `--every`. `NetworkDissolveCleanupCompleted` follows a `NetworkRemoved`, and `NetworkRegisteredAt` names the blocks where one subnet replaced another.
  - An event may be too rare to find. Then encode one by hand with the metadata of a spec that declares it, and name its test `synthetic`. A synthetic event proves the field names and types, and not what the chain puts in them.
- **Concepts.**
  - *The entry API.* `map.entry(key).or_insert(..)` looks the key up once and gives a place to write to. Trap: in JavaScript you write `map.get(k) ?? 0` and then `map.set`, which is two lookups, and the borrow checker rejects that shape when the first borrow is still alive. Source: [std docs, `BTreeMap`](https://doc.rust-lang.org/std/collections/struct.BTreeMap.html).
- **Check.** `cargo run --release -p bt-indexer -- chain events --from 4920350 --to 9490862 --every 5000` exits 0, and its last line starts with `blocks=1126 decode_errors=0`. Then run it from 9490863 to your head. `fixtures/specs.csv` ends at spec 498, so add the later specs to it first. `cargo test -p bt-chain --test events every_listed_event_has_a_fixture` passes. Write the blocks per second of your node in the pull request, because step 70 depends on it.

## Step 64. `feat(store): add the event tables and their batch inserts`

- **Goal.** The tables `block`, `staking_action`, `transfer`, `basket_flow`, and `position_event` of [the release 2 schema](../design/04-storage.md#release-2-schema), and one batch insert per table.
- **Files.** `crates/store/migrations/0023_additive_events.sql`, `crates/store/src/events.rs`, `crates/store/src/column.rs`, `crates/store/src/lib.rs`, `crates/store/tests/events.rs`, `crates/store/tests/migrations.rs`, `crates/store/tests/roles.rs`, `docs/design/04-storage.md`, `.sqlx/`.
- **Brief for the agent.** Take the DDL of "Facts" in the release 2 schema. Give the three hypertables a compression policy. The design does not set one yet, so propose the segment and order columns from the three indexes and write them into the design in the same commit. Add no retention policy. `insert_events(tx, batch)` writes the five tables with one `INSERT ... SELECT * FROM UNNEST(...) ON CONFLICT DO NOTHING` each, and skips a table that has no row in the batch.
- **Who writes what.** The agent writes the migration and the inserts. You review the mapping from the rows of `BlockEvents` to the columns. Review checks:
  - `tao` and `alpha` are `NULL` where the event does not carry them, never 0. The linking events carry TAO only.
  - The three liquidity events become `liquidity_changed`.
  - `stake_transferred` fills `dest_coldkey`, `stake_moved` fills `dest_hotkey`, and all three linking events fill `dest_netuid`.
  - `block.spec_version` is the spec that the block's state reports, and it references `runtime_version`, which holds every row of the table since [D44](../decisions.md#d44-learn-a-runtime-upgrade-from-the-head-and-keep-the-one-spec-table-in-the-database).
  - The column arrays of a batch have equal lengths, and a round-trip test writes a distinct value to every column.
  - The name starts with `additive`, because the migration only adds tables and types. A `serve` of release 1 then keeps running ([Which schema a binary runs on](../design/04-storage.md#which-schema-a-binary-runs-on)).
  - The migration revokes `SELECT` on the five tables from `PUBLIC`. Migration `0021` grants it on every new table, and it asks for the revoke when neither `serve` nor `status` reads the table. The first route that reads one grants it again. `crates/store/tests/roles.rs` lists the five with the tables that the reader is denied.
- **Concepts.**
  - *A PostgreSQL enum as a Rust enum.* `#[derive(sqlx::Type)]` with `type_name` maps the variants, and `query!` needs the type named in the cast, such as `$5::staking_kind[]`. Trap: `ALTER TYPE ... ADD VALUE` is not a normal column change. The new value cannot be used in the transaction that adds it. Source: [PostgreSQL docs, enumerated types](https://www.postgresql.org/docs/17/datatype-enum.html).
- **Check.** `cargo test -p bt-store --test events` passes `a_batch_reads_back_column_for_column` and `writing_a_batch_twice_leaves_the_same_rows`.

## Step 65. `feat(ingest): index events at every block`

- **Goal.** The sixth job runs on the runner with no change to the runner.
- **Files.** `crates/domain/src/schedule.rs`, `crates/ingest/src/jobs/events.rs`, `crates/ingest/src/jobs/mod.rs`, `crates/ingest/src/lib.rs`, `crates/ingest/tests/events.rs`, `crates/indexer/src/config/jobs.rs`, `crates/indexer/src/ingest/mod.rs`, `config/default.toml`, `deploy/compose.yaml`, `.env.example`, `deploy/grafana/dashboards/indexer.json`, and the tests that list the five jobs.
- **Shape.**

  ```rust
  pub struct EventsJob;
  impl EventsJob { pub const DEFAULT_START: Start = Start::Full; }
  impl Job for EventsJob {
      const NAME: &'static str = JobName::Events.as_str();
      type Rows = BlockEvents;
      const HISTORY_TABLES: &'static [&'static str] = &["staking_action", "transfer", "basket_flow"];
      // EveryBlock, Keeps::History
  }
  ```

- **Who writes what.** You write the job and its test. The agent adds `JobName::Events` everywhere the five jobs are listed. Review checks:
  - The job starts at 4,920,350 with no spec floor. That block decodes with spec 219's metadata.
  - The runner, the writer, and the supervisor do not change. If one has to, stop and say why.
  - `compose.yaml` passes `BT_JOBS__EVENTS__START`, so that a first start on a laptop can use `window:6h`.
  - `/readyz` counts the job like any other while it is enabled ([D70](../decisions.md#d70-derive-a-jobs-mode-and-use-one-rule-for-a-job-that-is-behind)). With a `full` start the API is therefore not ready until the backfill ends. Step 69 says how to run it beside a live API.
- **Concepts.**
  - *An array length as a checklist.* `ALL: [JobName; 6]` and `enabled() -> [(JobName, bool); 6]` do not compile until every list has the new job. Trap: the length is part of the type, so a `Vec` there would compile with the job left out. Source: [std docs, array](https://doc.rust-lang.org/std/primitive.array.html).
- **Check.** `cargo test -p bt-ingest --test events the_same_blocks_twice_give_identical_tables` passes. This is the first part of R2.1's check. Then, on a scratch database, start `ingest` with only `events` on and `BT_JOBS__EVENTS__START=window:6h`. `bt-indexer status` shows `events` as `live` once it has caught up.

## Step 66. `feat(ingest): check the events job for gaps`

- **Goal.** The hourly check covers both jobs that write a row at every block. For `events` it compares the `block` table with the range from the job's `start_block` to its checkpoint, as [Find gaps](../design/03-ingestion.md#find-gaps) describes.
- **Files.** `crates/store/src/prices.rs`, `crates/store/src/gaps.rs`, `crates/store/src/lib.rs`, `crates/ingest/src/gap.rs`, `crates/ingest/src/supervisor.rs`, `crates/ingest/tests/gap.rs`, `crates/indexer/src/ingest/mod.rs`, `docs/operations.md`.
- **Brief for the agent.** Move `price_gaps` to `gaps.rs` as `Store::gaps(job, after)`, and rename `PriceGaps` to `Gaps`. One function loads the checkpoint and works out the range, and each job has its own query. `block` has one row per block, so its query needs no `DISTINCT`. Keep one task, `Task::GapCheck`, which goes over the enabled jobs at each tick and keeps one `Scanned` per job.
- **Who writes what.** The agent writes it. Review checks:
  - Do not spawn one task per job under `Task::GapCheck`. The supervisor keeps its tasks in a `JoinMap`, where a second task under the same key cancels the first without an error.
  - Each job has its own `bt_gap_blocks{worker}` series, and `BlockGap` names the worker. The check of one job runs while the other is off.
  - The first check of `events` starts at `start_block`. The first check of `prices` starts at the oldest stored row, because the retention of a window start drops older ones. So it cannot see a hole at the start of a `full` history, and step 70 checks that block by hand.
  - The first check after a start looks at the whole history. On the M1 Pro above, the query of `prices` took 0.16 s over 72,000 blocks of compressed synthetic rows. In proportion, 4.57 million blocks take about 10 s, below the `statement_timeout` of 60 s. Measure it on the real table in step 70.
- **Concepts.** None new.
- **Check.** `cargo test -p bt-ingest --test gap` passes, with `a_deleted_block_row_is_a_gap_of_events` and `one_tick_checks_both_jobs`.

## Step 67. `feat(chain): compute every price before spec 391 from storage`

- **Goal.** `Chain::prices` has two sources, storage and `current_alpha_price_all`. Every block before spec 391 takes the chain's own fixed-point steps, for 5 calls a block where specs 290 to 390 made 133 ([D94](../decisions.md#d94-compute-every-price-before-spec-391-from-storage-in-the-chains-own-steps)).
- **Files.** `crates/domain/src/price.rs`, `crates/chain/src/jobs/prices.rs`, `crates/chain/src/decode.rs`, `crates/chain/src/items.rs`, `crates/chain/tests/decode.rs`, the `prices_*` fixtures of blocks before spec 391 and their snapshots, `docs/shape-changes.md`, `docs/design/02-chain-data.md`.
- **Shape.**

  ```rust
  pub enum PriceSource { Storage, AllSubnetsApi }
  /// What the chain computes a price from before spec 391.
  pub struct Pool { pub mechanism: u16, pub sqrt_price: Option<u128>, pub tao: Rao, pub alpha_in: Alpha }  // Some when the V3 swap is initialized
  /// The chain's price of one alpha in rao. `None` when it does not fit `u64`.
  pub fn storage_price(pool: &Pool) -> Option<Rao> { todo!() }
  ```

- **Who writes what.** You write `storage_price` and its tests. The agent changes the storage read, adds the three items to `READS`, records the fixtures again, and deletes `per_subnet_prices` and `PriceSource::PerSubnetApi`. Review checks:
  - Square the `U64F64` bits without overflow. Two `u128` factors need a 256-bit product, so split the bits into a high and a low half of 64 bits.
  - Shift first and multiply by 10^9 last, in the order of D94. One division at the end gives a result that can be 1 rao off.
  - The expected values for specs 290 to 390 come from `current_alpha_price`. Record them once with the old reader, before you delete it, and keep them in the test.
  - Block 5,947,549 has 17 subnets that are not initialized, and they take the reserve division. Every block before it takes that division for every subnet.
  - 16 of the 128 prices in the snapshot `prices_before_290` move by 1 rao, and none in `prices_233`. Any other change is a bug.
  - One list of `(pallet, entry)` pairs, filtered by `declares`, replaces the three fixed lists of `reserve_items`. `storage_key` takes the pallet, because two of the new items are in `Swap`. The job asks for the three new items only when the source is `Storage`.
  - The source still comes from the runtime API metadata. The stored `AlphaSqrtPrice` keys outlive spec 422 for a while, and reading them there gives a frozen price.
  - Run `metadata diff` again. The new rows of `docs/shape-changes.md` are those of the three items.
- **Concepts.** None new.
- **Check.** `cargo test -p bt-domain price::` passes `an_initialized_pool_matches_the_recorded_prices`, `an_uninitialized_pool_divides_its_reserves`, `another_mechanism_is_priced_at_one`, and `no_alpha_is_priced_at_zero`. Then `cargo run -p bt-indexer -- chain prices --block 5947549` prints 128 prices.

## Step 68. `feat(ingest): start prices at full history`

- **Goal.** `jobs.prices.start` can be `full`, and it is the default. The job keeps every row.
- **Files.** `crates/store/migrations/0024_keep_prices.sql`, `crates/store/tests/retention.rs`, `crates/ingest/src/jobs/prices.rs`, `crates/ingest/tests/retention.rs`, `crates/ingest/tests/start.rs`, `crates/indexer/src/config/tests/jobs.rs`, `crates/indexer/src/ingest/tests.rs`, `config/default.toml`, `docs/design/04-storage.md`.
- **Brief for the agent.** Remove the retention policy of `subnet_price` in a migration, and set the default start of `prices` to `full`. `crates/ingest/tests/retention.rs` tests the writer's chunk drop through `subnet_price`, so move that test to a table that keeps its policy.
- **Who writes what.** The agent writes it. You check the migration on a copy of your own database. Review checks:
  - The job needs no floor. At 4,920,350 spec 219 executes and declares no reserves, so the read gives no price and no error ([D6](../decisions.md#d6-decode-storage-and-events-with-the-executing-spec-and-runtime-apis-with-the-blocks-own-spec)). The first rows are those of 4,920,351.
  - An existing database refuses the new default, because its stored start is `window:2d`. The message names the two ways on, and step 69 covers both.
  - The compression policy stays. It compresses a chunk of the backfill while the job still writes to it, and that works. On TimescaleDB 2.31.0 a batch of 500 blocks into a compressed chunk took 0.89 s against 0.54 s into a plain one, and a replay of the batch changed nothing.
- **Concepts.** None new.
- **Check.** `cargo test -p bt-ingest --test start a_full_start_of_prices_begins_at_the_first_dtao_block` passes, and `cargo test -p bt-store --test retention` passes with `subnet_price_keeps_every_chunk`.

## Step 69. `docs(operations): move a running indexer to full history`

- **Goal.** An operator can take an indexer from release 1 to R2.1 without days of stale prices.
- **Files.** `docs/operations.md`, `README.md`, `.env.example`.
- **Brief for the agent.** Write the section "Move to full history". A job has one checkpoint and reads in order, so `checkpoint reset prices` with a `full` start stops live prices until the backfill reaches the head. The procedure runs the backfill in a second stack: another compose project, its own volumes and ports, and the same node. The first stack serves until `status` shows every job of the second as `live`, and then the proxy moves over. Add the short way for a database that may be without prices: `checkpoint reset`. Say how to start a new laptop stack with `window:6h` for `prices` and `events`.
- **Who writes what.** The agent writes the text. You run it once on a scratch copy. Review checks:
  - The two stacks share the node's quota. The section says to lower `chain.rpc_max_per_second` in the second one.
  - No command touches the volumes of the first stack.
  - The disk need is stated from a measurement, not from the design's estimate.
- **Concepts.** None new.
- **Check.** `scripts/check-runbook.sh` exits 0. Then follow the section with `BT_JOBS__PRICES__START` and `BT_JOBS__EVENTS__START` set to `window:6h` in the second stack. `curl -si localhost:$PORT/readyz | head -1` prints `HTTP/1.1 200 OK` there, and the first stack answered throughout.

## Step 70. `docs(readme): record the release 2 backfill`

- **Goal.** Close R2.1 with its measured backfill.
- **Files.** `README.md`, `docs/design/03-ingestion.md`, `docs/design/04-storage.md`, `docs/design/10-roadmap.md`.
- **Who writes what.** You run the backfill and write the numbers. The agent checks each number against the log. Review checks:
  - Run four slices on a scratch database first, from 4,920,350, 5,947,548, 7,300,000, and 8,486,000. A slice starts with `jobs.<name>.start` at `block:<n>`. No setting ends it, so stop `ingest` after about 10,000 blocks, and run `checkpoint reset` for both jobs before the next one.
  - The slices give the rate, the bytes per block of each table, and the projected time and disk. Decide on the whole run from those.
  - The record names the machine, the node, the time, the blocks per second of each job, the calls, the retries, and what limited the rate.
  - The sizes of the tables replace the estimates in [Size the database](../design/04-storage.md#size-the-database).
  - A decode error is a bug to fix and not a block to skip. Add its fixture, and go on from the checkpoint.
- **Concepts.** None new.
- **Check (R2.1).** On a database with `events` and `prices` at `full`:
  1. `cargo run --release -p bt-indexer -- status` shows both jobs as `live`, and the log of the backfill has no decode error.
  2. `curl -s localhost:9100/metrics | grep bt_gap_blocks` prints 0 for both workers.
  3. `SELECT count(*), min(number) FROM block` gives the checkpoint minus 4,920,349 rows, from 4,920,350.
  4. `SELECT min(block_number) FROM subnet_price` gives 4,920,351.
  5. `SELECT count(*) FROM block b JOIN block p ON p.number = b.number - 1 WHERE b.parent_hash <> p.hash` gives 0, so every block was read from one chain.
  6. `max_over_time(bt_lag_blocks{worker="events"}[1h])` in Prometheus is below 5 after one hour at the head.

## Stop here

- **Demo.** Pick a coldkey on an explorer, and list its stakes, moves, and transfers since February 2025 from `staking_action` and `transfer`.
- **Explain without notes.**
  - Why does block 4,920,350 decode with spec 219's metadata, while its state reports 233?
  - Why do `StakeAdded` and `StakeRemoved` need two structs, while `ColdkeySwapped` needs one?
  - Why does counting `stake_moved` together with its two legs count the stake twice?
  - Why is the price of specs 290 to 390 equal to the runtime API's to the rao, and which change of order would break that?
  - Why does one event that we do not index stop the job when it does not decode?
- **Roadmap.** Closes R2.1. R2.2 starts with the position folder, which reads `staking_action` and `position_event` in block order.
