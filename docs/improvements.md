# Improvements

This document lists the defects, risks, and design gaps found in an audit of the repository at commit `8820052`. It covers the node client, the ingestion pipeline, the database schema, the HTTP API, the binary, and the build and deployment files.

The audit assumes one change of goal. The API no longer has to reproduce the answers of the reference squid, and tao-data-api is no longer the only client. Many findings exist because a choice that was right under that goal is now only a cost.

## How to read a finding

Each finding has a severity, a kind, and an evidence label.

| Severity | Meaning |
|---|---|
| P0 | The system serves wrong data, loses data, or has a security hole. |
| P1 | A likely bug, or a serious problem for performance or operation. |
| P2 | A design or best-practice gap with a real cost. |
| P3 | Polish. |

| Evidence | Meaning |
|---|---|
| Measured | A command against the running system showed it. |
| Read | It follows from the cited lines. |
| Judgment | A best-practice opinion. The finding says which practice. |

"Not observed" after a label means that the defect follows from the code and that the run did not show it happen.

Effort is S (under a day), M (days), or L (a week or more).

## Where the evidence comes from

The measurements come from one real run. `bt-indexer ingest` and `bt-indexer serve` ran for 12 hours from block 9,699,389 against a public archive node, with PostgreSQL 17.11 and TimescaleDB 2.31.0. The run followed the head only and did no backfill.

Two limits follow from that run:

- The database held 12 hours of rows, not 31 days. A number for the full window is a projection, and the finding says so.
- No load test ran. Latency under load comes from the README's load test of 2026-12.

## Summary

| Area | P0 | P1 | P2 | P3 |
|---|---|---|---|---|
| A. Values the API serves | 0 | 4 | 4 | 3 |
| B. Node client | 0 | 3 | 7 | 1 |
| C. Ingestion pipeline | 0 | 1 | 4 | 3 |
| S. Storage and SQL | 0 | 1 | 6 | 3 |
| E. HTTP API | 0 | 1 | 8 | 3 |
| F. Observability and operation | 0 | 2 | 6 | 1 |
| G. Rust structure | 0 | 0 | 3 | 2 |
| H. Build, CI, deployment, tests | 0 | 0 | 4 | 2 |
| I. Documentation | 0 | 0 | 1 | 2 |
| Total | 0 | 12 | 43 | 20 |

The audit found no P0. The 12 P1 findings are A1, A2, A3, A11, B1, B2, B4, C1, S1, E1, F1, and F2.

Finding IDs use `S` for storage, so that they do not collide with the decision IDs `D1` to `D37` in `docs/decisions.md`. In this document, `D` followed by a number always names a decision.

## Suggested order

1. **Record the new goal and delete the compatibility code** (G1, I1). The golden tests and the Zod schemas fail when a response shape improves, so they block most of section E.
2. **Fix the values that mislead** (A1, A2, A3, A11). A1 comes before C1 and E2, because the 503 from `/readyz` is today the only signal of a short history.
3. **Keep the process alive on a bad node** (B1, B2, B3, B4), and make its failures visible (F2, F3).
4. **Give the operator the missing controls** (C1, E2, F1).
5. **Remove the per-request aggregation** (S1), then fix admission and list sizes (E1, E3, E4).
6. **Redesign the routes as one `/v1` API** (E5 to E9, A5, A6).

## A. Values the API serves

### A1. `thirty_day_apy` is annualized from whatever history the database holds

