# Quality

This document covers how we test the indexer, what CI checks, how configuration loads, and how the indexer is built and deployed.

## Test what a user of each crate can observe

Each test asserts behavior that a caller of the crate sees, such as a decoded value, a row in the database, or a response body. A test that breaks when only the internals change gets rewritten.

### Test the domain rules directly

The `domain` crate is pure, so its tests need no database and no node.

- Unit tests for each conversion, such as fixed-point bits to a ratio and `TaoWeight` to a fraction.
- Unit tests for the [number format](08-analytics.md#pools) helpers, with expected strings written from the definitions in analytics, not from a run of ours. The cases include `"0"` for zero, a whole price with no decimal point, and a 9-digit fraction with trailing zeros removed. The price change and the volume have a case each for a rise, a fall, no day-ago row, a day-ago price of 0, and a lifetime volume that went down.
- `proptest` properties for arithmetic. An overflow returns an error and never wraps. Adding alpha from two subnets fails.
- In release 2, `proptest` properties for the slippage quote, listed in [analytics](08-analytics.md#slippage-quote).

### Test the decoders against recorded blocks

`fixtures/state/` holds real chain state recorded from an archive node. Each fixture is one recording per test case, named for the case, not the block, as `fixtures/state/<case>.json`, for example `prices_head.json` or `prices_4920351.json`. It holds the raw SCALE bytes that one job reads at one block, meaning the storage values and runtime API responses, together with the block number and both spec numbers of `SpecAt { executed_by, state }`. The metadata for each spec is stored once in `fixtures/metadata/<spec>.scale`. Two tests share `stake_added_5228683.json`, and every other case has its own file ([D34](../decisions.md#d34-keep-one-fixture-per-test-case-and-record-it-by-running-the-jobs-own-read)).

`bt-indexer fixture record --block <n> --case <name> --read <job>` writes a fixture from a live node. The reads are `block_state`, `prices`, and `events`, then `epochs`, `baskets`, `identities`, `validators`, and `delegates` as the jobs arrive. The recorder wraps the live source in `Recorder<S: BlockSource>` and runs the same `Chain` read that the test runs, so the fixture holds exactly the requests the test makes, with the arguments each runtime API needs. The recorder always fetches both metadatas of the block, for storage and for runtime APIs, so an upgrade block gets both spec files, even for a read such as `System.Events` that asks only for the storage metadata.

`FixtureSource` answers what `Chain` asks of a live node.

- `Chain::metadata` calls `block_ref(n − 1)` on a cache miss. For a recorded block n, `FixtureSource` answers `BlockRef { number: n − 1, hash: [0; 32], spec: SpecAt { executed_by: e, state: e } }`, where `e` is the fixture's `executed_by`.
- Metadata calls never go in the fixture's `calls`. At an upgrade block the two fetches would collide on one key, because both specs serve V16 with the same argument.
- For paged reads it flattens the recorded pages and cuts them again at the requested size after `start`, so a read returns the same keys at any page size. `with_page_cap` returns at most that many keys a page, as a provider that caps `state_getKeysPaged` does, and a test reads the 400 recorded `Delegates` through pages of 7.
- A node finds a block by the hash a read sends. `FixtureSource` therefore compares the hash of a `storage` or `runtime_api` read with the hash it serves for the block's number, and a read with another hash is an error.

We record at least one block per era for each value a job reads, one before and one after each shape change that `bt-indexer metadata diff` reports. For example, the price has eras at specs 290 (block 5,947,548) and 391 (block 7,782,857), and the basket runtime API dropped `weights` at mainnet spec 464 (block 9,088,597).

Each decoder test loads a fixture, decodes it, and compares the result with an `insta` snapshot. A change in decoded output then appears as a reviewable diff of the snapshot file. Storage bytes decode through `frame-decode` with a `subxt::Metadata` built from the fixture's metadata file, the same path the online decoder takes, because subxt's own storage value type has a `pub(crate)` constructor. Storage and events of block n decode with the metadata of the spec that executed n, and runtime API responses at n with the metadata of n's own state spec ([D6](../decisions.md#d6-decode-storage-and-events-with-the-executing-spec-and-runtime-apis-with-the-blocks-own-spec)).

A survey on 2026-11-12 recorded 35 decode cases. This path decoded all of them offline, across every era of every item, and the 8 upgrade blocks among them decoded with the executing spec's metadata into the shapes that rule predicts. For release 1's window, the executing and state specs' metadatas give equal values for every key of every item at all 10 upgrade blocks of specs 477 to 490.

**Which fixtures release 1 exercises.** Release 1 reads only specs 475 to 490, because its longest window reaches back only to about block 9,260,462 at the head of 9,490,862 on 2026-11-12 ([D3](../decisions.md#d3-set-the-milestone-scope-by-what-release-1-reads)). The fixtures for the older eras (before 261, before 290, 290, 391, 423, and the 441 to 459 basket shape with `weights`) serve release 2, so they stay in the repository.

**What is committed.** A metadata file is about 0.2 to 0.45 MB per spec, 201,451 bytes for spec 219 and 444,782 bytes for the largest, the V16 `490.scale`. Commit metadata only for the specs a test uses. A whole validator snapshot is 56 to 117 MB of state per block, so it is never committed whole. The `validators` decoder test uses a trimmed subset of that state.

The fixtures make decoder tests run offline, in milliseconds, and the same way every time. A test that fetched from a public node would fail when the node was slow or pruned.

In release 2, `fixtures/blocks/` adds recorded blocks with their events, for the `events` job.

### Test the store against a real database

Store tests run real queries against the pinned `timescale/timescaledb:2.31.0-pg17` image. The harness migrates one template database once per test binary. Each test then gets its own database, cloned from that template, so tests run in parallel ([D16](../decisions.md#d16-set-the-stores-rules-for-migrations-writes-and-tests)). A mock database would not catch a wrong index, a TimescaleDB restriction, or a `NUMERIC` conversion error.

| Isolation | Time per test (measured on 2026-11-12) |
|---|---|
| Container per test | 2.84 s, and 3.78 s for four at once |
| Database per test, created and migrated | 103 to 184 ms |
| Database per test, cloned from a migrated template | 28 ms |

The clone keeps the hypertables, the retention jobs and the migration history, and a later `migrate` on it applies nothing. The container starts with `-c timescaledb.max_background_workers=0`, so a scheduled retention run cannot drop back-dated test rows. A test that needs a policy to run calls `CALL run_job(id)`. The flag also keeps the TimescaleDB scheduler from holding a session in the template, which would make the clone fail with SQLSTATE 55006.

The module `db` of the dev-only crate `bt-test-support` (`crates/test-support`) follows these rules. The tests and benchmarks of `bt-store`, `bt-ingest`, `bt-api` and `bt-indexer` take it as a dev-dependency, with the helpers of the ingest tests in `ingest` and of the API tests in `api`.

- It holds one mutex around the clone, because two clones of one template at once fail with the same SQLSTATE 55006.
- With `BT_TEST_DATABASE_URL` set, every test binary uses that server and starts no container. `scripts/test-db.sh` starts one such server for a test run, and `scripts/test-db.sh stop` removes it.
- With the variable unset, each test binary starts its own container with `testcontainers`. The name starts with `bt-test-` and holds the test binary, the process id and a random suffix, so two runs at once never share a name. The container carries the label `bt-test=1`.
- A container held in a static is not removed when the test binary exits. So the binary also starts a detached shell that waits for the binary's process to end, then removes the container. The shell ignores the signals of a Ctrl-C, so it also cleans up after an interrupted or killed run. The container also starts with auto-remove, so it goes away if it stops by itself.
- Each process names its template and its databases after a random run id. Two runs that share a server never touch each other's databases. Each process holds a session advisory lock on its run id for its whole life. At start, a process drops every database of a run whose lock is free, because that run's process has ended. A run takes its lock before it creates a database, so a live run is never swept.
- The crate allows `clippy::unwrap_used` and `clippy::expect_used`, because the clippy settings for tests cover only `#[test]` functions, and a failed step of a test helper should stop the test.
- Tests never reuse a pool that ran migrations, because a failed run keeps its advisory lock on that pool's connection.

### Test the node client against a JSON-RPC server

`FixtureSource` replaces `SubxtSource`, so no test above sends a request. The `crates/chain/tests/node_*.rs` tests test `SubxtSource` itself, and share the helpers of `crates/chain/tests/node/mod.rs`. A JSON-RPC server over WebSocket listens on a loopback port (`crates/chain/tests/jsonrpc/mod.rs`). A test gives it a script per method. Each reply is a result, an error with a code and a message, `null`, or a closed socket. The server keeps every request it received.

Each test connects through `connect`, makes one `BlockSource` call, and asserts three things:

- the `ChainError` variant,
- its disposition,
- the raw requests of the call, in order, and for the reads their parameters, so a read that sent the wrong hash fails.

The cases are a head, a block with and without a spec table, a paged read, a rate limit, an internal error, a pruned state, an unknown block, a `null` hash, header, and `:code` hash, a node whose finalized head is below the block, and a closed socket. The error messages are written by hand after the answers that finding B1 of [improvements](../improvements.md) quotes. No answer of a real node was recorded.

### Test the runner end to end without a node

The `chain` crate exposes a `BlockSource` trait. Production uses the `subxt` implementation. Tests use `FixtureSource`, which serves recorded state, can add latency, and can inject failures.

```rust
pub trait BlockSource: Send + Sync + 'static {
    fn finalized_head(&self) -> impl Future<Output = Result<BlockRef, ChainError>> + Send;
    fn block_ref(&self, number: BlockNumber) -> impl Future<Output = Result<BlockRef, ChainError>> + Send;
    fn runtime_api(&self, at: BlockRef, call: RuntimeCall) -> impl Future<Output = Result<Vec<u8>, ChainError>> + Send;
    fn storage(&self, at: BlockRef, query: StorageQuery) -> impl Future<Output = Result<StoragePage, ChainError>> + Send;
    fn code_hash(&self, n: BlockNumber) -> impl Future<Output = Result<[u8; 32], ChainError>> + Send;
    fn spec(&self, number: BlockNumber) -> impl Future<Output = Result<SpecVersion, ChainError>> + Send;
}

pub struct StoragePage {
    pub entries: Vec<(Vec<u8>, Option<Vec<u8>>)>,
}
```

`code_hash` and `spec` are the two calls of the spec bisection, `state_getStorageHash(":code")` and `state_getRuntimeVersion`. They are trait methods so that `FixtureSource` can serve the bisection too. subxt's `LegacyRpcMethods` has no `state_getStorageHash`, so `SubxtSource` keeps its `RpcClient` and sends the request by name. `code_hash` takes a block number, not a `BlockRef`, so a probe costs two requests.

The methods return `impl Future + Send` instead of using `async fn`. A plain `async fn` in a public trait does not promise that its future is `Send`, so a generic job could not pass it to `tokio::spawn`. The [`Job` trait](03-ingestion.md#run-every-job-on-one-runner) uses the same form. Both traits are used generically, never as `dyn`.

These tests run the real runner against `FixtureSource` and a real database.

- **The same blocks twice.** Run a job over a range, then over the same range again. Every table is identical after the second run.
- **A crash in the middle of a batch.** `FixtureSource` fails on the 300th block of a 500-block batch, after every retry. The process stops with an error. A new run then covers the same range. Every table matches a run that never failed.
- **A writer that fell behind.** One writer of `validators` opens its checkpoint, and a second commits the snapshot of a later block. The first then fails with `StaleCommit`, and the later snapshot stays ([ingestion](03-ingestion.md#one-ingest-process-per-database)).
- **A commit made again.** A writer commits a batch that the checkpoint already holds, as after a lost reply. It succeeds, and its `write` is never called.
- **The ingest lock.** A second lock on one database fails while the first is held, and succeeds once the first connection has closed.
- **A panic in a read.** `FixtureSource` panics on one block. The runner returns an error, not success, and the checkpoint stays before that block.
- **Shutdown while a stage waits.** Cancel the token while the writer holds rows in a batch that waits for more. The test knows the writer holds them once the channel has room for all of them again. The writer returns `Ok`, and the checkpoint includes the rows it held. A cancel that comes before the writer has taken any block from its channel still commits every block in it. A cancel during a read's retry wait, or a commit's, stops the stage at once.
- **Backpressure keeps other jobs running.** See below.

### Prove that a stalled writer does not starve other jobs

Two jobs share the global RPC permits. If one job's writer stalls, its reads must give their permits back, or the other job stops too. Each read runs in its own task for this reason. A read future that sits in a paused `buffered` stream, never polled, keeps its permit.

The test runs on real time. A's writer calls `store.begin()` on the real test database before its `write` reaches the blocked gate, and paused tokio time auto-advances during real I/O. On paused time, a 5 s timeout around a 200 ms socket reply fires after 21 µs of wall time. So the test waits on what the code does, and never on a quiet period or a rate measured over a window. A loaded machine then makes it slower, and never makes it fail.

1. Configure `chain.rpc_max_in_flight = 8`. Give job A a concurrency of 8 and a channel capacity of 8, and job B a concurrency of 4. `FixtureSource` answers every call after 50 ms.
2. Run A with its writer blocked on a `Notify` that never fires. Wait until A has read the 17 blocks it can hold (1 in the stalled batch, 8 in the channel, 1 waiting to be sent, and 7 in `buffered`) and A has no call in flight.
3. Start B, and wait until it has committed 20 blocks.
4. Stop B. Assert that A holds no permit: `permits.available_permits()` equals the total.

Each wait fails the test after 10 s. An earlier version compared B's call rate beside A with its rate alone, over two 2 s windows, and needed a cap above B's rate for the comparison to mean anything. A paused CI runner could fail it.

When you change the test, break it twice and confirm that it fails each time.

- **Remove the `tokio::spawn` once.** A's unpolled reads then hold 6 of the 8 permits, 2 in calls and 4 granted to semaphore waiters that no task polls. A never reaches 0 calls in flight, so step 2 fails, and step 4 would.
- **Hold each permit across the send to the writer once.** A then holds all 8 permits, and B commits nothing, so step 3 fails.

A third test proves the bound on A's reads without a database. It runs the read stage alone on paused time, with a channel that nobody empties, and sleeps an hour. The hour passes only once no task can run, so the count of reads after it is final: the channel's capacity plus the concurrency.

A test that checks only that each channel stays within its capacity cannot fail, because a bounded channel enforces its capacity itself.

### Test the API through the router

API tests build the real router with a test database and send requests with `tower::ServiceExt::oneshot`. No port is opened. An overload test holds every permit of the data routes and checks that a data route answers 503 while `/healthz`, `/readyz` and `/status` still answer ([D25](../decisions.md#d25-shed-load-on-the-compat-routes-and-do-not-rate-limit-or-cache-in-process)). Each test checks the status, the headers, and the body. Response bodies are `insta` JSON snapshots. Error tests check that each failure in the [middleware table](06-error-handling.md#map-every-middleware-failure-to-apierror) returns a problem body with the right status.

<a id="port-the-squids-golden-tests"></a>

### Pin each route's rules with a router test

`crates/api/tests/v1/` holds the router tests of the data routes. Most tests seed rows in their own test database, send a request through the router, and assert the status, the headers, and the exact body. Each test's name states the rule it checks. Together they cover these rules.

- `/v1/subnets` compares each subnet at the tip with its row a day before, prints every number as [analytics](08-analytics.md#pools) defines, serves `null` for a subnet with no day-ago row beside one that has it, and answers an empty `data` for an empty table. Two tests read the query plan. The day-ago row comes through the primary key, and the read touches no chunk that the compression policy compressed.
- `/v1/validators` lists the validators by their stored rank and leaves out a stake of 0. The store tests check that a snapshot ranks by stake and breaks a tie by hotkey, and that migration `0013` ranks the rows a database held.
- The lists follow `next_cursor` to the last page, through a tie of equal stakes, with 100 rows by default and 1,000 at most. A `limit` outside that, a cursor of another route, and a `min_stake_rao` that is not a number answer 400. A cursor continues at the next rank of a newer snapshot. Each page and each filter has an `ETag` of its own.
- `/v1/subnets/{netuid}` and `/v1/validators/{hotkey}` answer one row of their list, and 404 for an item that does not exist.
- `/v1/subnets` gives each subnet the identity its owner set, with null for a field that was never set and a null `identity` for a subnet with none. It does not list an identity whose netuid has no pool. While the database is down it answers 503 without `Cache-Control`.
- The stake routes serve a null APY below 10 epochs, a null gross APY at a take of 100 %, 0 for no dividend on a measurable subnet, and the root APR with a null gross APY at netuid 0. They order by stake and then by hotkey or netuid, and drop a stake of 0. They answer 404 for a netuid or a hotkey whose own route answers 404, an empty `data` for a subnet or a validator with no stake, and 400 for a hotkey that is not an SS58 prefix-42 address.
- Every list is an object with `data`, `as_of`, and `next_cursor`. `as_of` names each job the answer reads with its block and time, takes the oldest of them, and is `null` for a job that has committed no block.
- The stake windows end at the `epochs` and `baskets` checkpoints, and rows newer than a checkpoint do not count. The seeds sit relative to the checkpoints' `last_block_ts`, because the APY windows anchor there.
- `stake_apys_equal_the_domain_values_of_the_same_rows` checks that the sums the `epochs` job stores give the same APYs as the functions of `bt-domain` on the same rows, and `stake_yields_follow_the_window_as_old_epochs_leave_it` checks the same while epochs leave the 30 days ([D36](../decisions.md#d36-sum-the-apy-and-apr-terms-in-sql), [D48](../decisions.md#d48-store-the-sums-behind-an-epoch-apy-and-bring-them-up-to-date-in-every-commit-of-the-epochs-job)).

`openapi_is_current` in `crates/api/src/openapi.rs` fails when the committed `openapi.json` differs from the document that the handlers generate. `crates/api/tests/v1/document.rs` checks the answers of every route, the failures included, against that document, with every object schema closed, so a body that differs from its schema by one key fails ([API](05-api.md#describe-the-api-with-openapi)). CI also lints the committed file with Redocly from `tools/openapi/`.

### Check the analytics against the chain

- `weighted_stake` for a sample of 20 validators, recomputed from storage at a recorded block, matches the `validator` row to the rao.
- In release 2, the slippage port matches `sim_swap` results to the rao, as [analytics](08-analytics.md#slippage-quote) describes.
- In release 2, the folded positions for a sample of 100 coldkeys match `get_stake_info_for_coldkeys` at a recorded block.

### Benchmark the hot paths

`criterion` benchmarks cover decoding one `TotalHotkeyAlpha` page, building the `/v1/subnets` response for 128 subnets, writing a 500-block batch of `subnet_price` rows to a test database, and the expensive data routes through the router on the rows of `scripts/load-seed.sql`, whose largest subnet holds 598,000 `epoch_dividend` rows in 30 days. Run them with `--profile perf`, which builds into `target/perf`. The README reports the numbers along with the machine they ran on. CI builds the benchmarks with `--profile perf` and runs none, so they keep compiling. Compare results only on the same machine.

## CI checks every pull request

GitHub Actions runs `.github/workflows/ci.yml` on each pull request and each push to `master`. A pull request merges only when every job passes.

| Job | Commands |
|---|---|
| `lint` | `cargo fmt --all --check`, then `cargo clippy --workspace --all-targets --locked -- -D warnings`, then `cargo doc --workspace --no-deps --locked` with `RUSTDOCFLAGS="-D warnings"`. Each `ChainError` variant that carries a `subxt::Error` boxes it, because it is 240 bytes by value and would otherwise trip `clippy::result_large_err` ([D22](../decisions.md#d22-classify-chain-errors-by-what-the-node-sends-and-bound-the-clients-waits-with-our-own-timeouts)) |
| `test` | `cargo test --workspace --locked`, against the one TimescaleDB server that `scripts/test-db.sh` starts. Then `cargo sqlx prepare --workspace --check -- --all-targets --locked`, against a database that the migrations built |
| `coverage` | `cargo llvm-cov --workspace --locked --no-report`, which runs the same tests with coverage instrumentation against a test server of its own. Then `cargo llvm-cov report --summary-only`, whose table goes into the job summary. No number fails the job |
| `bench` | `cargo bench --workspace --profile perf --no-run --locked`, which builds every benchmark and runs none |
| `deny` | `cargo deny --locked check`, with the policy of `deny.toml`: every RustSec advisory and yanked version fails, a licence outside its list fails, a crate from outside crates.io fails, and a duplicate version only warns. Then `cargo machete`, which fails on a dependency that a manifest names and no source file uses |
| `deploy` | `promtool test rules` on `deploy/prometheus/alerts.test.yaml`, with the Prometheus image that compose pins. Then `scripts/check-runbook.sh`, which fails when an alert of `alerts.yaml` has no `###` section of its name in `docs/operations.md`, or when its `runbook_url` does not link to that section. Then Redocly from `tools/openapi` lints the committed `openapi.json` |
| `image` | `scripts/smoke.sh`, which builds the image through `deploy/compose.yaml`, starts `db`, `migrate` and `api` with passwords made for the run, and passes when `bt-indexer --version` names the commit and `/healthz` and `/v1/subnets` answer 200 |

`--locked` fails a build whose `Cargo.lock` does not match the manifests. The workflow may only read the repository, through `permissions: contents: read`. Each action is pinned by its commit, with the release tag in a comment, and `.github/dependabot.yml` proposes updates to the actions, the crates, and the Redocly package. A newer push to a pull request cancels the run of the older one. Each job has a time limit.

`SQLX_OFFLINE=true` makes the build use the committed `.sqlx/` query data. The `test` and `coverage` jobs each start a test database server, and the `image` job starts the `db` service of compose.

The workspace sets lints once in `Cargo.toml` under `[workspace.lints]`. Each crate has `[lints] workspace = true`. [Error handling](06-error-handling.md#do-not-panic-in-library-code) lists the Clippy lints. The workspace also sets `unsafe_code = "forbid"`, `missing_docs = "warn"` for public items, and `unreachable_pub = "warn"`, so an item that no other crate can reach is `pub(crate)` or private. CI turns each warning into an error. An item stays `pub` only when another crate, or a test or a benchmark of its own crate, uses it ([D82](../decisions.md#d82-make-an-item-public-only-where-another-crate-uses-it)). `epoch_sums`, `root_window`, `EpochYield` and `BasketPoint`, which compute in Rust what the store computes in SQL, live in `bt_test_support::apy`, which only tests name.

## Configuration

`figment` reads configuration in this order. A later source overrides an earlier one.

1. Defaults compiled into the binary.
2. `config/default.toml`.
3. The file in `BT_CONFIG`, if set.
4. Environment variables with the prefix `BT_`, where `__` separates levels. `BT_CHAIN__URLS` sets `chain.urls`, and `BT_DATABASE__URL` sets `database.url`.

`chain.urls` holds exactly one URL, as a bare string or a list of one, so `BT_CHAIN__URLS=wss://...` loads. A string is split on commas, and a value with two or more URLs fails at load with a message that says failover does not exist yet. A test loads the bare form, and a test reads that message. Config tests use `figment::Jail`, never `std::env::set_var`, which is `unsafe` in edition 2024 and so forbidden by `unsafe_code = "forbid"`. `load()` boxes the figment error, which would otherwise trip `clippy::result_large_err` ([D30](../decisions.md#d30-read-the-node-urls-the-database-url-and-the-api-address-from-config)).

The result deserializes into one `Config` struct with typed fields, such as `Url`, `Duration`, and `NonZeroU32`. Before that, the load checks every key against the list of keys and their ranges ([D78](../decisions.md#d78-refuse-a-key-the-binary-does-not-read-and-a-count-or-a-time-outside-its-range)). For an unknown key, a value outside its range, or an invalid value, the binary prints a message that names the key and exits with code 78, before any job starts ([D79](../decisions.md#d79-give-each-kind-of-failure-its-own-exit-code)). Jobs receive their part of the struct and never read the environment.

Secrets come only from environment variables. The database URL holds the password and the node URL holds the key, so `chain.urls` and `database.url` are both secrets. `Config` wraps them in `secrecy::SecretString`, so they never appear in `Debug` output or logs. A `chain.urls` held as `Url` would print `apikey=` in its `Debug` output.

## Build and deploy

### Build a small image

The `Dockerfile` at the repository root builds the image in three stages ([D92](../decisions.md#d92-build-the-image-from-a-listed-context-and-give-it-the-commit-as-an-argument)).

1. `cargo-chef` computes the dependency recipe.
2. The builder compiles the dependencies from the recipe, then compiles the workspace with `SQLX_OFFLINE=true`. A code change then rebuilds only our crates.
3. The runtime stage copies the binary into `gcr.io/distroless/cc-debian12` and runs as the user `nonroot`. That image has CA certificates, and no shell, no package manager and no compiler.

Both base images are pinned by digest. The builder's tag is the toolchain of `rust-toolchain.toml`.

`.dockerignore` keeps everything out of the build context and then lists what the binary compiles from: the manifests, `Cargo.lock`, `.cargo`, `.sqlx`, `crates`, `config/default.toml`, `openapi.json`, and `fixtures/specs.csv`, which `bt-chain` embeds. `.env` and `target/` never reach the builder.

The context has no `.git`, so the build argument `BT_GIT_COMMIT` gives the binary its commit. Without it, `bt-indexer --version` prints `commit unknown`.

```sh
docker build --build-arg BT_GIT_COMMIT="$(git rev-parse --short=12 HEAD)" -t bt-indexer .
```

The image has one entry point, `bt-indexer`. The subcommand selects the role.

### Run everything with Docker Compose

`deploy/compose.yaml` starts the full stack for a demo, for local development, or for a small deployment ([D93](../decisions.md#d93-run-the-indexer-in-compose-and-scrape-it-there)).

| Service | Image | Port |
|---|---|---|
| `db` | `timescale/timescaledb:2.31.0-pg17`, pinned as `timescale/timescaledb@sha256:b56a3f51991df1f79d0c1a0841cad5c5fa8058fdd6a3ee6886394a6d4c174538` | 5432 inside, published at `127.0.0.1:55432` |
| `migrate` | `bt-indexer migrate` | none. It runs once, then exits |
| `ingest` | `bt-indexer ingest` | 9100 for metrics, not published |
| `api` | `bt-indexer serve` | 8080 for the API, published at `127.0.0.1:8080`. 9101 for metrics, not published |
| `postgres-exporter` | `prometheuscommunity/postgres-exporter` | 9187, not published |
| `prometheus` | `prom/prometheus` | 9090 |
| `grafana` | `grafana/grafana` | 3000 |

`migrate`, `ingest` and `api` run the one image `bt-indexer`, which compose builds from the repository when it is missing. `ingest` and `api` start only after `migrate` has exited with code 0, through `service_completed_successfully`. `migrate` runs again on every `up`, and does nothing when the database is up to date.

Every listener of the binary defaults to loopback, so the two services set `BT_API__LISTEN_ADDR=0.0.0.0:8080` and `BT_TELEMETRY__METRICS_ADDR=0.0.0.0:9100` or `0.0.0.0:9101`, which the other containers reach ([D61](../decisions.md#d61-bind-to-loopback-by-default-allow-only-get-and-head-in-cors-and-leave-the-per-client-limit-to-the-proxy)). The host publishes only the API, and only on `PUBLISH_ADDR`.

The `db` service sets `POSTGRES_USER` and `POSTGRES_DB` to `bt`. `bt` is the superuser, and only the setup uses it. It publishes port 55432 by default, because port 5432 on a development machine is often taken.

Every service but `migrate` has `restart: unless-stopped`. `db`, `prometheus` and `grafana` have a healthcheck, and `grafana` starts once `prometheus` is healthy. The image of the indexer has no shell and no HTTP client, so `ingest` and `api` have no healthcheck. Prometheus scrapes them, and `IndexerDown` and `ApiNotReady` fire when one stops answering. Both get 40 s to stop, which is longer than `shutdown_timeout`.

Each published port is on `PUBLISH_ADDR`, which is `127.0.0.1` by default, and `DB_PORT`, `API_PORT`, `PROMETHEUS_PORT` and `GRAFANA_PORT` change the host ports. `db` has 1 GB of shared memory, because a parallel statement takes dynamic shared memory from `/dev/shm`, and the 64 MB that Docker gives by default ran out ([D36](../decisions.md#d36-sum-the-apy-and-apr-terms-in-sql)). Prometheus may use 1 GB of memory, Grafana 512 MB, and the exporter 128 MB. `db` has no memory limit, because the image sizes `shared_buffers` from the memory it sees on the first start of its volume, and a later limit below that can get the server killed.

No password is in the file. Compose reads `BT_CHAIN__URLS`, `DB_SUPERUSER_PASSWORD`, `DB_WRITER_PASSWORD`, `DB_READER_PASSWORD` and `GRAFANA_ADMIN_PASSWORD` from the environment or from `.env`, which git ignores and `.env.example` lists, and refuses to start while one is empty. It builds the two database URLs of the services from the role passwords, so a password must need no escaping in a URL. Without `--env-file`, compose looks for `.env` in `deploy/`, beside the compose file. `sqlx::query!` reads `DATABASE_URL`, not `BT_DATABASE__URL`, so a build on the host that checks queries online also needs `export DATABASE_URL=$BT_DATABASE__URL`.

The database has the two roles of [storage](04-storage.md#connect-as-a-writer-and-a-reader). On its first start the `db` service runs `deploy/roles.sql` through `deploy/initdb/roles.sh`, which creates `bt_writer` and `bt_reader`. `migrate` and `ingest` connect as `bt_writer` with `database.url`. `api` has only `database.read_url` and connects as `bt_reader`. `ingest` has that URL too, for `docker compose exec ingest bt-indexer status`. `postgres-exporter` also connects as `bt_reader`, with its `wal` collector off, because the reader may not list the WAL directory. It also runs the custom queries of `deploy/postgres-exporter/queries.yaml`, which compose mounts and names with `--extend.query-path`, for the hypertable size and compression panels ([observability](07-observability.md#hypertables)). v0.21.1 logs that flag as deprecated and still runs the queries.

The node is not part of the stack. `BT_CHAIN__URLS` points at an archive node. Compose passes `BT_JOBS__<NAME>__START` on to `ingest` for each of the five jobs when it is set. Prometheus scrapes `ingest` as job `bt-ingest` and `api` as job `bt-api`, the names the [alerts](07-observability.md#alert-on-symptoms) use, and the exporter as job `postgres`.

`docker compose up` with a node URL brings up a working indexer, the API on `localhost:8080`, and dashboards on `localhost:3000`. `docker compose exec ingest bt-indexer status --watch` then shows each job's block, mode, and ETA.

## Release

[Plan step 61](../plan/08-ship.md#step-61-chorerelease-tag-v010-with-a-generated-changelog) added the release workflow. No tag and no release exist yet, so the workflow has not run. [Cut a release](../operations.md#cut-a-release) gives the steps.

- Versions follow SemVer. The version is `version` under `[workspace.package]` in `Cargo.toml`, and a tag is that version with a `v` in front.
- `git-cliff` writes `CHANGELOG.md` from the Conventional Commit subjects, with `cliff.toml`. It groups them by type, and inside a type by scope. It leaves out every subject that is not a Conventional Commit, which today is only the merge commits.
- `.github/workflows/release.yml` runs on a push of a `v*` tag. It refuses a tag that does not match the version in `Cargo.toml`, and a version that `CHANGELOG.md` has no section for. It builds the image from the `Dockerfile` with the tagged commit, pushes it to GitHub Container Registry as `ghcr.io/urbanwill/rust-bittensor-indexer:<version>`, and then publishes a GitHub release for the tag.
- The release notes are the tag's section of the changelog and one sentence that names the highest runtime spec with decoder fixtures, the highest `<spec>.scale` in `fixtures/metadata/`. A chain upgrade beyond that spec needs a run of `bt-indexer metadata diff` before the next deploy.