**Status.** Done. A yield is annualized over the span the indexer covers, which starts at the latest of the anchor minus 30 days, the new `checkpoint.start_block_ts`, and the subnet's registration when it is after the job's start. A span under 7 days gives `null`, and the root APR follows the same rule. Both stake routes serve one `yield` object with `kind`, `net`, `gross`, `window_seconds`, and `points` in place of `thirty_day_apy` and `thirty_day_apy_gross`. [D40](decisions.md#d40-annualize-a-yield-over-the-span-the-indexer-covers) records the rule and how an old checkpoint row gets its start time.

**P1, bug, measured.** After 12.3 hours of data, `GET /subnets/1/validators` served `"thirty_day_apy": 0.7158577133338817` for its first row. `/readyz` answered 503 at the same moment with `epochs: starts 3691 blocks before the head, needs 223200`. Nothing in the body says the window is short.

The cause is the meaning of `first`. `window_secs` annualizes from "the subnet's earliest epoch" so that a new subnet is not diluted (`crates/domain/src/apy.rs:160-171`). The query supplies `min(e.ts)` over our own `epoch_dividend` rows (`crates/store/src/queries/stake.rs:134-135`). That value is the earliest epoch we stored, so the code cannot tell a subnet that is new from a database that is young. The only guard is `MIN_POINTS = 10` (`apy.rs:13`), and a subnet with a tempo of 360 blocks reaches 10 epochs in 12 hours. The root APR has the same flaw, because its span runs from the first stored snapshot to the last (`stake.rs:285`).

How often this happens depends on the start:

- A default deployment starts `epochs` 32 days back. Its window is short only while the backfill runs, which took about 8 hours in the README's run, and `/readyz` is 503 for that time.
- A head-only or short-history start serves such values for 30 days. The real run was one, and C1 proposes to support that start.

For a subnet that really is new, the value is the intended one. A golden test pins 12 hourly epochs of 0.1% at an APY of 6383.4 (`crates/api/tests/compat/stake.rs:48-50`). One bias remains in that case. The window starts at the time of the first epoch and still counts that epoch's dividend, so the rate is overstated, by up to about 11% at 10 epochs. One reviewer derived that figure from the code, and it is not measured.

**Fix.** Make coverage an input of the domain function.

- Store the chain time of each job's `start_block` in `checkpoint`, which holds only the block today, and pass that time into `EpochWindow` and `RootWindow`.
- Take a subnet's age from its registration on the chain, not from `min(ts)` (see A11).
- Return `null` when the covered span is shorter than a minimum, for example 7 days, and keep the `MIN_POINTS` guard per hotkey.
- Return the window that was used, for example `window_seconds` and `earning_epochs`, next to the value.

Do A1 before C1 and E2. Today the 503 from `/readyz` is the only signal that the values come from a short history.

**Effort.** M.

### A2. `price_change_1_day` and `tao_volume_24_hr` are `"0"` when there is no day-old row

**Status.** Done. `/pools` serves `price_change_1d`, a JSON number ratio, `volume_1d_rao`, and `day_ago_block` in place of the two fields. All three are `null` with no day-old row. The price change is also `null` for a day-old price of 0. The volume is also `null` when the lifetime counter went down, and the handler then logs a warning with the netuid and both values.

**P1, bug, measured.** All 136 pools reported `"price_change_1_day": "0"` and `"tao_volume_24_hr": "0"` 12 hours into the run, when no row was a day old. `price_change_1_day` returns `"0"` when there is no old price (`crates/domain/src/format.rs:35-38`). `tao_volume_24_hr` returns 0 when there is no old volume, and also when the lifetime counter went down (`format.rs:54-56`).

A client cannot tell a flat market from a missing measurement. The same happens for a subnet younger than 24 hours and for any gap in the 24-to-26-hour lookup window.

**Fix.** Serve `null` when there is no day-old row. Serve `null` and log a warning when the counter decreased. Serve the change as a JSON number ratio, and add the block of the comparison row.

**Effort.** S.

### A3. A second or stale ingest process can overwrite a newer snapshot

**Status.** Done. `bt-indexer ingest` takes a session advisory lock on a connection of its own and exits with a clear error when another session holds it. Every commit first locks the job's checkpoint row `FOR UPDATE`. It fails with `StoreError::StaleCommit` when the row is above the batch's last block, and it writes nothing and succeeds when the row is at that block. [D41](decisions.md#d41-allow-one-ingest-process-per-database-and-fail-a-commit-that-is-behind-its-checkpoint) records both guards.

**P1, bug, read.** Nothing stops two `ingest` processes from running the same job. No code takes an advisory lock (`grep -rn advisory crates` finds only a comment about the migrator).

The checkpoint cannot move back, because its update has `WHERE worker = $1 AND last_block < $2` (`crates/store/src/checkpoint.rs:36-49`). The update's row count is ignored, so a stale commit that matches 0 rows still succeeds. The rows of that commit are written first. `replace_validators` runs `DELETE FROM validator_subnet` and `DELETE FROM validator` with no check against the stored `snapshot_block` (`crates/store/src/validators.rs:36-41`), and `sync_identities` has no block condition either.

With two writers, the one that is behind replaces the validator set with an older one, while the checkpoint stays at the newer block. `/validators` then serves old stake under a checkpoint that says it is current. A rolling deploy, a second `docker compose up`, or a manual `ingest` creates two writers. The append tables are safe, because their inserts use `ON CONFLICT DO NOTHING`.

**Fix.**

- At start, take `pg_try_advisory_lock` on a dedicated connection held for the life of the process, and exit with a clear message when the lock is held.
- As a second guard, read the checkpoint row `FOR UPDATE` at the start of a commit, and fail when its `last_block` is above the last block of the batch.

Do not require the update to change one row. A commit that is retried after a lost reply changes none, and that case must still succeed (`crates/ingest/src/writer.rs:214-221`).

**Effort.** S.

### A4. A paged storage read ends on the first short page

**Status.** Done. `read_all_pages` ends only on a page with no key, so each read of a whole map sends one more `state_getKeysPaged`. A page that does not start after the last key of the page before is an error, where it would repeat without end. `FixtureSource::with_page_cap` caps a page, and a test reads the 400 recorded `Delegates` through pages of 7. On the recorded blocks the change costs `prices` and `identities` 1 more call, `epochs` 1 at every block and 1 for each subnet epoch, and `validators` 5. [D63](decisions.md#d63-end-a-paged-read-only-on-a-page-with-no-key) records the rule and the cost.

**P2, bug, read, not observed.** `crates/chain/src/paging.rs:35-47` treats a page with fewer keys than the page size as the last page. Substrate returns full pages until the map ends. A provider or proxy that caps `state_getKeysPaged` below 1,000 would make the first page look like the end, and the validator snapshot or the dividends would lose entries with no error. The audit has no evidence that any endpoint in use does this.

**Fix.** End a paged read only on an empty page. Add a fixture mode that caps the page size, so a test covers it.

**Effort.** S.

### A5. A stake row means different things at netuid 0, and one field holds both an APY and an APR

**Status.** Done. Every amount is a string of digits whose name ends in `_rao` or `_alpha_raw`. A stake row serves `stake_alpha_raw` and `stake_value_rao`, its value at the subnet's pool price, which is the stake itself at netuid 0 and `null` for a subnet with no price. The stakes of a hotkey are ordered by that value. `/v1/subnets` serves `price_rao`, `tao_reserve_rao`, `alpha_reserve_alpha_raw`, `alpha_out_alpha_raw`, and a whole `market_cap_rao`, and `/v1/validators` serves `weighted_stake_rao` and `nominators`. The APY and the APR were already apart, in the yield object of A1, whose `kind` names which one a row holds. The stake routes now also read `prices`. [D53](decisions.md#d53-end-every-amounts-name-in-its-unit-and-give-a-stake-its-value-at-the-pool-price) records the names and the choice of price.

**P2, design, read.** `stake` is raw alpha on a subnet and rao of TAO at netuid 0. `GET /validators/{hotkey}/subnets` returns both in one array, sorted by the raw number (`docs/design/05-api.md:146` records the order as copied). `thirty_day_apy` is a compounded APY on a subnet and a simple APR at netuid 0 (`crates/api/src/compat/yields.rs:66-72`). In `/pools`, `market_cap` is in rao with 9 fraction digits, and no field name carries its unit.

**Fix.** Follow the conventions that `05-api.md:399-401` already sets for the native API. Put the unit in the field name, send a stake as both `stake_alpha_raw` and `stake_value_rao`, order by value, and serve `apy` and `root_apr` as separate fields.

**Effort.** M.

### A6. No response says which block or time its data is from

**Status.** Done. Every list is `{"data": [...], "as_of": {...}, "next_cursor": null}`. `as_of.sources` names each job the answer reads, with the last block it committed and the chain time of that block, and `as_of.block` and `as_of.time` are those of the oldest source. A job that has committed nothing is `null` there. The sources are the jobs that give the `ETag` its version, and a stake route now names only the jobs it reads: `validators` and `epochs` on a subnet, `validators` and `baskets` at netuid 0. `as_of` is read before the rows, so a commit between the two reads leaves rows one commit newer than `as_of` in that answer, never older. [D52](decisions.md#d52-put-every-list-in-one-envelope-and-say-in-as_of-where-each-job-stood) records the rule. The envelope of a single item comes with the routes of E3.

**P2, design, read.** The `/pools` handler reads `tip_block` and `tip_ts` and drops both (`crates/api/src/compat/pools.rs:67-71`). The `validator` table has `snapshot_block`, and the query does not select it. The stake routes combine three sources (validators, epochs, baskets) at three different blocks without saying so.

A client cannot detect a stopped ingest or line up two routes. `05-api.md:402` already states the rule: "Every response says how fresh it is."

**Fix.** Use one envelope for every list: `{"data": [...], "as_of": {"block": ..., "time": ...}, "next_cursor": ...}`. On the stake routes, report the block of each source.

**Effort.** M.

### A7. Retention runs on the wall clock, and the API windows are anchored on the checkpoint

**Status.** Done. Migration `0022` takes the four retention policies off their schedule and keeps their age. After each commit, the writer of `prices`, `epochs`, and `baskets` drops the chunks that the age leaves behind the chain time of the commit, with `drop_chunks` and that explicit bound. A stopped `ingest` now keeps every row of the windows `serve` goes on serving, so `window_seconds` and `points` stay true. C4 had covered the restart only. The compression policies still run on the wall clock, which changes how a row is stored and not whether it is kept. [D77](decisions.md#d77-drop-old-chunks-by-the-chain-time-of-each-jobs-commits) records the rule.

**P2, design, read.** `add_retention_policy(..., INTERVAL '33 days')` counts from `now()` (`crates/store/migrations/0004_epoch_dividend.sql:12`, `0005_basket_snapshot.sql:11`). The API window counts from the checkpoint's chain time (`crates/store/src/queries/stake.rs:59-66`). If `epochs` or `baskets` falls more than about 3 days behind, retention drops rows that are still inside the job's 30-day window, and the APY is computed over fewer epochs with no error. Only `subnet_price` has its retention checked against its history at start (`crates/indexer/src/main.rs:212-219`).

**Fix.** Drop chunks relative to the slowest checkpoint, from a custom job or from ingest. Reporting the covered window (A1) makes the loss visible and does not prevent it.

**Effort.** S.

### A8. A key that the node leaves out of a storage answer decodes as the metadata default

**Status.** Done. `SubxtSource::storage` compares the keys of a `state_queryStorageAt` answer with the keys of the request. An answer that leaves a key out, or holds a key that was not asked for, is the new `ChainError::StorageKeysMismatch`, which retries within `chain.rpc_retry_for`. A value is looked up without being removed, so a key asked for twice gets its value both times. Three tests against the JSON-RPC test server show each case. [D64](decisions.md#d64-fail-a-storage-answer-whose-keys-are-not-the-keys-asked-for-and-retry-it) says why the error retries.

**P3, bug, read.** `crates/chain/src/source.rs:373-385` treats a key that is missing from a `state_queryStorageAt` answer like a key with no value. The decoder then substitutes the metadata default, which for `Delegates` is a take of 11,796. A key requested twice gets no value the second time, because the lookup removes the first answer. Substrate answers every key, so this is a trap and not an observed defect.

**Fix.** Fail when the answer's key set differs from the request's. Look values up without removing them.

**Effort.** S.

### A9. An item that the metadata does not declare looks like an empty set

**Status.** Done. `identities`, `baskets`, and `epochs` return the new `Declared::Absent` for an item that the metadata does not declare, and `Declared::Present` with the entries otherwise. `sync_identities` and the other writers skip an `Absent` read, so a block whose spec does not declare `SubnetIdentitiesV3` deletes no identity. Every keyed read looks a value up by its storage key in `StoragePage::by_key`, and a test that answers in reverse order decodes the same rows.

**P3, design, read.** The `identities`, `baskets`, and `epochs` reads return an empty list when the metadata does not declare the storage item (`crates/chain/src/jobs/identities.rs:55-63`, `baskets.rs:53-59`, `epochs.rs:28-32`). The `identities` writer replaces its table with the set it receives, so "undeclared" can become deletions. The same jobs pair values with keys by position across two functions.

**Fix.** Return an `Absent` variant for an undeclared item, and have the writer skip it. Return storage values as a map keyed by storage key.

**Effort.** S.

### A10. `chain_head` can move backwards

**Status.** Done. `upsert_chain_head` updates the row only when the new block is at or above the stored one, and returns whether it wrote. The head tracker logs a warning and leaves `bt_chain_finalized_block` as it is when the node reports an older head. A store test and a head tracker test that restarts against a node 100 blocks behind the stored head show that the row stays.

**P3, bug, read.** `upsert_chain_head` overwrites the row with no guard (`crates/store/src/progress.rs:11-19`). After a restart against a node that lags, the stored head goes back, and lag figures computed from it shrink.

**Fix.** Add `WHERE chain_head.finalized_block <= EXCLUDED.finalized_block`, and log a warning when the node reports an older head.

**Effort.** S.

### A11. A reused netuid inherits the previous subnet's rows

**Status.** Done. The `epochs` job reads `NetworkRegisteredAt` in the request it already sends and keeps each netuid's newest registration in the new `subnet` table. The epoch sums, the epoch spans, and the day-ago row of `/pools` keep only rows at or after `subnet.registered_block`, and a netuid with no `subnet` row gets no value. The recorded fixtures show the reuse: 11 of 128 netuids changed their registration block in about 87 days. The bound on `/pools` is as fresh as the `epochs` checkpoint, which [D39](decisions.md#d39-record-each-netuids-registration-and-bound-every-read-by-it) records.

**P1, bug, read, not observed.** `docs/design/02-chain-data.md:391` says a new subnet takes the lowest free netuid, "so a netuid is reused after cleanup". Every API read is keyed by `netuid` alone. The epoch sums and the "first epoch" read every row of the netuid in the window (`crates/store/src/queries/stake.rs:134-135`, `190`). The day-old price row is the newest row of the netuid that is 24 to 26 hours old (`crates/store/src/queries/pools.rs:100-104`).

After a netuid is registered again, the new subnet's APY mixes in the old subnet's epochs for up to 30 days, and its first price change and volume compare against the old subnet's last rows. Two reviewers found this independently. The 12-hour run had no reused netuid.

**Fix.** Record each subnet's registration block. The planned `subnet` table is already keyed by `(netuid, registered_block)`. Bound every read of a netuid by that block.

**Effort.** M.

## B. Node client

### B1. A transient node error stops the whole process

**Status.** Done. `classify` reads a JSON-RPC error by its code and its message. `-32603` and `-32000` are the new `ChainError::ServerError`, which retries. An unknown-block answer, or a `null` hash, header, or `:code` hash, retries as `BlockNotFound` when the block is at or below a finalized head the source has read, and stops as `BlockPastHead` otherwise. A `null` header for the finalized hash retries as `HeadNotFound`. `State already discarded` is `ChainError::StatePruned { method, block }`, which stops the process with a message that asks for an archive node in `chain.urls`. D22 is revised.

**P1, bug, read.** Only two JSON-RPC codes have a retry arm. Every other node error becomes `ChainError::Unknown` (`crates/chain/src/source.rs:461-485`), and `Unknown` has the disposition `StopProcess` (`crates/chain/src/error.rs:67`), so the first such answer ends the run with no retry (`crates/chain/src/retry.rs:56`).

Two real starts on 2026-12-11 died this way. Their output was read in the terminal and not kept:

- A lagging public archive node answered one call with `Internal error (-32603)`.
- A pruned node answered `UnknownBlock: State already discarded (4003)`.

A null header for a finalized hash (`source.rs:279-282`) and a null `:code` hash (`source.rs:409`) take the same path. A load-balanced endpoint can produce both. D22 records the stop as deliberate, on the assumption of one healthy keyed node.

**Fix.** Classify by code and message.

- Retry `-32603`, `-32000`, and "unknown block" for a block at or below a head already seen.
- Turn `State already discarded` into `ChainError::StatePruned { method, block }` with a message that says to use an archive node.
- Keep `Unknown` for errors that are truly unknown, and revise D22.

**Effort.** S.

### B2. Following the head needs archive state

**Status.** Done. The head tracker compares the state spec that the head read returns with the spec table, and makes no further request when they agree. When they differ, `Chain::upgrades_to` searches only between the last head stored in `chain_head` and the new one, so a restart searches only the blocks it missed. `runtime_version` is the one spec table: every row found is stored with no metadata, `fixtures/specs.csv` only fills an empty table or completes the rows below an older one, and a spec's metadata is fetched and stored when a read first decodes with it, at the block of that read. No job learns specs at its start any more. Three cases still need an archive node, and each stops with the `StatePruned` message: a backfill, a restart across an upgrade, and a first start after an upgrade that the seed file lacks. `serve` still takes the `baskets` floor from the seed file. [D44](decisions.md#d44-learn-a-runtime-upgrade-from-the-head-and-keep-the-one-spec-table-in-the-database) records the design.

**P1, design, measured.** Each new head calls `learn_specs` over that one block (`crates/ingest/src/head.rs:50`). `next_upgrade` then hashes `:code` at the head and at the last known upgrade block (`crates/chain/src/upgrades.rs:84-87`). In the 12-hour run, the head tracker made 7,425 `state_getStorageHash` calls for 3,684 new heads. One of the two calls per head read block 9,695,241, which was 7,837 blocks behind the head by the end. The value never changes.

At startup the search begins at the last row of `fixtures/specs.csv`, which is spec 498 at block 9,638,795. The chain was at spec 502, so the first start read state about 60,000 blocks back. A node that keeps only recent state cannot serve either read, which is why the pruned node failed.

The spec table also has two sources. `VersionTable::seed` compiles `fixtures/specs.csv` into the binary (`crates/chain/src/versions.rs:41-43`), and `load_specs` merges it with the `runtime_version` rows (`crates/ingest/src/head.rs:66-75`). The seed ages with the binary, so each older binary searches further back.

**Fix.**

- Detect an upgrade from the head. `finalized_head` already reads the head's spec. Compare it with the table, and search only between the previous head and the new one.
- Make the database the one spec table. Store every `(spec_version, first_block)` row found, and fetch the metadata of a spec only when a decode needs it.
- Fetch the metadata of a new spec at the head. Today it is fetched at the spec's first block (`crates/chain/src/upgrades.rs:59-61`).
- Store the last head whose spec was checked, so that a restart searches only the blocks it missed.
- Keep the spec rows that `basket_floor` reads.

A run that only follows the head then needs no state older than the previous poll. A restart across an upgrade still needs state for the blocks it missed.

**Effort.** M.

### B3. `chain.urls` accepts several URLs, and the second is never used

**Status.** Done. A `chain.urls` with two or more URLs fails at config load. The message names the key, gives the count, says that failover between nodes does not exist yet, and prints no URL. One URL loads as a bare string or as a list of one. `.env.example`, `config/default.toml`, D22, D30, and the two design documents say one URL. Failover itself is not built.

**P2, operability, read.** `crates/indexer/src/node.rs:14` always connects to index 0. `connect` takes the index and reads only that URL (`crates/chain/src/source.rs:158-166`). The config accepts and tests a list, and `.env.example` says "One URL, or several separated by commas". An operator who sets two URLs gets no failover and no warning.

D22 records the limit as one of the reconnecting client, so the code does what its decision says. The defect is that the config and `.env.example` promise more.

**Fix.** Reject a list longer than one at config load, or add failover. A source with one client per URL can retry a failed call on the next URL and log the switch at WARN with the URL's index. Failover is safe only for a block that the second node has finalized, because a block's hash is looked up by number (B11).

**Effort.** M.

### B4. One failed head poll, or any retry that runs out, ends every job

**Status.** Done. A retry is bounded by time without a success: `chain.rpc_retry_for` (10 minutes) for a node call and the new `ingest.commit_retry_for` (2 minutes) for a commit, with a backoff cap of 60 s. `chain.rpc_max_retries` is removed, and a config that sets it fails at load. Each wait after the first logs a warning, and `bt_job_retrying{worker}` is 1 during a wait. The head tracker polls again after a poll that failed with a retryable error, and stops the run only on another class of error or after `chain.rpc_retry_for` with no poll that succeeded. `StopJob` still stops the process. [D42](decisions.md#d42-bound-a-retry-by-time-without-a-success-and-poll-the-head-again-after-a-failed-poll) records the change.

**P1, bug, read.** `track_head` returns any `poll_head` error (`crates/ingest/src/head.rs:27-33`), and the supervisor then cancels every task. A poll is idempotent, and the next one comes 3 seconds later. The retry policy gives up after 8 attempts. Errors that return at once use them up in under 30 seconds of backoff. A call that times out takes up to 8 times 90 seconds.

The same policy covers database commits. The writer receives the node's retry policy (`crates/indexer/src/main.rs:225`, `crates/ingest/src/writer.rs:221`), so `chain.rpc_max_retries` also decides how long a PostgreSQL restart may take.

`docs/design/06-error-handling.md:118-120` stops the whole process for an error that should stop one job, because "Every release 1 job feeds a compatibility route". That reason is gone, and `/readyz`, `bt_lag_blocks`, and commit age already signal stale data.

**Fix.** Bound retries of the `Retry` class by time without a success, not by a count of attempts. Make that time a setting, cap the backoff at about 60 seconds, log a warning at each backoff, and export a `bt_job_retrying` gauge. Do not retry without any limit: once B1 widens the `Retry` class, a node error that repeats on every attempt would loop forever. Keep the process stop for decode errors, constraint errors, and bugs. Give the writer its own commit retry policy.

**Effort.** M.

### B5. The rate cap counts calls, and one call can send up to 4 requests

**Status.** Done. Each node request of `SubxtSource` takes its own permit and rate token, runs under its own `chain.rpc_timeout`, and is counted in `bt_rpc_requests_total` and `Chain::calls` under its own method. The source reaches the gate of the `Chain` call through a task-local value, so `BlockSource` keeps its methods. Three `block_ref` calls without a spec table send 14 requests. Under a cap of 20 a second they took about 100 ms before, because the cap counted 3 calls, and take at least 650 ms now. [D65](decisions.md#d65-gate-each-node-request-not-each-call) records the change. D19 and D23 point to it.

**P2, bug, read.** One permit and one token wrap one `BlockSource` method (`crates/chain/src/lib.rs:124-134`). `finalized_head` sends 4 requests, `code_hash` and `spec` send 2, and a paged read sends 2 per page. `rpc_max_per_second = 120` was chosen as 60% of a provider limit of 200 requests a second (D23), so the real rate can pass that limit. The metric label names only the first request of a call, so `bt_rpc_requests_total` undercounts. D19 and D23 still say a head poll is 2 requests.

**Fix.** Take the permit and the token per raw request, and label the metric with the raw method.

**Effort.** S.

### B6. The client sends several times the requests it needs per block

**Status.** Done. `SubxtSource` keeps the hash, header, and specs of the last finalized head, so a poll that finds the same hash sends 1 request instead of 4. `Chain` reads the netuid set of a block once for all its workers, so the second job at a block reads no `NetworksAdded`: on the recorded `prices_head` block it makes 2 calls instead of 4. The hash and the time of a block already cost a job no request (B11 and the keyed read). A new head with `prices` and `epochs` went from about 26 requests to about 14, counted from the tests and the request counts of each call. [D66](decisions.md#d66-ask-for-the-heads-header-only-when-its-hash-changed-and-read-a-blocks-netuid-set-once) records the rules. The design document no longer says that the set is read every 100 blocks.

**P2, performance, measured.** Three sources of waste showed in the 12-hour run:

- `finalized_head` costs 4 requests before the code compares the head with the published one (`crates/ingest/src/head.rs:45-49`). 14,713 polls found 3,684 new heads, so 75% of polls did all 4 for nothing.
- `prices` and `epochs` each page through `NetworksAdded` on every block (`crates/chain/src/jobs/prices.rs:133-139`, `epochs.rs:28-32`). `docs/design/02-chain-data.md:88` says the set is refreshed every 100 blocks.
- Each job reads the block hash and the timestamp of the same block again.

The total is about 18 requests per new block plus 12 for idle polls, where about 5 would do.

**Fix.** Poll `chain_getFinalizedHead` alone, and read the header only when the hash changed. Read one shared block context per block (hash, specs, timestamp, cached netuid set) and hand it to every per-block job.

**Effort.** M.

### B7. The validator snapshot reads about 140 pages in sequence

**Status.** Partly done. The snapshot reads its maps at once, and each paged read lists the next page of keys while it fetches the values of the page before, all at the block's one hash and under the permits and the rate cap. On the recorded block in pages of 1 key, with every call taking 100 ms, the snapshot takes 11 round trips where it took 61, and the requests do not change in number. The runtime API `get_delegates` and `archive_v1_storage` were not evaluated, because both need a node and this run calls none. [D67](decisions.md#d67-list-the-next-page-while-the-values-of-the-last-come-and-read-the-validator-maps-at-once) records the change.

**P2, performance, measured.** One snapshot logged `"calls":157,"secs":"42.9"`. The job reads four whole maps one after another (`crates/chain/src/jobs/validators.rs:68-108`). The count of nominators comes from the full `StakingHotkeys` map because that reproduces the squid's figure (`crates/domain/src/validators.rs:16`, `45`, `130`).

The metadata in `fixtures/metadata/490.scale` declares `DelegateInfoRuntimeApi.get_delegates`. Whether that call returns everything the snapshot needs is not checked.

**Fix.** Read the four maps concurrently, since they are independent at one block hash. Evaluate the runtime API as the source. The newer `archive_v1_storage` method returns keys and values in one call, where the legacy methods need two round trips per page.

**Effort.** M.

### B8. Nothing checks the shape of a runtime that the indexer learns while running

**Status.** Done. When `ingest` stores the metadata that a read fetched, it compares it with the stored metadata of the highest spec below it, for every item of `READS` and `EVENTS`. Each item that changed logs a warning with both specs and the change, and adds 1 to the new `bt_runtime_shape_changes_total`. A test stores spec 459, lets a read fetch spec 490, and sees the counter at the one change between them, the basket API's output. The jobs go on decoding, and `metadata diff` still walks the seed specs only.

**P2, operability, read.** `metadata diff` walks only the seed specs (`crates/indexer/src/metadata.rs:21`). Specs 499 to 502, which the live run decodes with, have never been compared. A field that keeps its name and changes its unit still decodes, and passes into stored data.

**Fix.** When `learn_specs` stores a new runtime, compare its metadata with the previous one for the items the jobs read. Log each change at WARN and export a counter.

**Effort.** S.

### B9. The node client has no test against a JSON-RPC server

**Status.** Done. `crates/chain/tests/jsonrpc/mod.rs` is a JSON-RPC server over WebSocket that answers each method from a script with a result, an error, `null`, or a closed socket, and keeps every request. `crates/chain/tests/node.rs` drives `SubxtSource` through `connect` against it and asserts the `ChainError` variant, its disposition, and the raw requests of each call. `FixtureSource` fails a `storage` or `runtime_api` read whose hash is not the one it serves for the block's number. The error messages are written by hand after the answers that B1 quotes, because no answer of a real node was kept.

**P2, testing, read.** The classification tests build `subxt::Error` values by hand. No test replays the node answers that failed in the real runs. `FixtureSource` looks a fixture up by block number only (`crates/chain/src/fixture/source.rs:209-213`), so a read that sent the wrong hash would pass.

**Fix.** Add a small JSON-RPC test server that replays recorded answers and errors. Assert the error variant, the disposition, and the number of raw requests per call. Make `FixtureSource` check the hash.

**Effort.** M.

### B10. Every stored runtime's metadata is decoded at start and never evicted

**Status.** Done. A start decodes no metadata. `Runtimes` decodes a spec when a read first needs it, from `runtime_version` through the new `MetadataStore` or else from the node, and keeps at most 4 decoded, dropping the one used least recently. A test with a capacity of 2 reads 5 blocks of 3 stored specs and counts 4 decodes and 2 specs held. The event decoder's `Subtensor` reads the one `Arc<RwLock<VersionTable>>`, and a test shows that a spec added later decodes the blocks it executed. [D68](decisions.md#d68-decode-a-runtime-when-a-read-needs-it-and-keep-at-most-four) records the change.

**P3, performance, read.** `crates/chain/src/runtimes.rs:30-47` decodes every `runtime_version` row into a cache with no eviction. Four rows exist today. Release 2 plans about 115 specs.

A related trap waits for release 2. The event decoder copies the spec table when it is built (`crates/chain/src/config.rs:23-27`), so it would decode blocks after a later upgrade with the old metadata.

**Fix.** Decode on a cache miss and cap the cache. Share the one `Arc<RwLock<VersionTable>>` with the event decoder.

**Effort.** S.

### B11. A block is fetched by number, so a load-balanced endpoint can return the hash of a fork

**Status.** Done. The head tracker publishes the finalized block as a `BlockState`, with the hash that `chain_getFinalizedHead` gave, and a job reads the head block at that hash with no lookup. `SubxtSource` looks a lower block up by number only at or below the finalized head of the node's latest answer. Above it the source asks for the head again, and then fails without a lookup: `BlockNotFinalized`, which retries, or `BlockPastHead` when no answer has reported such a head. The steady state adds no request. [D43](decisions.md#d43-read-the-head-block-at-its-finalized-hash-and-look-up-a-lower-block-only-below-the-nodes-finalized-head) records the rules and their limit: between two polls the source trusts the node's latest answer, and no ancestry proof is made per block.

**P2, bug, read, not observed.** The head tracker publishes a block number and a time, and no hash (`crates/ingest/src/head.rs:52-58`). Each job then asks the node for the hash of that number (`crates/chain/src/source.rs:254-263`). Behind one URL with several backends, a backend that has not finalized the block yet can answer with the hash of a block on its best chain that is later abandoned. The rows of that block are then wrong, and `ON CONFLICT DO NOTHING` never corrects them.

In the real run, one load-balanced endpoint answered two calls for "the head" from backends at different specs. No fork was observed, and finality on this chain is fast, so the window is short. One reviewer raised this.

**Fix.** Publish the finalized hash with the head. Read a block below the head only after the same connection reports a finalized head at or past it, or check that the block is an ancestor of the finalized hash.

**Effort.** M.

## C. Ingestion pipeline

### C1. A job's start cannot be configured, and a changed setting is ignored without a message

**Status.** Done. Every job has `jobs.<name>.start` (`head`, `block:<number>`, `window:<duration>`, `full`) and `jobs.<name>.enabled`. The setting is stored in `checkpoint.start_setting`, and `ingest` exits with an error that names both settings when the configured one differs. A window start is the first block inside the window by chain time, found in 2 to 4 probes, and the margin of 7,200 blocks is gone. `bt-indexer checkpoint show`, `reset`, and `set` replace the SQL. `reset` keeps the stored rows, and `set` only moves a job back inside its history. [D45](decisions.md#d45-configure-each-jobs-start-store-the-setting-with-the-checkpoint-and-find-a-window-by-chain-time) records the rules and why there is no reset flag on `ingest`.

**P1, operability, measured.** `epochs` and `baskets` hard-code `WINDOW` as 31 days (`crates/ingest/src/jobs/epochs.rs:10`, `baskets.rs:13`). `prices` has `jobs.prices.history`, and `start_block` adds one day of margin to every window (`crates/domain/src/plan.rs:14`, `33-35`), so even `"0s"` starts a day back. No setting means "start at the head" or "start at block N". In the real run, the operator inserted `checkpoint` rows with SQL to start at the head.

`create_checkpoint` uses `ON CONFLICT (worker) DO NOTHING` (`crates/store/src/checkpoint.rs:64-67`). A later change to the configured history has no effect and logs nothing.

D14 justifies the windows by what the compat routes read. That reason is gone.

**Fix.**

- Add `jobs.<name>.start` with the values `head`, `block:<n>`, `window:<duration>`, and `full`, and `jobs.<name>.enabled`.
- Store the configured start setting in the checkpoint row. At start, compare the stored setting with the configured one. When they differ, name both in an error and exit, unless a reset flag is set. Compare the settings and not the resolved blocks, because `head` and `window` resolve to a new block at every start.
- Add `bt-indexer checkpoint set` and `checkpoint reset`, so that no operator writes SQL.
- Resolve a window start from chain timestamps, and drop the fixed margin of 7,200 blocks.

**Effort.** M.

### C2. On a cancel, the writer drops blocks that are already in its channel

**Status.** Done. On a cancel the writer closes its channel, takes every block already in it, and commits them with the blocks it holds, in batches of the usual size, then returns `Ok`. A shutdown therefore commits every block that a read stage sent before the cancel, whether a signal or a failed task caused it, and a block still being read is read again by the next run. A test cancels before the writer takes a block and sees 3 blocks committed in batches of 2 and 1, where the writer committed none before. The race behind `a_failed_read_stops_the_run_with_its_error` and `crash_mid_batch` is gone with it. `03-ingestion.md` states the rule.

**P2, bug, read.** `next_event` checks the cancel first (`crates/ingest/src/writer.rs:96-98`), and the doc comment says the blocks still in the channel are dropped (`writer.rs:127-128`). In production the cost is repeated reads after a restart. `06-error-handling.md:251` says the opposite: "Every writer commits the rows it holds, because those rows belong to blocks before the failure".

This explains a test that failed once and then passed 15 times, `a_failed_read_stops_the_run_with_its_error`. The writer awaits a database read before its first message. If the read stage fails block 6 while the writer still waits, the cancel wins over the five buffered blocks, and the checkpoint stays at 0 where the test expects 5. `crash_mid_batch` has the same shape. The race is read from the code and was not reproduced.

**Fix.** On a cancel, close the receiver, drain it, and then commit. The outcome becomes deterministic and the tests become correct as written.

**Effort.** S.

### C3. The gap check covers one job and scans the whole table

**Status.** Done. The writer of every job that keeps a history (`prices`, `epochs`, `baskets`) stops with `RunnerError::Skipped` when a block passes one its schedule selects, after the blocks before it are committed, at no cost in queries. The hourly check of `subnet_price` looks at the retained history once per start and then only at the blocks committed since the check before, bounded by their chain time, so it also finds a block missing at the start of that range. A gap logs an error with `first_missing` and the `checkpoint set` command that repairs it, and `bt_gap_blocks` counts every missing block since the start, so the alert stays on until the restart after the repair. C1 already counted from `start_block`, which `gap_check_counts_from_the_start_block_and_not_from_a_row_below_it` shows. A block with some subnets missing is still not found, and the hourly check stays on `prices`, the one table with rows at every block its job reads. The cost of the bounded query was not measured.

**P2, performance, measured.** The check runs only for `prices` (`crates/ingest/src/gap.rs:18`). Its query reads every row of `subnet_price` each hour: 41 ms for 503,336 rows in the run. The cost grows with the table. The query counts from the first stored block, so it cannot see blocks missing at the start, and it cannot see a block with some subnets missing. It reports and does not repair.

**Fix.** Check contiguity when writing: the writer verifies that its batch starts at the next scheduled block after the checkpoint. That covers every job that reads each scheduled block. A `Latest` job skips blocks by design and needs no check. A block with some subnets missing needs its own check, such as a row count per block compared with the subnet count.

**Effort.** S.

### C4. A windowed job that was down longer than its window reads blocks that retention then drops

**Status.** Done. At each start, a job whose table has a retention policy reads the time of the head, and of its next block when its row holds none. When that block is older than the job's window, or than the policy for a start that is no window, the job moves its `start_block` to the first block of the window at the head, with nothing committed, and logs a warning. The rows below stay, as after `checkpoint reset`. A row that `checkpoint set` moved back, which holds no time, is not taken for a long stop. C1's `StartError::PastRetention` already covered a first start. [D69](decisions.md#d69-skip-a-job-that-was-down-longer-than-its-window-to-the-window) records the rule.

**P2, performance, read.** `next_range` continues from the checkpoint for a windowed job, however old it is (`crates/domain/src/plan.rs:68-71`). `docs/design/03-ingestion.md:310` records it as deliberate. After a two-month stop, `epochs` would read about 430,000 blocks, and retention deletes the rows of about 194,000 of them at its next run.

**Fix.** For a windowed job, start the range at the later of the checkpoint and the window start, move `start_block` to match, and log the skip. A `Latest` job already skips this way.

**Effort.** S.

### C5. The head tracker and the startup wiring have no behavioural test

**Status.** Partly done. Since B2 and A10, `tests/head.rs` drives the tracker against recorded blocks: it publishes the finalized block and stores it, finds an upgrade between two polls, goes on from the stored head after a restart, and keeps the stored head when the node is behind. Three tests now cover the start. With a lock held on `checkpoint`, so that no job can be set up, `start_ingest` still writes the head row, which shows the tracker runs before any job. On paused time, a read stage started with no head reads nothing and asks the node nothing until the first head comes. A start whose node connection fails ends with `cannot connect to the node: <cause>`, and each step of `start_ingest` now names itself in its error. Since F7, `crates/indexer/tests/cli.rs` runs the built binary: `migrate` on an empty database and then again, `serve` stopping on SIGTERM with exit code 0, a misspelt variable that exits 78, a database that does not answer, a held ingest lock, and a node that does not answer. Left: `start_ingest` stays in `bt-indexer` and was not moved into `bt-ingest`.

**P2, testing, read.** No test checks that heads are published in order, that an older head is ignored, or that a spec is learned before a head past its upgrade is published. `start_ingest` and `JobStarter` live in `crates/indexer/src/main.rs:206-300` and have no test. `main.rs`, `node.rs`, `metadata.rs`, `specs.rs`, and `fixture.rs` have 0 tests, and 89 of the binary's 114 tests belong to `compat diff`.

**Fix.** Script the finalized head of `FixtureSource` (advance, jump, go back, fail) and assert the published values. Move `start_ingest` into `bt-ingest`. Add tests that run the built binary: `migrate` on an empty database, `serve` stopping on SIGTERM within its timeout, and a config error.

**Effort.** M.

### C6. `Mode` is derived and stored, and a job's identity is a string

**Status.** Done. Migration `0015` drops `checkpoint.mode`. The free function `mode(schedule, last_block, head)` derives it with one rule, `BEHIND_BLOCKS` = 50, which picks a job's settings and makes `/readyz` fail it, and `Progress` carries it to `status`, `GET /status`, and the log line. `ingest.live_threshold` and `api.max_lag_blocks` are removed, and a config that sets one fails at load. In `GET /status`, `mode` is `null` where `lag_blocks` is, and a test row 6,300 blocks behind that the stored mode called `live` is now `backfill`. The enum `JobName` with `as_str()` and `schedule()` replaces the name and schedule pairs, `schedules()`, and `schedule_of`. A row keeps its worker as text and `Checkpoint::job` parses it, because test jobs have names no `JobName` has. `checkpoint show` no longer prints a mode. [D70](decisions.md#d70-derive-a-jobs-mode-and-use-one-rule-for-a-job-that-is-behind) records the choices.

**P3, design, read.** `Mode::next` takes `self` and never reads it (`crates/domain/src/plan.rs:94-107`). The mode is stored in `checkpoint.mode` although it follows from the checkpoint and the head. Two thresholds define "behind": `ingest.live_threshold` is 20 and `api.max_lag_blocks` is 50. Job names are `&str`, matched by string comparison (`crates/domain/src/readiness.rs:36-47`).

**Fix.** Make the mode a free function, use one threshold, and add an `enum JobName` with `schedule()` and `as_str()`.

**Effort.** S.

### C7. The checkpoint row uses sentinel values, and the runner carries one fact twice

**Status.** Done. Migration `0016` makes `checkpoint.last_block_ts` and `checkpoint.target_block` nullable and turns the `to_timestamp(0)` and `start_block - 1` that rows held into `NULL`. A new row and a row that `checkpoint set` moved back hold `NULL`, and `Checkpoint` has `Option`s for both and `committed()`, which is `None` while `last_block` is below `start_block`. `GET /status` now answers `null` for `last_block`, `last_block_time`, and `target_block` before the first commit, where it answered the block before the start and `1970-01-01T00:00:00Z`, and `checkpoint show` prints `-`. The ETag freshness, `as_of`, the root APR, and the `stake_yield` refresh take a missing time as no time. `ToWriter::Rows` holds the rows alone, and the writer takes the block and its time from `Job::block`. `blocks_per_sec` stays stored, because `status` and `GET /status` read the database alone and print the rate and the ETA from it. `last_block` keeps the block before `start_block` as the cursor the reads go on after, behind `committed()`.

**P3, design, read.** A new checkpoint has `last_block_ts = to_timestamp(0)` (`crates/store/src/checkpoint.rs:66`), which `status` prints as a 1970 date. `blocks_per_sec` is a metric stored as state. The block number travels in `ToWriter::Rows` and again inside the rows, and the writer never compares them.

**Fix.** Make the "never committed" columns nullable. Take the block from the rows.

**Effort.** M.

### C8. Some tests treat a quiet period on the wall clock as proof

**Status.** Done. `shutdown_while_waiting` failed about 1 run in 90 because it cancelled once the job had read 4 blocks, which does not mean the writer held them: the writer first reads its checkpoint, and a cancel wins over the blocks still in its channel, so it committed none. The test now sends the blocks itself and cancels once the channel has room for all 4 again. The stalled-writer test waits for the exact count of reads, and a new test proves that count is final on paused time. The backpressure test no longer compares two rates over 2 s windows: B must commit 20 blocks while A is stalled with its reads ended, and A must hold no permit. The upper bounds of 1 s on a stop are now the 10 s of every other step. The race of the writer itself is C2.

**P3, testing, read.** `crates/ingest/tests/runner.rs:343` treats 200 ms without a change as "stalled". `tests/backpressure.rs:141-157` compares two call rates over a real time window. A loaded CI runner can pause that long while reads still run.

**Fix.** Use paused time where the code has no real I/O. Elsewhere wait on explicit signals, such as an in-flight count from `FixtureSource`.

**Effort.** M.

## S. Storage and SQL

### S1. Every stake request sums 30 days of raw epoch rows again

**Status.** Done. The `epochs` job stores the sums behind each epoch APY in `stake_yield` and the epochs of each subnet's span in `yield_span`, and brings both up to its checkpoint in every commit, also when an old epoch leaves the 30 days with no new one. Each stake route now sends one statement for its rows. On generated rows with 598,000 dividend rows of one subnet in the span, that statement took 1.4 ms where the four it replaces took 372 ms together. The served values did not change: the old and the new path agreed on 2,112 stake rows before the old one was deleted. The take is not stored per `epoch_dividend` row. The job stores the take each gross sum used and sums again when it changes. The sums of hotkeys with no stake row are stored and not served. Migration `0012` drops the `(netuid, ts DESC)` index. The load test over HTTP was not repeated. [D48](decisions.md#d48-store-the-sums-behind-an-epoch-apy-and-bring-them-up-to-date-in-every-commit-of-the-epochs-job) records the design and the measurements.

**P1, performance, measured.** `subnet_epoch_sums` for netuid 24 read 10,443 rows in 2 to 12 ms across four measurements. Netuid 24 had 10 epochs in 12.35 hours, which projects to about 610,000 to 626,000 rows per request at 30 days. The largest subnet in the README's load test had 71,162 rows, and that test already missed the target of a p99 under 100 ms.

The answer changes only when a new epoch lands on the subnet, which the run saw every 20 to 74 minutes. Each request also runs 4 to 5 statements (`crates/api/src/compat/yields.rs:56-62`, `143`). On netuid 24, 467 of the 1,061 hotkeys with dividends had no stake row, and the API discards their sums.

D25 rejected a cache because tao-data-api cached each route itself. That reason is gone.

**Fix.** Compute when writing.

- Store the take, or the gross yield, on each `epoch_dividend` row. The gross sum then becomes additive, as the net sum is.
- Keep a `stake_yield` table keyed by `(netuid, hotkey)` with the sums, the count of earning epochs, the window, and `as_of_block`. The `epochs` job updates one subnet's rows in the transaction that commits a new epoch.

Both stake routes then become one indexed join. Repeat the load test with row counts shaped like netuid 24.

**Effort.** L.

### S2. `ingest` and `serve` both connect as a superuser

**Status.** Done. The indexer connects as a writer that owns the database, with `database.url` for `migrate`, `ingest` and `checkpoint`, and as a reader that only connects, with the new `database.read_url` for `serve` and `status`. `deploy/roles.sql` sets both up once as a superuser, with the names as psql variables, and `deploy/compose.yaml` and `scripts/test-db.sh` run it. Migration `0021` grants `SELECT` to `PUBLIC` on the tables the readers read, and default privileges for later tables, so no migration names a role. `serve` refuses a role that can write a table. Tests run the migrations and the policy jobs as the writer, and show that the reader reads what `serve` reads, a compressed chunk among it, and neither writes nor reads `runtime_version`, `epoch_dividend` or `subnet_epoch`. [D75](decisions.md#d75-connect-as-a-writer-that-owns-the-database-and-a-reader-that-only-connects-and-name-neither-in-a-migration) records the rule. A deployment that runs as one superuser today must run `deploy/roles.sql` and set `BT_DATABASE__READ_URL` before its next `serve`.

**P2, security, measured.** `select rolname, rolsuper from pg_roles` returns one role, `bt`, with `rolsuper = t`. `docs/design/05-api.md:9` says the server connects "with a PostgreSQL role that has `SELECT` rights only", and D16 describes how that role is granted. No migration and no deploy file creates it.

**Fix.** Create three roles in a database init script: an owner for `migrate` and `ingest`, a role with `SELECT` only for `serve`, and a superuser used only for `CREATE EXTENSION`. Add a test that an `INSERT` through the API's URL fails.

**Effort.** S.

### S3. No table records an epoch

**Status.** Done. The `epochs` job writes one `subnet_epoch (ts, block_number, netuid)` row for every epoch a subnet runs, in the transaction that commits the block, and the measurable test counts those rows. A subnet whose 10 epochs paid no hotkey is now measurable, so a stake on it has a yield of 0 and not `null`. Migration `0011` gives each epoch that `epoch_dividend` already held one row. The `(netuid, ts DESC)` index stays until S1, because the epoch sums still read it. [D47](decisions.md#d47-record-every-epoch-a-subnet-runs) records the choices.

**P2, schema, read.** `epoch_dividend` rejects a dividend of 0 (`crates/store/migrations/0004_epoch_dividend.sql:6`), and no row records that an epoch ran. "The subnet has 10 epochs" and "the subnet's first epoch" are rebuilt from every hotkey's dividend rows, through an extra `(netuid, ts DESC)` index and one skip scan per subnet per request. The data cannot tell an epoch where nobody earned from no epoch.

**Fix.** Add `subnet_epoch (netuid, block_number, ts)`, written by the `epochs` job for every epoch block. Drop the extra index only after S1, because the current reads use it.

**Effort.** M.

### S4. `epoch_dividend` is not compressed and carries an index with no reader

**Status.** Done. Migration `0020` drops the `ts DESC` indexes of `epoch_dividend` and `basket_snapshot`, which `EXPLAIN` showed no read using, and compresses `epoch_dividend` by `netuid`, ordered by `hotkey, ts`, once a chunk ended 7 days ago. On 5.2 million generated rows the table went from 990 MB to 371 MB, and the sums of the largest subnet from 471 to 617 ms to 211 to 287 ms. A backfill 20 days back still writes each row once, and its writes into compressed chunks took 5.95 s per day where they took 1.25 s. [D73](decisions.md#d73-compress-epoch_dividend-after-7-days-by-subnet-and-drop-the-two-unused-time-indexes) records the trade-off.

**P2, performance, measured.** `timescaledb_information.hypertables` shows compression on for `subnet_price` only. D15 says time series go in compressed hypertables. The default `ts DESC` indexes on `epoch_dividend` and `basket_snapshot` have one reader in the code, `compat diff`, through `epoch_times` and `basket_times`. `docs/design/04-storage.md` measured `epoch_dividend` at 503 MB of table and 591 MB of indexes.

**Fix.** Confirm with `EXPLAIN` that no remaining query uses the two `ts DESC` indexes, then drop them. Compress `epoch_dividend` with `segmentby = 'netuid'` and an order by hotkey and time, after 7 days. Measure the per-hotkey read against a compressed chunk before shipping, because a compressed chunk has no B-tree on `hotkey`.

**Effort.** S.

### S5. The validator tables keep no history and rewrite every row every 100 blocks

**Status.** Done. The `validators` job writes only the rows that differ from the stored ones and deletes those that left the snapshot, in one transaction behind the A3 guard, and keeps no history. `snapshot_block` is now `updated_block`, and the unique index on `rank` is a deferred unique constraint, so two validators can swap ranks in one write. On the live snapshot of block 9,711,100 written over by that of 9,711,200, a write took 5,367 rows, 5.95 MB of WAL, and 5,367 dead tuples, where the delete and insert took 34,998 rows, 11.08 MB, and 17,499. With 3% of the stakes changed it took 812 rows, 3.88 MB, and 812. The moving prices change 80% of the weighted stakes in 100 blocks, so `validator` still rewrites most of its rows. [D71](decisions.md#d71-write-only-the-validator-rows-that-changed) records the measurements and the cost of the rank.

**P2, schema, measured.** In 12 hours the two tables deleted 645,000 tuples to hold 17,461 live rows (`pg_stat_user_tables`). `replace_validators` deletes everything and inserts the whole set. Readers see a consistent set, because the swap is one transaction. The cost is that stake history is thrown away and unchanged rows produce WAL and vacuum work.

**Fix.** Decide whether stake history is wanted. If it is, use a snapshot hypertable keyed by `(snapshot_block, hotkey, netuid)` with a pointer to the current snapshot. If it is not, write only the rows that changed, as `sync_identities` does.

**Effort.** M.

### S6. `validator` stores display figures defined by the squid

**Status.** Done. Migration `0018` renames `global_weighted_stake` to `weighted_stake` and `global_nominators` to `nominators`, and `ValidatorRow` takes the same names. `docs/design/04-storage.md` defines every column of `validator` and `validator_subnet` from the chain items it is read or computed from. The API fields did not change. The inputs of the figures, among them the moving prices and `TaoWeight`, are not stored: with no history kept (S5), a new definition takes effect at the next snapshot and nothing has to be read again. [D72](decisions.md#d72-name-the-validator-figures-for-what-they-count-and-store-no-inputs-for-them) records why the figures stay stored.

**P2, schema, read.** `global_weighted_stake` is "the squid's display figure in rao, not the chain's stake weight" (`docs/design/04-storage.md:172`). It is computed when the row is written and stored as `NUMERIC(39,0)` under the sort index. Changing its definition means reading every snapshot again from an archive node.

**Fix.** Store the chain values it derives from (stake per subnet, moving price, TAO weight). Compute the display value in a view or under a name that states its definition.

**Effort.** M.

### S7. The schema version check demands an exact match, and migrations set no lock timeout

**Status.** Done. `check_version` takes a `SchemaUse`. `ingest` and `checkpoint` still need exactly the migrations of their binary, and `serve`, `/readyz` and `status` also run on later migrations whose name starts with `additive`. `migrate` sets `lock_timeout = 5s` and `statement_timeout = 10min`, and a migration that waits behind a lock fails with an error that names each session holding it. `docs/design/04-storage.md` gives the deploy order for an additive and for a contract migration. `migrate` does not retry. [D74](decisions.md#d74-let-a-reader-run-on-a-later-additive-migration-and-stop-a-migration-that-waits-for-a-lock) records the rule.

**P2, operability, read.** `check_version` refuses to start when the database has a migration the binary lacks (`crates/store/src/lib.rs:131-141`, `196-214`). After `migrate` applies a new version, an older binary that restarts cannot start, even when the migration only adds a column. A binary rollback is impossible. `Store::migrate` sets no `lock_timeout` (`lib.rs:122-128`), so a DDL statement can wait behind ingest's writes while every reader queues behind it.

**Fix.** Accept a database that is ahead when the extra migrations are marked additive. Run migrations with `SET lock_timeout` and a retry. Document the sequence expand, migrate, contract.

**Effort.** M.

### S8. `validator_subnet` invariants exist in code and not in the schema

**Status.** Done. Migration `0019` gives `validator_subnet.hotkey` a deferred foreign key to `validator`, changes the check on `alpha_stake` to `> 0`, and checks that a validator has a rank exactly when its `weighted_stake` is above 0. It first deletes the stake rows those constraints refuse, which an older database can hold and the next snapshot would delete, and a test runs it over such rows. Both stake routes now join `validator` with an inner join, take its `take` without a fallback of 0, and no longer filter out a stake of 0, which the schema refuses. Four API test fixtures held stakes with no validator row, and now write one.

**P3, schema, measured.** Every `validator_subnet` row has a `validator` row and a stake above 0, and the schema enforces neither. The stake query uses `LEFT JOIN validator ... COALESCE(v.take, 0)` (`crates/store/src/queries/stake.rs:75-78`). If the invariant broke, the gross APY would be computed with a take of 0.

**Fix.** Add a deferred foreign key and `CHECK (alpha_stake > 0)`, and use an inner join.

**Effort.** S.

### S9. Windows filter on time below and on block number above

**Status.** Done. [D76](decisions.md#d76-keep-the-fact-tables-partitioned-by-ts-and-bound-a-window-by-block-number-where-the-jobs-history-is-in-blocks) records the decision to keep the fact tables partitioned by `ts`: why the two bounds select the same rows and cost little today, what would make a change to `block_number` worth it, and what that change would be. The schema did not change.

**P3, design, read.** The fact tables are partitioned by `ts`, and their keys contain `ts` because TimescaleDB requires the partition column in a unique key. The API bounds a window by `ts` on one side and by `block_number` on the other, and `block_number` has no index. The comments in `stake.rs:59-66` explain the planner behaviour this works around.

**Fix.** Before release 2 fixes the fact tables, decide in a decision record whether to partition by `block_number`. Keys become `(netuid, block_number)`, and both window bounds become block numbers.

**Effort.** L.

### S10. Connections have no `application_name`, and TimescaleDB telemetry is on

**Status.** Done. Every connection sets `application_name` from `PoolSettings::application_name`, which replaces one the URL gives: `bt-indexer ingest`, `bt-indexer ingest lock`, `bt-indexer serve`, `bt-indexer serve ops`, `bt-indexer migrate`, `bt-indexer checkpoint`, and `bt-indexer status`. `deploy/compose.yaml`, `scripts/test-db.sh` and the test containers start the server with `timescaledb.telemetry_level=off`, and [storage](design/04-storage.md#name-each-session-and-turn-telemetry-off) lists the names and gives the two statements that turn telemetry off on a server of your own.

**P3, operability, measured.** `pg_stat_activity` shows the sessions of `ingest` and `serve` with an empty `application_name`, so an operator cannot tell them apart. `timescaledb.telemetry_level` is `basic`, which sends installation data to a third party.

**Fix.** Set `application_name` per command. Turn telemetry off in the compose file, or record the choice.

**Effort.** S.

## E. HTTP API

### E1. The server admits 64 requests onto a pool of 20 connections

**Status.** Done. A request now holds 1 connection at a time, not 3, because S1 made each stake route send its statements one after another. `CONNECTIONS_PER_REQUEST` holds the number, and a test sends every data route through a pool of one connection. `api.max_concurrent_requests` defaults to 20, and `serve` refuses to start when it is above `api.db_max_connections`, with an error that names both keys. A request over the limit answers `server overloaded` at once. A pool that stays full for the acquire timeout, which requests whose clients hung up can still cause, answers `server overloaded` too. A pool timeout with room left in the pool still answers `database unavailable`, because sqlx reports a database that refuses connections the same way. [D49](decisions.md#d49-let-in-no-more-requests-than-the-pool-serves) records the rule.

**P1, performance, read.** `max_concurrent_requests = 64` and `db_max_connections = 20` (`config/default.toml:63-65`). A stake request runs its statements concurrently and can hold 3 connections. Admitted requests then wait for a connection for up to `acquire_timeout`, which is 2 seconds (`crates/store/src/lib.rs:70`). The README reports a p99 just above 2 seconds for these routes and names the same timeout.

`docs/design/05-api.md:335` has the heading "Shed load instead of queueing". The pool is the queue. A request that times out on the pool is answered 503 `database unavailable`, which tells the client that the database is down.

**Fix.** Count connections, not requests. Limit admitted requests to `db_max_connections` divided by the most connections one request holds, which is 3 today, and validate the two settings at load. A semaphore with one permit per connection is not enough, because 20 admitted stake requests still ask for 60 connections. Map a pool timeout to the overloaded error. S1 removes the fan-out.

**Effort.** S.

### E2. `/readyz` reports incomplete history as not ready

**Status.** Done. `/readyz` answers 200 when the database answers, holds exactly the migrations of the binary, and every job that `ingest` runs has committed a block and is at most `api.max_lag_blocks` behind. The table of history lengths in `readiness.rs` is gone, and `serve` no longer reads the spec file for it. `GET /status` gives each job's `history_seconds` next to its `start` setting, and the gauge `bt_history_seconds{worker}` carries the same value. [D46](decisions.md#d46-make-readiness-mean-that-the-jobs-follow-the-head-and-report-each-jobs-history-apart-from-it) records the rule. C6 later removed `api.max_lag_blocks`, and a job is behind when it is more than `BEHIND_BLOCKS`, 50, behind. The default starts of `epochs` and `baskets` are still one 31-day constant in each job. C1 later made each start the setting `jobs.<name>.start`, with `window:31d` as its default.

**P2, operability, measured.** `/readyz` answered 503 for the whole run while every data route answered 200. The run started at the head, and `epochs` and `baskets` each need 223,200 blocks behind the head, so that deployment would stay out of a load balancer for 31 days. A default start reaches back 32 days and becomes ready when its backfill ends, which took 8 hours 12 minutes in the README's run.

The rule is a table of constants in `crates/domain/src/readiness.rs:11-48`. The window lengths are defined in three places in the code (`crates/ingest/src/jobs/epochs.rs:10`, `baskets.rs:13`, `readiness.rs:14`), next to the 30-day period in `apy.rs` and the 33-day retention in the migrations.

Each failed probe also writes an ERROR line (see F4).

**Fix.** Define `/readyz` as: the database is reachable, the migrations match, and no job lags. Report completeness in `/status`, in a gauge, and in the response bodies (A1, A6). Derive each job's need from its own configured history.

Do E2 after A1 and A2. Today the 503 is the only signal that the served values come from a short history.

**Effort.** S.

### E3. The list routes have no limit, and no route returns one item

**Status.** Done. `GET /v1/subnets`, `GET /v1/validators`, and `GET /v1/subnets/{netuid}/stakes` take `limit`, 100 by default and 1,000 at most, and an opaque `cursor` that holds the sort key of the last row. A `limit` outside 1 to 1,000 answers 400. `GET /v1/validators` takes `min_stake_rao`. `GET /v1/subnets/{netuid}` and `GET /v1/validators/{hotkey}` return one item, and 404 for one that does not exist. The `validators` job stores `validator.rank` with each snapshot, and migration `0013` adds the column and its unique index, ranks the stored rows, and drops the index the list read before. The page and the filter are part of the cache key and of the `ETag`. A cursor stays valid when a snapshot moves between two pages: the next page is read from the newer rows after the same key, and `as_of` shows the change. `GET /v1/validators/{hotkey}/stakes` is not paged, and the stakes of a subnet have no stake filter. The load test was not repeated. [D54](decisions.md#d54-page-the-lists-by-a-cursor-on-the-sort-key-and-store-the-rank-with-the-snapshot) records the choices.

**P2, performance, measured.** `GET /validators` returned 3,481 rows and 576,372 bytes, or 172,128 bytes with gzip. 2,526 of the rows hold less than 1 TAO. The README's load test found that 57% of the server's busy samples on this route were gzip of the body and 21% were base58 encoding. Without gzip, one run held a p99 of 71 ms. The snapshot behind it changes once every 100 blocks. A client that wants one validator must download all of them.

**Fix.**

- Add `GET /v1/validators/{hotkey}` and `GET /v1/subnets/{netuid}`.
- Paginate the lists with `limit` and a keyset cursor on the indexes that already exist. Add filters such as `min_stake_rao`.
- Store `rank` when the job writes the snapshot, so a page carries ranks without reading the whole set.

**Effort.** M.

### E4. No response cache, no `ETag`, and one `max-age` for every route

**Status.** Done. Every success of a data route carries a weak `ETag`, a hash of the resource and of the checkpoint of every job the route reads, and `If-None-Match` with that tag answers 304 after one small statement. `max-age` counts down to the next block the feeding job reads, from 1,200 to 12 on `/validators` and `/v1/subnet-identities`, and is 12 on the other routes. These are the paths before E5 moved the routes under `/v1`. The server keeps the JSON and the gzip of each answer in memory until a feeding job commits, within `api.response_cache_bytes` (64 MiB), and requests that ask for one answer at once share one read. An error carries no `ETag` and no `Cache-Control`, and `/healthz`, `/readyz`, and `/status` send `no-store`. `/metrics` does not, because the exporter's own listener serves it. The load test was not repeated. [D50](decisions.md#d50-tag-each-answer-with-the-commits-it-was-computed-from-and-keep-its-encoded-bodies) records the design.

**P2, performance, measured.** Every compat route sends `cache-control: public, max-age=12` (`crates/api/src/compat/mod.rs:22`) and no validator header. A conditional request gets a full 200. `/validators` and `/v1/subnet-identities` change every 100 blocks, and a subnet's APY changes once per epoch. D25 chose no in-process cache because the old consumer cached each route itself, and D26 set the one `max-age`.

**Fix.** Every response knows its data version, which is the block of the checkpoint it read. Send `ETag` from that block, answer `If-None-Match` with 304, and set `max-age` per route from the job's schedule. Keep encoded and compressed bodies in process, keyed by that block.

**Effort.** M.

### E5. Paths, versioning, and casing follow the squid and differ per route

**Status.** Done. The data routes are `GET /v1/subnets`, `GET /v1/validators`, `GET /v1/subnets/{netuid}/stakes`, and `GET /v1/validators/{hotkey}/stakes`, all snake_case. `/v1/subnets` serves what `/pools` and `/v1/subnet-identities` served, one row per subnet with a pool, with `identity` as an object or `null`. The five old paths answer 404, and the module `compat` of `bt-api` is `v1`. A hotkey that is not an SS58 address answers 400. The two single-item routes of the table come with E3. [D51](decisions.md#d51-serve-the-data-routes-under-v1-with-one-row-per-subnet-and-stakes-named-as-stakes) records the choices, among them that an identity with no pool, such as root's, is not served.

**P2, design, read.** Only `/v1/subnet-identities` has a version prefix. It is camelCase and wraps its list in an object, where every other route is snake_case and returns a bare array. `/subnets/{netuid}/validators` returns every hotkey with stake, not only validators. `/pools` is a name that appears nowhere else.

**Fix.** Use one prefix and one model:

| Route | Returns |
|---|---|
| `GET /v1/subnets` | Every subnet, with pool fields and identity |
| `GET /v1/subnets/{netuid}` | One subnet |
| `GET /v1/subnets/{netuid}/stakes` | The hotkeys with stake on the subnet, with yield |
| `GET /v1/validators` | Validators, paginated |
| `GET /v1/validators/{hotkey}` | One validator |
| `GET /v1/validators/{hotkey}/stakes` | Its stake per subnet, with yield |

Keep the operations routes without a version.

**Effort.** M.

### E6. A malformed hotkey answers 200 with an empty list

**Status.** Done. A malformed hotkey already answered 400 since E5. A netuid must now be the decimal digits of a number from 0 to 65,535, so `+7` and `0x7` answer 400 too. A query parameter that the route does not document, and a parameter given twice, answer 400 on every data route, also on the three that take no parameter. `GET /v1/subnets/{netuid}/stakes` and `GET /v1/validators/{hotkey}/stakes` answer 404 when they have no row and `GET /v1/subnets/{netuid}` or `GET /v1/validators/{hotkey}` answers 404 too, with root as the one subnet that always exists. A subnet with a pool and no stake, and a validator with no stake, still answer 200 with an empty `data`. [D55](decisions.md#d55-refuse-input-a-route-cannot-read-and-answer-404-for-a-list-whose-parent-does-not-exist) records the rule.

**P2, design, measured.** `/validators/notahotkey/subnets` returns 200 `[]`. `/subnets/99999/validators` returns 400. A valid netuid that is not registered returns 200 `[]`. Unknown query parameters are ignored. The first behaviour is deliberate (`docs/design/05-api.md:143`), because a 400 would have broken the old consumer.

A typo is indistinguishable from "this validator has no stake".

**Fix.** Answer 400 for a malformed parameter, 404 for an unknown parent resource, and 400 for an unknown query parameter.

**Effort.** S.

### E7. The defaults expose the server to every interface, with permissive CORS and no rate limit

**Status.** Done. `api.listen_addr` defaults to `127.0.0.1:8080`, and `telemetry.metrics_addr` to `127.0.0.1:9100`, and `127.0.0.1:9101` for `serve`. `config/default.toml` says what an operator sets in production, and `docs/design/09-quality.md` says what the container services set. CORS allows any origin to use `GET` and `HEAD` and no other method. `serve` has no per-client rate limit: the reverse proxy limits each client, and the shed layers of D49 stay the only limit in `serve`. The repository has no container config for `serve` yet, so `0.0.0.0` is written in the compose plan of the quality document and not in `deploy/compose.yaml`. [D61](decisions.md#d61-bind-to-loopback-by-default-allow-only-get-and-head-in-cors-and-leave-the-per-client-limit-to-the-proxy) records the decision.

**P2, security, measured.** `listen_addr` defaults to `0.0.0.0:8080` and `metrics_addr` to `0.0.0.0:9100` (`config/default.toml:61`, `73`). The router uses `CorsLayer::permissive()` (`crates/api/src/middleware.rs:70`), so a preflight for `DELETE` is allowed. No rate limit exists. D25 chose that because one client called from one address.

The data is public and read-only, so this is not a leak. The cost is that the expensive routes are open to any client at any rate, and the one global limit sheds good clients with bad ones.

**Fix.** Default both addresses to loopback, and set `0.0.0.0` in the container config. Allow only `GET` and `HEAD` in CORS. Put a per-client rate limit in front, at a proxy or in the server.

**Effort.** S.

### E8. The OpenAPI document is thin, and no test checks a response against it

**Status.** Done. The document now gives `{netuid}` a maximum of 65535, a hotkey the pattern of an SS58 address with prefix 42, and `cursor` its hex pattern. It has examples on the response types, the error type, and the address. Every response lists `x-request-id`, every 200 and 304 of a data route lists `ETag`, `Cache-Control`, and `Vary`, and every data route lists a shared 500, 503 with `Retry-After`, and 504 from `components`. The description no longer names another project. `crates/api/tests/v1/document.rs` checks real answers of every route, 200, 304, 400, 404, and 503, against the document with every object schema closed, and fails on a listed status it did not see, except 500 and 504, which no route answers on purpose. A second test checks every example. `jsonschema` is a dev-dependency only. [D57](decisions.md#d57-check-every-served-answer-against-the-document-with-every-object-schema-closed) records the design.

**P2, schema, read.** `openapi.json` has no examples. `netuid` has no maximum and `hotkey` has no pattern. No route documents 500, and no response header is declared. The descriptions still call the routes "a contract with tao-data-api" (`crates/api/src/openapi.rs:13-20`).

A test keeps `openapi.json` equal to the generated document. No test compares a served body with it. The schema test checks a hand copy of another project's Zod schemas (`tests/compat/tda-schemas.mjs`), through Node.

**Fix.** Add examples, bounds, and a shared set of error responses with their headers. In each route test, validate the body against its schema in `openapi.json` with a JSON Schema library.

**Effort.** M.

### E9. Errors carry no machine-readable type

**Status.** Done. Every problem body has one of eight fixed `type` URIs, from `/problems/invalid-parameter` to `/problems/internal`, with `/problems/method-not-allowed` for a 405 and `/problems/not-ready` for `/readyz`, two kinds the plan did not list. A 400 carries `invalid_params` with the parameter's name, and every 400 detail is a sentence the handler writes, so the bad netuid no longer names a Rust type. `title` and `status` stay, and `Retry-After: 1` stays on `overloaded` and `unavailable`. The body has no `instance`: the request id stays in the `x-request-id` header, because a client may send any text there. `openapi.json` lists the URIs as the `enum` of `ProblemType`. [D56](decisions.md#d56-name-each-kind-of-error-by-one-fixed-type-uri) records the choice.

**P3, design, measured.** The error body has the RFC 9457 fields, and `type` is always `about:blank`. The detail for a bad netuid is the framework's text: ``Invalid URL: Cannot parse `99999` to a `u16` ``. A client must parse English to branch, and the text names a Rust type.

**Fix.** Use one `type` URI per error kind, an `invalid_params` list, and the request id as `instance`. Write the detail text in the handler.

**Effort.** S.

### E10. `serve` has no shutdown deadline, and its limits cannot be configured

**Status.** Done. `serve` reads `shutdown_timeout`, waits that long for the requests in flight after a signal, and at the deadline logs one warning that says how many requests it dropped. A second SIGTERM or SIGINT ends the wait at once, in `ingest` and in `serve`, with exit code 1. `api.request_timeout`, `api.statement_timeout`, and `api.acquire_timeout` are settings, with the old values as defaults, and load refuses a pool or statement timeout that is 0 or not shorter than the request timeout, and `api.max_concurrent_requests = 0`. A test on a real listener shows a hanging request dropped at a deadline of 500 ms with that log line. [D59](decisions.md#d59-give-serve-a-shutdown-deadline-a-second-signal-and-its-timeouts-as-settings) records the choices.

**P3, operability, read.** `axum::serve(...).with_graceful_shutdown(...)` has no timeout (`crates/indexer/src/main.rs:333-335`). `shutdown_timeout` applies to `ingest` only. A second SIGINT is ignored. The request timeout, statement timeout, and acquire timeout are constants. `ApiConfig` accepts `max_concurrent_requests = 0`, which sheds every request.

**Fix.** Apply `shutdown_timeout` to `serve`. Treat a second signal as an immediate exit. Move the timeouts into `[api]` and validate them at load.

**Effort.** S.

### E11. The only benchmark measures the cheapest route

**Status.** Done. `crates/api/benches/routes.rs` sends the stakes of the largest subnet (1,000 rows and 100), the root stakes, the stakes of the validator of rank 1, 1,000 validators, and every subnet through the router with the cache off. It seeds the database `bt_bench` from `scripts/load-seed.sql`, which is rewritten for the current schema with `subnet`, `subnet_epoch`, and the start time of each history, and whose largest subnet holds 598,000 `epoch_dividend` rows in 30 days and 1,000 stakes, among 3,500 ranked validators. It runs with `cargo bench --profile perf`, which builds 1.2 GB into `target/perf`, apart from `target/release`. The first runs found three slow statements, which are not fixed here: the stake statement under a generic plan reads the newest price once per row (114 ms for 1,000 rows, against 4.5 ms with its values in place), the root APR window takes 68 ms for 100 hotkeys, and the subnets page walks the primary key of each chunk for the tip rows (19 ms). The README gives the numbers, and [D60](decisions.md#d60-benchmark-the-data-routes-in-process-on-generated-rows-in-a-profile-of-their-own) records the design. A later commit fixed the three statements, and each has a test of its plan: the stake statement reads what a subnet's rows share once (107 ms to 2.2 ms), the primary key of `basket_snapshot` holds every column so the root APR stays in the index (50.5 ms to 34.5 ms for 100 hotkeys, [D62](decisions.md#d62-keep-every-column-of-a-basket-snapshot-in-the-index-of-its-primary-key)), and the subnets page reads the tip rows by the tip's `ts` (21.0 ms to 2.1 ms). The commit `bd90502`, after E7, fixed all three, and the README gives the times before and after.

**P3, testing, read.** `crates/api/benches/pools.rs` builds the `/pools` body with no database. `/pools` is the one route that already meets the latency target. The routes that miss it have no regression guard.

**Fix.** Add a seeded benchmark of each stake route at production-shaped sizes.

**Effort.** M.

### E12. `serve` has no header-read timeout and no idle timeout

**Status.** Done. `bt_api::serve` runs the accept loop with hyper's HTTP/1.1 builder and a timer. `api.header_read_timeout`, default 10 s, disconnects a client that has not sent a whole request head in that time, and closes a keep-alive connection that sends no next request in that time after a response. hyper runs both on one timer, so they are one setting, not two. `api.max_connections`, default 512, caps the open connections, and a connection over the cap waits in the listen backlog. Both keys are in `config/default.toml` and are refused at load when 0. The server no longer speaks HTTP/2 over cleartext. Three tests on a real listener show the disconnect, the idle close, and the cap. [D58](decisions.md#d58-run-the-accept-loop-with-a-header-read-timeout-and-a-connection-cap) records the choices.

**P2, security, read.** hyper applies its default header-read timeout of 30 seconds only when a timer is set (`hyper-1.13.0/src/common/time.rs:73-79`), and `axum::serve` in axum 0.8.9 sets none. The 10-second request timeout covers the handlers of the data routes, not the time a client takes to send its request. The server also has no limit on open connections. With the default bind to every interface (E7), a client that sends its headers slowly can hold connections open without limit.

One reviewer read this in the dependency sources. No slow client was run against the server.

**Fix.** Build the server loop with `hyper-util`, set a timer and `header_read_timeout`, and cap open connections. Alternatively, require a reverse proxy in front and say so in the operator document.

**Effort.** S.

## F. Observability and operation

### F1. Nine documented metrics do not exist, and nothing alerts

**Status.** Done. Eight of the nine metrics are exported. `bt_db_query_seconds` is removed from the design with its reason: sqlx has no hook to time a named query, and a wrapper per query is the hand work the finding ruled out. Every `_seconds` histogram, the two RPC ones of F5 included, and `bt_batch_rows` have buckets. A test compares the exported names with the design's tables in both directions, and checks the dashboard and the rules against the same list. `deploy/prometheus/alerts.yaml` has the eight release 1 alerts, each with a `promtool test rules` case that CI runs, and Prometheus loads it. The dashboard has Runner, API, Node, and Database rows, validated by the test but not viewed in Grafana. The runbook, alert routing, and the red Progress panels stay in plan step 59.

**P1, operability, measured.** `docs/design/07-observability.md` lists `bt_job_interval_blocks`, `bt_job_concurrency`, `bt_runtime_spec_version`, `bt_pipeline_stage_busy_seconds`, `bt_pipeline_send_wait_seconds`, `bt_batch_rows`, `bt_batch_commit_seconds`, `bt_db_pool_connections`, and `bt_db_query_seconds`. `grep` finds none of them in `crates` or `deploy`.

The planned `IndexerStalled` alert uses `bt_job_interval_blocks` (`07-observability.md:193`), so it would load and never fire. Prometheus has no rule file and Grafana has no alert rule. The one dashboard has five progress panels and nothing for the API, the node, or the database.

Step 59 of `docs/plan/08-ship.md` plans the alerts and dashboards. Its clause about missing metrics does not cover the three progress metrics.

**Fix.** Export the missing metrics, or cut the document to what exists. Ship `deploy/prometheus/alerts.yaml` with a `promtool test rules` case per alert. Add a test that compares `/metrics` with the document's metric table.

**Effort.** M.

### F2. The error that stops the process has no context and bypasses the log

**Status.** Done. Each node error names its RPC method, its block (none for the read of the finalized head, which no longer shows block 0), and the JSON-RPC code when the node sent one, and the indexer's own messages have their own variant, `Unexpected`. The supervisor keys its tasks by `Task`, logs the first failure at ERROR with the task, the worker, and the error chain before it cancels the rest, logs later failures at WARN, and returns `TaskFailed`. `ingest` and `serve` log their final error through `tracing` before the logs stop. The WARN line per retry came with B4.

**P1, operability, measured.** A real failure printed only `Error: unclassified node error` with a cause chain. `ChainError::Unknown` carries no method, block, or worker (`crates/chain/src/error.rs:40-42`). `RunnerError` adds no job name. `main` prints the error with `eprintln!` (`crates/indexer/src/main.rs:383`), after the logging guard is dropped, so the JSON log has no ERROR line for the failure.

Retries are invisible too. The 12-hour log has 0 WARN and 0 ERROR lines, while the metrics count more than 150 retried node calls. A call that keeps failing can hold a job for about 13 minutes without a log line. Three of the 40 validator snapshots in the run took 267, 566, and 567 seconds where the median was 46 seconds, and no line says why.

**Fix.** Give every `ChainError` variant its method, block, and JSON-RPC code. Wrap job errors with the worker name. Log each retry at WARN. Log the final error through `tracing` before the subscriber is dropped.

**Effort.** M.

### F3. Startup logs nothing and sets up the jobs one after another

**Status.** Done. `ingest` and `serve` log one INFO line at start with the version, the command, and the settings, whose `Debug` output shows no secret. `ingest` logs one line per step and one per job with its interval, history, `start_block`, `last_block` and mode, and starts the head tracker before it sets up the jobs. Since B2 a job's setup makes no node call: it reads and creates its checkpoint row, so no job's setup holds up another's. A test runs the start against recorded blocks and a test database and pins the lines in order. The `serve` line, and the order of the head tracker before the jobs, have no test.

**P2, operability, measured.** The run's `ingest` process wrote its first log line 37 seconds after it started, and that line was DEBUG. Another start was silent for about 100 seconds. `start_ingest` connects, loads specs, and then runs `learn_specs` for each of five jobs in sequence before the head tracker starts (`crates/indexer/src/main.rs:246-255`). No step logs. The log never records the version or the settings.

**Fix.** Log one INFO line at start with the version and the non-secret config, one per step, and one per job with its start block. Start the head tracker first, and run each job's `learn_specs` inside the job's task.

**Effort.** S.

### F4. The logs are hard to query and noisy at the wrong levels

**Status.** Done. Each commit logs one `debug` line, `committed a batch`, and a job logs one `info` line, `progress`, at its first commit and then at most once a minute, so a job in live mode no longer writes a line per block. Both lines have a `message` and numeric `block`, `head`, `lag`, `blocks_per_sec` and `eta_seconds`. The default filter is `info`, for the logs and the OTLP export. Each request runs in an `info` span `request` with `method`, `route` and `request_id`, the `TraceLayer` line for a 5xx is off, and `ApiError` logs one line: a 500 at `error`, a 503 or 504 at `warn`, a 4xx nothing. A task failure that the supervisor logged at `error` ends `ingest` with an `info` line and not a second `error`. The head tracker, the gap check and the validator snapshot now name their fields `block`, `error` and `seconds` as the other crates do. `docs/design/07-observability.md` states the levels and the field names. Tests capture the lines of each rule: the commit and progress lines, the default filter, a failed request, the end of `ingest`, and the head warning.

**P2, operability, measured.** Four defects share one cause, which is that the log lines were never read as an operator reads them.

- 99% of the ingest log lines have no `message` key (`crates/ingest/src/writer.rs:271-280`). `rate` and `eta` are strings.
- Two jobs write one INFO line per block each.
- The default filter is `info,bt_=debug` (`crates/telemetry/src/lib.rs:20`), so production logs at DEBUG unless `RUST_LOG` is set. The same filter feeds the OTLP exporter.
- A 5xx response is logged at ERROR by the trace layer, and again by `ApiError`. All ERROR lines in the run's serve log were `/readyz` probes. The lines carry no route and no request id.

**Fix.** Add a message and numeric fields to the commit line, and log it at DEBUG with one INFO summary per minute. Default the filter to `info`. Configure the trace layer with an INFO span that records the matched path and the request id, and log 503 and 504 at WARN.

**Effort.** S.

### F5. Node latency is exported as a summary

**Status.** Done. F1 already set buckets for every histogram whose name ends in `_seconds`, `bt_rpc_request_seconds` and `bt_rpc_permit_wait_seconds` among them, so this commit changes no code. A new test in `crates/telemetry/tests/init.rs` runs `init` as the binary does, scrapes `/metrics` over HTTP, and finds `_bucket` series and no `summary` for the node latency and the HTTP latency. It fails when the buckets are removed.

**P2, operability, measured.** `/metrics` declares `bt_rpc_request_seconds` and `bt_rpc_permit_wait_seconds` as `summary`. Buckets are set only for `bt_http_request_seconds` (`crates/telemetry/src/lib.rs:151-156`). Prometheus cannot aggregate summary quantiles across labels or instances.

**Fix.** Set buckets for every `_seconds` metric.

**Effort.** S.

### F6. Config accepts unknown keys and some zero values

**Status.** Done. `KEYS` in `crates/indexer/src/config.rs` lists all 41 keys, and every command checks the merged file and `BT_` variables against it before it reads its sections. An unknown key fails with the file or the variable it came from and the nearest key, such as `ingest.chanel_capacity, from the variable BT_INGEST__CHANEL_CAPACITY, is not a setting. Did you mean ingest.channel_capacity?`. Each of the 24 counts and times has a range, and a value outside it, a 0 or a number with no unit among them, fails with the key and the range. The four removed keys keep their errors. A table-driven test sets every key at both ends of its range and just outside them, and checks that `KEYS` holds exactly the keys of `config/default.toml` and the secrets. The zero checks that `ApiConfig::validate` made are gone, because the ranges cover them. [D78](decisions.md#d78-refuse-a-key-the-binary-does-not-read-and-a-count-or-a-time-outside-its-range) records the rule.

**P2, operability, read.** No config struct has `deny_unknown_fields`. A misspelt `BT_` variable or section falls back to the default without a message. `ApiConfig` uses plain integers, so 0 loads.

**Fix.** Add `deny_unknown_fields`, use `NonZero` types, and validate durations at load.

**Effort.** S.

### F7. The CLI has no `--version` and one exit code for every failure

**Status.** Partly done. `--version` prints the crate version and the git commit, which `build.rs` reads with `git` and which is `unknown` outside a checkout. The exit codes are 0 done, 1 failed while running, 2 bad arguments, 3 a stop cut off by the deadline or a second signal, 69 a failed start, 75 a lock held by another `ingest`, and 78 a config error, and `--help` lists them with the layers of the settings. `--help` lists `migrate`, `ingest`, `serve` and `status` first and marks `chain`, `fixture` and `metadata` as development commands. `crates/indexer/tests/cli.rs` runs the built binary: `--version`, a misspelt variable (78), a database that does not answer (69), `migrate` on an empty database and again, `ingest` while another holds the lock (75), `ingest` with a node that does not answer (69), and `serve` stopped by SIGTERM (0). That covers the binary runs that C5 left out. `status --json` is not done: it needs the `GET /status` body built from the database outside `serve`, which is a change of its own. [D79](decisions.md#d79-give-each-kind-of-failure-its-own-exit-code) records the codes.

**P2, operability, measured.** `bt-indexer --version` fails with `unexpected argument`. `--help` lists the developer commands before `migrate`, `ingest`, and `serve`. `ingest --help` names no environment variable. Every error exits with 1, so a supervisor cannot tell a bad config from a node outage. `status` has no JSON output.

**Fix.** Add the version with the git SHA. Group the developer commands. List the config layers in the help. Exit with 78 on a config error. Add `status --json` with the DTO of `GET /status`.

**Effort.** S.

### F8. No document tells an operator how to run the indexer

**Status.** Done. `docs/operations.md`, linked from `README.md`, is a how-to guide with one section per task: a first start from an empty database (roles, `migrate`, `ingest`, `serve`, and the checks), choosing `jobs.<name>.start`, an upgrade across an additive or a contract migration, what each of the nine alerts means and what to do, a gap repaired with `checkpoint set`, a move to a new node URL, a backup and a restore with the TimescaleDB calls around `pg_restore`, and the exit codes. The file is named `operations.md` and not `operate.md`. The five facts of the finding are in it or in the errors that F6 and F7 added: the start at the head, the archive node, `/readyz`, the listen address, and a node that lags. Each command ran against a scratch compose project with its own ports and volumes, which was removed after. No command ran against a node, so `ingest` ran only to its node connection, and the checkpoint row that `checkpoint set` moved was written by hand.

**P2, docs, read.** `README.md` has sections for tests, measurements, and benchmarks. It names `ingest` and `status` in one sentence and shows no command to run, no setting, and no port. The real run met five facts that no operator text states:

- No setting starts a job at the head (C1).
- An archive node is needed even to follow the head (B2).
- `/readyz` stays 503 until each job starts far enough behind the head. For a start at the head, that takes 31 days (E2).
- Port 8080 can be taken. `BT_API__LISTEN_ADDR` changes it.
- A public archive node can lag. One was 2,100 blocks behind the head.

**Fix.** Add `docs/operate.md` with the commands in order, every `BT_` key, the ports, and those facts.

**Effort.** M.

### F9. Three metrics mislead or are missing

**Status.** Done. F1 had changed none of the three. `bt_blocks_processed_total` is renamed `bt_blocks_advanced_total`, the chain distance the checkpoint moved, and the new `bt_blocks_committed_total` counts the blocks whose rows a job read and committed, so a `validators` snapshot counts 1 there and 100 in the other. `bt_chain_finalized_timestamp_seconds` is the chain time of the finalized head, the Progress row shows its age, and the new ticket alert `ChainHeadStale` fires when it is over 5 minutes old for 2 minutes, with a `promtool` case. `bt_build_info{version, commit}` is 1 in `ingest` and `serve`, with the commit from a build script that runs `git`, or `unknown` outside a checkout, and the start line carries the commit too. A dashboard or a query that reads the old counter name must change to `bt_blocks_advanced_total`.

**P3, operability, measured.** `bt_blocks_processed_total{worker="validators"}` read 3,701 for 37 snapshots, because it counts the chain distance covered. No metric shows the age of the finalized head, so a stalled node shows only as commit age. No `bt_build_info` exists.

**Fix.** Rename the counter, add a counter of blocks read, export the head's timestamp, and export build information.

**Effort.** S.

## G. Rust structure

### G1. About 4,800 lines exist only to compare with the squid

**Status.** Partly done. The `compat diff` command, `squid_sql_fails`, the four store reads only it used, `stake_epoch_windows`, the Zod schemas, the shadow-run script, and the `reqwest` dependency are deleted, so `aws-lc-sys` is no longer built. The Redocly lint runs as its own CI step from `tools/openapi/`, and `cargo test` needs no Node. The independent check that recomputes served values from node storage is not built, because it needs a live node to prove and `bt-indexer chain validators --stake` already checks stake against the node.

**P2, design, measured.** These parts have no purpose once compatibility is dropped:

| Part | Where | Lines |
|---|---|---|
| The `compat diff` command | `crates/indexer/src/compat_diff/` | 4,492 |
| Its CLI wiring | `crates/indexer/src/main.rs` | about 45 |
| `squid_sql_fails` and its tests | `crates/domain/src/apy.rs` | about 70 |
| Store reads with no other caller | `pools_at`, `recent_pool_totals`, `epoch_times`, `basket_times`, and their tests | about 255 |
| `stake_epoch_windows` | `crates/api/src/compat/yields.rs:103-118` | about 20 |
| The Zod schemas and their checker | `tests/compat/` | |
| The shadow-run script | `scripts/shadow-run.sh` | |

Four dependencies of the binary go with them: `reqwest`, `rand`, `futures`, and `serde_json`. In the release binary, `reqwest` is the only path that builds `aws-lc-sys`, a C library, and it puts a second TLS crypto provider next to `ring` (`cargo tree -p bt-indexer -e normal,build -i aws-lc-sys`). The test build also gets `aws-lc-sys` through `testcontainers`. `cargo test` needs Node only for these tests and for the Redocly lint.

The severity is P2 because dead code breaks nothing. It still comes first in the suggested order, because its tests fail when a response shape changes.

The binary also reaches into `bt-api` through `#[doc(hidden)] pub` items, and compiles `bt-store`'s test helpers through a `#[path]` include (`crates/indexer/src/compat_diff/mod.rs:353-355`).

**Fix.** Delete the parts in one change. Move the Redocly lint to its own CI step first, because it shares `tests/compat/`. Replace the ported golden tests in `crates/api/tests/compat/` with tests named after the rules that stay. Keep the idea of an independent check in another form: recompute a few served values from node storage at the served block.

**Effort.** M.

### G2. The domain crate still encodes the squid's rules

**Status.** Done. `chain_text` trims with `str::trim` in place of the JavaScript table of 25 code points, so a name or an identity field now loses a trailing U+0085 and keeps a trailing U+FEFF. The formatting had already moved to `bt-api` with A5, and the module that is left is `pool`. `readiness.rs` already named no compat jobs. The basket interval of 500 blocks, the minimum of 10 points, and the nominator count are kept, each with its reason in its doc comment. The alert `CompatReadyFalse` is `ApiNotReady` in the rules, their test, and the docs. [D80](decisions.md#d80-define-each-rule-of-the-domain-from-the-chain-or-from-a-decision-of-this-project) records the choices.

**P2, design, read.** `chain_text` trims text "like JavaScript's `trim()`" with a hand-written table of 25 code points (`crates/domain/src/text.rs:1-29`). `format.rs` prints numbers "the way the squid prints them", which is response formatting inside the domain crate. `readiness.rs` is about "compat jobs". The basket interval of 500 blocks, the identity text rules, and the nominator count are all kept because the squid has them (`docs/design/02-chain-data.md:134`, `138`).

**Fix.** Decide each rule on its own merits. Move formatting to `bt-api`. Replace the trim table with `str::trim` and NUL removal. Define each value from the chain in its doc comment.

**Effort.** M.

### G3. Amounts are typed in some places and bare integers in others

**Status.** Done. `bt-domain` has `Alpha`, `RaoSum`, and `Take` beside `Rao`, and every amount from the chain jobs through the row types, the store columns, and the API rows uses them. The types have no operators, so a sum or a comparison of two units does not compile, which a doc test shows. The conversions are named functions with tests: `alpha_value`, `Alpha::root_tao`, `RaoSum::from(Rao)`, and `Take::fraction`, which replaces the two divisions by 65,535 in Rust. `AmountString` is made only from a typed amount. The served JSON and `openapi.json` do not change, and the debug snapshots of the decode tests now show the type names. [D81](decisions.md#d81-give-each-unit-its-own-type-from-the-decode-to-the-json-field) records the types.

**P2, design, read.** `nav_tao` is `Rao` in `basket.rs:11` and `u64` in `apy.rs:189`. Alpha amounts are `u64`. The take is `u16` in one type and `f64` in another. Only `Rao` is a newtype, so two alpha amounts, or an alpha amount and a count, can be swapped without a compile error.

**Fix.** Add `Alpha`, a wide sum type, and `Take` with a `fraction()` method. Use them in the row types and the format helpers.

**Effort.** M.

### G4. Public items that are not a public API

**Status.** Partly done. The workspace sets `unreachable_pub`, which made 66 items `pub(crate)`, and 7 more reachable items that no other crate uses lost `pub`, among them `BEHIND_BLOCKS`, `price_source` and `spawn_read`. `EpochSums::of` and `RootWindow::of`, with the row types they read, are behind the `test-util` feature of `bt-domain`. The shared test helpers are the dev-only crate `bt-test-support`, which replaces every `#[path]` include. `router_with`, `subnet_dtos` and `decode_total_hotkey_alpha` stay `#[doc(hidden)] pub`, because a test or a benchmark of their own crate calls them. Not done: `bt-domain` still derives `DecodeAsType` for `Hotkey` and `Coldkey` and implements `Serialize` for five types, because moving them means a wrapper type at each of about 30 decode sites in `bt-chain` and in each API row, a change of its own that does not change what is public. [D82](decisions.md#d82-make-an-item-public-only-where-another-crate-uses-it) records the rules.

**P3, design, read.** `EpochSums::of` and `RootWindow::of` exist for tests and are `pub` (`crates/domain/src/apy.rs:48`, `225`). `bt_api::router_with` and `bt_chain::decode_total_hotkey_alpha` are `#[doc(hidden)] pub`. `bt-domain` has no I/O, and it still pulls in the SCALE codec and fixes the API's wire formats through its `Serialize` impls.

**Fix.** Put test constructors behind a `test-util` feature. Share database test helpers through a dev-only crate. Move `DecodeAsType` to wrappers in `bt-chain`.

**Effort.** M.

### G5. The lints allow every `as` cast

**Status.** Partly done. The workspace denies `clippy::as_conversions`, and the 47 casts it refused are gone but six. An integer becomes an `f64` only through `bt_domain::ToF64`, the one place that rounds, and a count becomes a `u64` through `u64::try_from`. Six sites keep a cast under `#[expect]` with the proof that the value fits: the `Accept-Encoding` quality in thousandths, the EWMA rate as `f32`, a type override in one `sqlx` query, two test fixtures, and a `const` in a benchmark. Not done: `arithmetic_side_effects` is still denied in `bt-domain` only, because it is a rule about operators and not about casts, and extending it is a change of its own. [D83](decisions.md#d83-deny-every-as-cast-and-round-to-f64-in-one-place) records the choices.

**P3, design, read.** The workspace denies `unwrap_used`, `expect_used`, `indexing_slicing`, and `panic`. It does not restrict `as`. `arithmetic_side_effects` is denied in `bt-domain` only. Non-test code outside `compat_diff` has 17 `as` casts. Several turn an amount into `f64` for the APY math (`crates/domain/src/apy.rs:156`, `261`), which loses digits above 2^53 by design. None truncates today. A later cast that truncates would pass CI.

**Fix.** Deny `as_conversions` with `#[expect]` at the reviewed sites, and extend the arithmetic lint to the other crates.

**Effort.** S.

## H. Build, CI, deployment, and tests

### H1. Test database containers leak, and their fixed names collide

**Status.** Done. `BT_TEST_DATABASE_URL` points every test binary at one server that `scripts/test-db.sh` starts, and each process names its template and databases after a random run id and drops those of ended runs. Without the variable, each binary starts a `bt-test-` container with a unique name and the label `bt-test=1`, and a detached shell removes it when the binary's process ends.

**P2, testing, read.** The test support keeps its container in a `static` (`crates/store/tests/support/mod.rs:23`). A static is never dropped, so the container is never removed. One work session left 30 `bt-test-*` containers. Each test binary names its container after itself and force-removes a container of that name at start, so two test runs at once kill each other's database.

**Fix.** Start one database for a whole test run and pass its URL in an environment variable. Keep the per-binary container as the fallback, with a unique name and a label for cleanup.

**Effort.** M.

### H2. CI runs three checks, without `--locked`

**Status.** Partly done. `.github/workflows/ci.yml` now has the jobs `lint`, `test`, `bench` and `deploy`, with `--locked` on every cargo command that resolves the graph, `permissions: contents: read`, a concurrency group that cancels a superseded pull request run, a time limit per job, and every action pinned by commit. It adds `cargo doc` with `RUSTDOCFLAGS="-D warnings"`, `cargo sqlx prepare --workspace --check` against a migrated database, and `cargo bench --workspace --profile perf --no-run`, and `.github/dependabot.yml` proposes updates to the actions, the crates, and the Redocly package. The fifth job, `deny`, came with H5. `cargo machete`, coverage, and the image build of plan step 58 are not added: machete and `cargo-llvm-cov` are not set up here, and no `Dockerfile` exists yet. The drift job against tao-data-api is dropped with D38.

**P2, operability, read.** `.github/workflows/ci.yml` runs format, clippy, and the tests. It has no `--locked`, no `permissions` block, no concurrency group, and no timeout. Actions are pinned by major tag. Step 58 of `docs/plan/08-ship.md` plans the sqlx, deny, docs, and coverage jobs. It does not plan those four settings, and its drift job against tao-data-api should be dropped.

**Fix.** Add `--locked`, `permissions: contents: read`, a concurrency group, and a timeout. Pin actions by SHA and add a dependency update config. Then do step 58 without the drift job.

**Effort.** S.

### H3. The deployment files ship default credentials

**Status.** Done. `deploy/compose.yaml` reads `DB_SUPERUSER_PASSWORD`, `DB_WRITER_PASSWORD`, `DB_READER_PASSWORD` and `GRAFANA_ADMIN_PASSWORD` with `${VAR:?message}`, so an empty or unset one stops `docker compose` before any container starts, with a message that names it and points at `.env.example`. `.env.example` lists the four names with no value, and its two database URLs take the role passwords from them. `scripts/load.sh` reads the same variables. `deploy/roles.sql` never held a password. `scripts/test-db.sh` keeps fixed passwords for its throwaway test server, which publishes a random loopback port and is removed after the run. The passwords take effect only on the first start of a volume, so a stack started from the old file keeps `bt`, `bt_writer`, `bt_reader` and `admin` until its operator changes them. `docs/operations.md` gives the steps: an `.env` with the old passwords, `ALTER ROLE` and `grafana cli admin reset-admin-password`, then the new URLs. They were run on a scratch stack started from the old file.

**P2, security, measured.** Grafana accepts `admin` and `admin`. The database user and password are `bt` and `bt` in `deploy/compose.yaml` and `.env.example`. Compose publishes every port on `127.0.0.1` only, which limits the exposure on a development machine.

**Fix.** Read both passwords from `.env` with `${VAR:?}`, so that an unset value stops the start.

**Effort.** S.

### H4. The compose file lacks shared memory, restart policies, and configurable ports

**Status.** Done. `db` has `shm_size: 1gb`. All three services have `restart: unless-stopped` and a healthcheck, and `grafana` waits for a healthy `prometheus`. Each port is published on `PUBLISH_ADDR`, `127.0.0.1` by default, at `DB_PORT`, `PROMETHEUS_PORT` and `GRAFANA_PORT`, which default to the old ports, and `.env.example` and `scripts/load.sh` use `DB_PORT`. Prometheus is limited to 1 GB of memory and Grafana to 512 MB. `db` has no limit, because the image sizes `shared_buffers` from the memory it sees on its first start. A stack started from the old file is recreated by its next `up` and keeps its volumes. On a scratch stack started from the old file, the new file came up healthy in 4 s with the data in place and 1 GB in `/dev/shm`. `docs/operations.md` says to stop `ingest` and `serve` around that `up`. The `migrate`, `ingest` and `api` services of plan step 57 do not exist yet, so the image and their compose entries are still to do.

**P2, operability, measured.** The database container has the default 64 MB of shared memory, which D36 records as exhausted by parallel statements. D36 turned parallel query off for the API pool, so the remaining risk is on the ingest pool. No service has a restart policy. The host ports are fixed, and port 8080 was taken on the machine of the real run. Steps 56 and 57 plan the image and the application services.

**Fix.** Set `shm_size`, add `restart: unless-stopped`, and publish ports through variables.

**Effort.** S.

### H5. The build has no release profile and no dependency policy

**Status.** Partly done. `[profile.release]` sets thin LTO, one codegen unit, `panic = "unwind"`, line tables, and no strip, each with its reason in `Cargo.toml` and [D84](decisions.md#d84-build-the-release-for-a-long-running-service-and-check-every-dependency-in-ci), and the `perf` profile inherits it. The binary and every benchmark build in the `perf` profile. The workspace sets `rust-version = "1.99.1"`, the toolchain that `rust-toolchain.toml` already pinned. `deny.toml` sets the policy for advisories, licences, duplicates and sources, and the new CI job `deny` runs `cargo deny --locked check`, which passes. Its first run found three advisories against `serde_json` 1.0.154, one against `url` 2.5.8, and yanked `serde` and `pin-project-lite` versions, which `cargo update` fixed. It ignores `RUSTSEC-2026-0543`, chrono unmaintained, with its reason. `docs/design/01-overview.md` now says that 14 dependencies are pinned exactly and the lock file holds the rest. Not done: the profile was not measured with `scripts/load.sh`, because that script builds into `target/release`, which a live indexer runs from, and OTLP is not behind a feature, because a build without it must then refuse `telemetry.otlp_endpoint`, a config change with its own test.

**P3, performance, read.** `Cargo.toml` has no `[profile.release]`. The OpenTelemetry gRPC exporter is always compiled, though it is off by default. No `deny.toml` exists. `docs/design/01-overview.md:73` says the manifest pins exact versions, and 14 of the 47 workspace dependencies are pinned exactly.

**Fix.** Add a release profile with thin LTO and one codegen unit, and measure it with the load script. Put OTLP behind a feature. Add `deny.toml` and correct the sentence.

**Effort.** S.

### H6. A public repository with no licence or security policy

**Status.** Done. `LICENSE-MIT` and `LICENSE-APACHE` license the repository under `MIT OR Apache-2.0`, the default the owner may change. The copyright line names the rust-bittensor-indexer contributors. The workspace package sets `license = "MIT OR Apache-2.0"`, and each of the 8 crates takes it with `license.workspace = true`, so `cargo deny` now checks the workspace crates too and passes. `SECURITY.md` asks for reports through GitHub's private vulnerability reporting and says what to do until the owner turns it on, under Settings, Code security. The README ends with the licence and a link to `SECURITY.md`. The finding asks for no contribution guide, so none was added.

**P3, docs, read.** No `LICENSE`, no `SECURITY.md`, and no `license` key in any manifest.

**Fix.** Add them.

**Effort.** S.

## I. Documentation

### I1. The design documents state compatibility as the goal

**Status.** Done. Decision D38 drops compatibility with the squid and tao-data-api, and says what D1, D2, D14, D15, D25 to D29, D36, and D37 become. The goals, the API and analytics documents, the tests in quality, and milestones M3 to M5 now describe the current routes and the planned `/v1` API, each kept quirk names the finding that changes it, and stages 6 and 7 of the plan are marked as history.

**P2, docs, read.** `docs/README.md:3` says the indexer "replaces the reference squid for tao-data-api". `docs/design/01-overview.md:7-8` makes the squid's paths, shapes, and meanings the requirement. `05-api.md` calls the compat paths frozen. `08-analytics.md` defines each number from the squid's code. Milestones M3 and M4 close on golden tests and the shadow run. Decisions D1, D25 to D29, D36, and D37 rest on the same goal.

A reader, or an agent that follows the plan, would keep the squid's quirks.

**Fix.** Add a decision that drops compatibility and says what each of those decisions becomes. Rewrite the goals, the contract sections, and the milestones. Mark `docs/plan/06-compat-api.md` and `07-shadow-run.md` as history.

**Effort.** M.

### I2. Statements that the code contradicts

**Status.** Done. Of the six statements listed, earlier commits had fixed four: D19 and D23 point at D65, `05-api.md` names only gzip and the reader role of S2, and H2 rewrote the CI table of `09-quality.md`. This commit adds what changed later to D15 (only `subnet_price` and `epoch_dividend` are compressed) and to D16 (the grants of D75, the shared test server of H1), and makes `01-overview.md` say that compose holds no indexer. Each document was then checked against the code: routes against `openapi.json`, config keys against `KEYS`, metric names against the observability tables that a test keeps in step with the exporter, migrations against `crates/store/migrations`, and the subcommands against `--help`. That found more: `02-chain-data.md` said that `Rao` and `Alpha` were copied from subtensor and converted with the `fixed` crate, `06-error-handling.md` named a `fmt_scaled` helper that does not exist, `01-overview.md` named nextest, a single process for both roles, and no `checkpoint` or `openapi` command, and `09-quality.md` described the image, the full stack, and the release as present. Each is now true or marked as planned with its plan step. Every file of `docs/plan/` now opens with a note that it is a plan written before the code and not kept up to date, and its body is left as written. A script checked the 1,010 relative links and anchors of `README.md` and `docs/`, and the three broken ones are fixed. In this document, the Status lines of C5, E2, E4, E11 and H2 were corrected, a sample of ten Status lines was checked against the code, and the section "What is left" lists the work that the Status lines name as not done.

**P3, docs, read.**

- D15 says time series are compressed. Only `subnet_price` is (S4).
- `05-api.md:9` and D16 describe a read-only role that does not exist (S2).
- D19 and D23 say a head poll is 2 requests. It is 4 (B5).
- `05-api.md:318` says the server compresses with gzip and br. Only gzip is built.
- `01-overview.md` says compose holds the indexer and that alert rules exist.
- `09-quality.md` describes ten CI jobs in the present tense. Three run.

**Fix.** Correct each one with the change that makes it true, or mark it as planned with its step.

**Effort.** S.

### I3. The documents cite repositories that a reader of this one cannot open

**Status.** Done. No document, crate, config, deploy file, or script names a path in the probe repository, the squid, or tao-data-api any more. Before this commit, 302 lines of the documents named a `spikes/` path or the probe repository. A script removed each citation that stood alone in parentheses, and the 48 lines it left were rewritten by hand: each rule now rests on its measured number and date, on `fixtures/specs.csv`, or on code and tests of this repository. `docs/README.md` says that the probes were never published and that the documents quote their results with a date. The 12 citations of squid and tao-data-api files in the decisions, and 2 in the plan, are gone, and the sentences around them stay as history, as D38 says. Stages 5 to 7 of the plan no longer take an expected value from the squid's code. The documents still name the squid and tao-data-api where they tell the history of the goal that D38 dropped, and two explicit anchors keep their old names so that links from the plan resolve.

**P3, docs, read.** Evidence is cited as paths in `rust-bittensor-indexer-rnd`, `bittensor-squid`, and `tao-data-api`.

**Fix.** Drop the squid and tao-data-api citations during the rewrite of I1. Quote a measured number inline with its date where a decision still depends on it.

**Effort.** M.

## How this document was checked

The audit ran in two passes.

**First pass.** Six auditors each read one area in full: storage, ingestion, the node client, the API, the binary and domain crates, and the build and deployment files. They reported 115 findings, which the first draft merged into 72. The second pass added 3. The author then read the cited lines of every finding rated P0 or P1.

**Second pass.** Three reviewers on three different models checked all 72 findings of the first draft against the code and the running system. No reviewer refuted a finding in full.

| Reviewer | Confirmed | Overstated | Wrong detail | Wrong citation | Flawed fix | Not verifiable |
|---|---|---|---|---|---|---|
| A | 57 | 9 | 2 | 2 | 2 | 0 |
| B | 51 | 9 | 0 | 2 | 10 | 0 |
| C | 56 | 7 | 2 | 1 | 1 | 5 |

The author checked each objection against the code before changing the document. These changes followed:

- **Severity lowered.** A1 from P0 to P1, because a default deployment has a short window only during its backfill. B3, E2, E3, and G1 from P1 to P2.
- **Fix corrected.** A3 (a row-count check would fail a legitimate retry), A7, B2, B3, B4 (no unlimited retry), C1 (compare settings, not blocks), C3, C4, S3 (the index is still in use), S4, and E1 (count connections, not requests).
- **Number or claim corrected.** A2, B4, C3 (a database test of the gap query exists), C4, C7, S1 (the page count was buffer hits of another plan), S4, S5, E2, E4, F8, G1, G3 (its example does not compile with swapped arguments), G5, H4, and H5.
- **Citation corrected.** A1, B7, S7, E1, and G4.
- **Finding added.** A11 (two reviewers), B11, and E12.
- **Section renamed.** Storage findings were `D1` to `D10`, which collided with decision IDs.

Three objections were not taken:

- One reviewer rated B11 at P1. It stays at P2, because no fork was observed and the window is short.
- One reviewer asked for A4 at a lower severity because nothing shows a capped endpoint. It stays at P2 with the label "not observed", because the failure would be silent and the fix is small.
- One reviewer could not verify the 30 leaked test containers in H1. The count comes from the cleanup of an earlier work session on this machine, and the mechanism is confirmed.

Some evidence cannot be reproduced now. The output of the two failed starts in B1 and the 100-second silent start in F3 were read in the terminal and not kept.

## What to keep

The audit also found practices that work and should survive the changes above.

- A job's rows and its checkpoint commit in one transaction, and a replay converges. Tests check both against a real database.
- Every read of a block names the block's hash. No call reads "latest" state.
- The decoder picks metadata by what it declares, not by spec number, and takes defaults from the metadata.
- Batch inserts use one `UNNEST` per table with `ON CONFLICT DO NOTHING`. The 34 data queries are checked `query!` macros. Four fixed statements in `crates/store/src/lib.rs` are unchecked, and no statement is built from input.
- `u64` maps to `BIGINT` through a checked conversion, and wider values map to `NUMERIC(39,0)`. No amount is stored through an `as` cast.
- Secrets load only from the environment, and tests show that neither `Debug` nor a load error prints them.
- The API has one error type, and keeps the probe routes outside the concurrency limit with their own pool.
- The OpenAPI document is generated from the handlers, and a test fails when the committed file is stale.
- The crate graph is acyclic. `bt-domain` depends on no workspace crate, and `bt-api` does not depend on `bt-chain`.
- Lag is measured against the newest scheduled block, so the 100-block and 500-block jobs raise no false alarm.
- The toolchain is pinned, images are pinned by digest, and the measurements in the README name their machine and commit.

## Open questions

- Does netuid 24's share of the epoch rows hold over 30 days? S1's row count is a projection from 12 hours.
- Does any endpoint in use cap `state_getKeysPaged` below 1,000 keys? The answer decides whether A4 is a trap or a live defect.
- Does `DelegateInfoRuntimeApi.get_delegates` return what the validator snapshot needs (B7)?
- What were the retried node calls in the run? Nothing logged them (F2).
- Is stake history wanted (S5)? Not in release 1 ([D71](decisions.md#d71-write-only-the-validator-rows-that-changed)).
- Will the API face clients directly, or sit behind a gateway that caches and limits rates? The answer changes the weight of E3, E4, and E7.
- Should the gross yield use the take at each epoch, and not the current take (S1)?
- Has a netuid been reused on mainnet inside a 30-day window? The answer decides how soon A11 shows.

## Final review

After the 75 findings were fixed, the whole branch was reviewed again in four passes. Each pass read the diff against `master`.

| Pass | What it looked for | Result |
|---|---|---|
| Bugs and security | Wrong behaviour, breaking changes, and security problems in the changes | 20 findings: no P0, one P1, five P2, fourteen P3. 16 fixed, 4 left |
| Code quality | Structure, file size, duplicated rules, and test-only surface | 31 findings. 15 fixed, 3 of them partly. 16 left |
| Comments | Comments that restate the code or excuse a workaround | About 2,050 comment lines removed. 23 places where a comment stood in for structure, 2 of them fixed |
| Cleanup | Dead code, one-caller helpers, guards that cannot fire, and repeated expressions | 32 findings. 28 fixed, 4 left |

Each bug below was first shown by a test that failed, and then fixed.

| Severity | Bug | Commit |
|---|---|---|
| P1 | The jobs started before the head tracker published a head, so a first start across a runtime upgrade stored metadata under the wrong spec | `4a33698` |
| P2 | After a long stop, the gap check scanned history that the resume rule had skipped | `fedd017` |
| P2 | Migration 0021 gave the reader no access to tables that the writer creates later | `d0ff83f` |
| P2 | A job stopped past its retention kept no start time, so its yields never got a span | `29d7492` |
| P2 | A burst of `/status` requests filled the pool of the ops routes, and `/readyz` answered 503 | `2f5bf22` |
| P2 | `BT_TEST_DATABASE_URL` from `scripts/test-db.sh` made every command fail as an unknown setting | `eb586fa` |
| P3 | After a reconnect, a hash could be read above the new backend's finalized head | `b2992d5` |
| P3 | One lock for every spec let a slow metadata fetch hold up the head tracker | `a836c8f` |
| P3 | `checkpoint set` to before the start left a target block and a start time on an empty row | `d31e1be` |
| P3 | Between a `validators` commit and the next `epochs` commit, a new take was paired with a gross sum of the old take | `b11e5c2` |
| P3 | `deploy/roles.sql` took passwords as `psql` arguments, which `ps` shows | `3f428fe` |
| P3 | `If-None-Match: *` on an unknown netuid or hotkey answered 304, not 404 | `fb53742` |
| P3 | A `limit` or `min_stake_rao` with a leading `+` was accepted against the documented pattern | `8e6338d` |
| P3 | The `ETag` did not change across a deploy that fixed a computed value | `78a413e` |
| P3 | A client's `x-request-id` of any length went into every log line | `a365cf6` |
| P3 | A 404 left a slot in the response cache, so random hotkeys could evict cached bodies | `71feec0` |

Three tests that failed on a loaded machine were changed in `6df59d9` and `0a7cc40` so that they pass under load.

The structure changes:

| Change | Commit |
|---|---|
| The request gate is an argument of each `BlockSource` method, not a task-local ([D91](decisions.md#d91-pass-the-request-gate-to-each-blocksource-method)) | `543653b` |
| `source.rs` and `tests/node.rs` of `bt-chain` are split by concern | `d04dda8` |
| A cancelled retry returns its own outcome, so no code guesses a cancel from an error | `2994c37` |
| The head channel carries a block reference without an invented timestamp | `0feab04` |
| JSON-RPC method names are written once | `042c850` |
| The `test-util` feature of `bt-domain` is gone, and its helpers are in `bt-test-support` | `8495e94` |
| `config.rs` and `main.rs` of `bt-indexer` are split into modules | `f50e91c`, `a0e1eb0` |
| `ResponseCache::body` runs the whole cache protocol, and the fields of `Bodies` are private | `675b6b1` |
| Store reads return named types, and each column name is declared once | `08af9ee`, `b29ef22` |
| `plan_cache_mode` is reset after the yield refresh | `c2f0ade` |
| The migration tests keep one list, and the test crates share one `execute` | `33eb7b8`, `e397f63` |
| The image digest and the roles script each have one home | `c1e31f6`, `46b4ad4` |
| Comments that restate the code are removed | `cf9b391` |
| Dead helpers, redundant parameters, and guards that cannot fire are removed | `578383a`, `bf45f2e`, `a750381` |

### Review of the pull request

The pull request was then reviewed once more, by five reviewers that each read one part of the diff. Three looked for bugs and two for structure. They read the fix and refactor commits of the first review first, because no one had reviewed those.

| Pass | Result |
|---|---|
| Bugs and security | 7 findings: no P0 or P1, two P2, five P3. 5 fixed, 2 left |
| Code quality | 26 findings. 20 fixed, 4 of them partly. 6 left |

| Severity | Finding | Commit |
|---|---|---|
| P2 | `docs/operations.md` told an operator of an older stack to change the passwords of two roles that the older stack never had | `eba3810` |
| P2 | The description of the pull request left out the move of `database.url` to the writer before `migrate` | description only |
| P3 | A cursor with a `+` or an upper-case digit was accepted against the documented pattern | `0d7eb22` |
| P3 | A request dropped during a read, by the request timeout or by the client, left an empty slot in the response cache | `6f8913e` |
| P3 | Nothing said that the server sees a new role password in a statement that `log_statement` can log | `eba3810` |

The steps of the first row were run against a volume that the older compose file created.

The structure changes:

| Change | Commit |
|---|---|
| One function finds the checkpoint row of a job | `2239962` |
| The `start_setting` column is named like the others, with one decode error | `b463113` |
| `checkpoint set` decides its preview on `--yes`, and the text helpers have a module of their own | `5bc70b1`, `9b729f3` |
| `ApiConfig` builds both pools of `serve` | `bf661c7` |
| The run settings of a job are one struct, `JobSettings`, with the defaults that `ingest` runs | `e144654` |
| The schedule functions, `mode`, and the window search of `bt-domain` each sit with their type | `ae7c34d` |
| The metadata tasks of `bt-ingest` are in `runtimes.rs`, not in the head tracker | `0aa112e` |
| `Timestamp::since`, `Timestamp::unix_secs`, `SpecAt::both`, and `From<BlockState> for Head` replace repeated expressions | `7d6e7e8`, `e0e2028`, `51c17ee` |
| The retention policy of a job is a struct, not a tuple | `3da87a9` |
| The migration runner of `bt-store` is in `migrate.rs` | `a66453c` |
| Three test files that mixed subjects are split: the migration tests, the stake route tests (1,662 lines), and `start_test.rs` | `3662a5e`, `3d5a1d9`, `1a5d758` |
| The development commands of `bt-indexer` are under `dev/` | `dad3ca8` |
| Test helpers that were copies are shared | `3e70f8b`, `7954633` |

The standing checks (`cargo fmt --check`, `cargo clippy -D warnings`, and `cargo test`, 786 tests) ran twice on the last code commit and passed both times.

## What is left

Each item below is work that a Status line above says was not done. An item that a later finding finished is not listed.

- **A7.** The compression policies still run on the wall clock.
- **B2.** A backfill, a restart across a runtime upgrade, and a first start after an upgrade that the seed file lacks still need an archive node. `serve` still takes the `baskets` floor from the seed file.
- **B3.** Failover between node URLs is not built, so `chain.urls` takes one URL.
- **B4.** A `StopJob` error still stops the whole process.
- **B7.** The runtime API `get_delegates` and `archive_v1_storage` were not evaluated, because both need a node.
- **B8.** `metadata diff` walks only the specs of the seed file.
- **C3.** A block with only some subnets missing in `subnet_price` is not found. The cost of the bounded gap query was not measured.
- **C5.** `start_ingest` is still in `bt-indexer` and not in `bt-ingest`.
- **S1.** The take is not stored per `epoch_dividend` row, so the gross yield uses the current take.
- **E1, E3, E4, S1, H5.** `scripts/load.sh` ran again on 2026-12-15, on generated rows. With the response cache off, the stake routes miss a p99 of 100 ms at 200 requests a second. No load test has run on an indexed database.
- **E3.** `GET /v1/validators/{hotkey}/stakes` is not paged, and the stakes of a subnet have no stake filter.
- **F3.** The start line of `serve`, and the order of the head tracker before the jobs, have no test.
- **F7.** `status --json` is not built.
- **G1.** No independent check recomputes served values from node storage.
- **G4.** `bt-domain` still derives `DecodeAsType` for `Hotkey` and `Coldkey` and implements `Serialize` for five types.
- **G5.** `arithmetic_side_effects` is denied in `bt-domain` only.
- **Dashboard.** The five Progress panels are copies that differ only in the worker. A Grafana variable and a repeated panel would make one panel of them.
- **Alert rules.** `scripts/check-runbook.sh` and `observability_test.rs` each read `alerts.yaml` line by line, and the test reads the exporter's queries the same way. A YAML parser would make both one check.
- **Plan tables.** No CI job runs `docs/plan/gen-tables.py --check`, so the step table and the learning map can fall behind the stage files.
- **H5.** The release profile was not measured. The OTLP exporter is not behind a cargo feature. The advisory `RUSTSEC-2026-0543` against chrono is ignored until sqlx supports another time crate.

The final review left these items. None is a known wrong answer of the API.

Behaviour:

- The stored chain head never moves down. A database pointed at another network, or one head that is too high, leaves readiness and lag wrong, and no command clears the row.
- An advisory lock needs no privilege. A session with the reader's credentials can hold the ingest lock or the migration lock, and then `ingest`, `checkpoint` and `migrate` wait or fail.
- With `api.max_connections` connections open, a health probe waits for a free one. The proxy's upstream pool must stay below that number. Nothing times out a slow response write.
- Requests that wait on one cache entry retry one after another when the database is slow, and each holds an admission permit.
- A burst of `/readyz` requests can still fill the pool of the ops routes. Only `/status` is limited.
- `/status` lists a disabled job only when the job has a `JobName`.
- `serve` speaks HTTP/1.1 only.
- The gauge `bt_gap_blocks` counts every gap since the process started, so its alert stays on until a restart.
- A hotkey with no `validator` row is summed with a take of 0 in the yield refresh.
- After a reconnect that no request saw fail, a hash can be read above the new backend's finalized head until the next head poll, at most 3 s later. The client reports a reconnect only to a request that was in flight.
- When a request is dropped while a second request waits on the same read, the second answers correctly but its body is not cached.

Structure that the review named and that did not change:

- `SubxtSource` holds three caches with half-filled states, and `ChainError` stores a call in two shapes.
- The five chain reads repeat one keyed-read pattern. The `Job` trait repeats the facts of a job that `JobName` also holds, and the five jobs are listed by hand in about eight places.
- `write_stage` is one long loop that resolves the head in three ways.
- `Checkpoint` encodes "nothing committed" as `last_block < start_block`, and one `None` in `last_block_ts` means two states. `Checkpoint.start` is optional only for rows from before migration 0010.
- The start and retention rules are split between `bt-domain` and `runner.rs`.
- Every config key is kept by hand in five or six tables. `DatabaseConfig` and `ReadDatabaseConfig` are still two structs.
- Every list route repeats the paging steps, and the two stake DTOs are copies.
- The head, the checkpoints and the disabled jobs are read as three statements in three places.
- Test-only public items remain: `router_with`, `subnet_dtos`, `connect_lazy`, `exporter`, `CONNECTIONS_PER_REQUEST`, `decode_total_hotkey_alpha`, `Chain::with_page_size`, `Store::runtimes` and `Store::subnet_identities`.
- The snapshots of `crates/chain/tests/decode.rs` pin the debug formatting of whole rows.
- The log capture for tests exists in several copies.
- Column names are declared once, but no trait ties a row type to its columns.
- `Batch` in the writer stores a first and a last block that its rows already carry.
- A cancel travels inside `ChainError` with the disposition of the last error, so each consumer matches the variant before it reads the disposition.
- `FixtureSource`, a test double, is compiled into the `bt-chain` library.
- `Chain::for_worker` copies seven fields by hand, five of them shared by every worker.
- The gauges of a job are reported from three modules, and the head that the start mode falls back to is worked out in three ways.
- The modules of `bt-test-support` are grouped by the crate that uses them, and the API tests insert `validator`, `checkpoint`, `subnet`, and price rows with their own SQL.
- The upgrade tests of `bt-chain` keep a hand-written node, because `FixtureSource` cannot report a spec that goes down.
- The CI workflow repeats the toolchain and cache steps in four jobs.

Rules that only the order of statements keeps, where a type could keep them:

- `advance` must run before `Job::write` in the commit, and the yield refresh reads the checkpoint that `advance` moved.
- A head is saved after its upgrades, and the restart depends on that order.
- The ingest lock lives until the last commit because a binding in `run_ingest` holds it.
- Job setup relies on the spec table being complete up to the published head.
- `page::split` works only when the caller read one row more than the limit.
- In `respond::answer`, the version is read before the rows, and the second check of `If-None-Match: *` runs after the body.
- The retry gauge is set under the lock of `Retrying`.
- A head read rewrites `BlockNotFound` into `HeadNotFound` after the error is built.
- `Scanned` in the gap check does not record the start block it scanned under.
- The first page of the subnet stakes uses an "after" key that no row can exceed.
- `subnet_at_tip` reads a page that starts one netuid below, because the store has no read by netuid. The rank of a validator is optional in the row type although every row has one.

Tests:

- `hold` in `bt-test-support` retries a pool timeout for up to 30 s, two tests in `crates/ingest/tests/crash.rs` have limits tuned for a slow machine, and `crates/api/tests/serve.rs` keeps a quiet period of 300 ms.
- The expected yields in `crates/api/tests/v1/stake/` are written as float literals, not computed.
- `scripts/test-db.sh` reuses a test server that an earlier commit of this branch started, and then fails because that container has no `roles.sql`. `scripts/test-db.sh stop` clears it.
- `bt-store`'s `ingest_lock` test failed once with "Connection reset by peer" from the test database. The cause was not found.
