# Ingestion

This document describes how data moves from the node into the database. Every job, in both releases, runs on one runner. The document covers that runner, how an operator sees where each job is, how a slow stage pushes back, how a restart continues where the last run stopped, and how release 2 keeps positions correct.

## Run every job on one runner

A job turns a block into rows. The price reader, the validator snapshot, and release 2's event decoder all have that shape, so one runner drives every job.

| Job (`worker` label) | Release | Schedule | Keeps | Default start | Writes |
|---|---|---|---|---|---|
| `prices` | 1 | every block | a history | `window:2d`. `full` in release 2 | `subnet_price` |
| `validators` | 1 | every 100 blocks | its newest snapshot | `head` | `validator`, `validator_subnet` |
| `epochs` | 1 | every block | a history | `window:31d` | `subnet_epoch`, `epoch_dividend`, `subnet`, `stake_yield`, `yield_span` |
| `baskets` | 1 | every 500 blocks, from spec 441 | a history | `window:31d` | `basket_snapshot` |
| `identities` | 1 | every 100 blocks | its newest snapshot | `head` | `subnet_identity` |
| `events` | 2 | every block | a history | `full` | `block`, `staking_action`, `transfer`, `basket_flow`, `position_event` |
| `subnets` | 2 | every 100 blocks | a history | `full` | `subnet_snapshot` |

[Chain data](02-chain-data.md#read-this-chain-state-in-release-1) lists what each release 1 job reads, and [subnet snapshots](02-chain-data.md#read-subnet-snapshots-in-release-2) what `subnets` reads. Release 2 adds two workers that are not jobs, the position folder and the reconciler. [Correct positions from chain state](#correct-positions-from-chain-state) describes them.

The start in the table is the default of `jobs.<name>.start`. [Start each job where its setting says](#start-each-job-where-its-setting-says) gives the other values and what a changed value does.

```rust
pub trait Job: Send + Sync + 'static {
    const NAME: &'static str;
    type Rows: Send + Sync + 'static;
    const HISTORY_TABLE: Option<&'static str> = None;
    fn schedule(&self) -> Schedule;
    fn keeps(&self) -> Keeps;
    fn read<S: BlockSource>(&self, chain: &Chain<S>, at: BlockRef) -> impl Future<Output = Result<Self::Rows, ChainError>> + Send;
    fn block(rows: &Self::Rows) -> (BlockNumber, Timestamp);
    fn write(&self, tx: &mut PgTransaction<'_>, batch: &[Self::Rows]) -> impl Future<Output = Result<(), StoreError>> + Send;
}

pub enum Schedule {
    EveryBlock,
    Every(NonZeroU32),
}

pub enum Keeps {
    History,
    Snapshot,
}
```

`read` talks only to the node, and `write` talks only to the database, so no transaction stays open across a node call. These signatures are those of `bt-ingest` ([D18](../decisions.md#d18-give-every-job-one-trait-and-build-the-runner-from-a-spawned-read-stage-and-a-batching-writer)). The reasons for each bound follow.

- `read` is generic over `S: BlockSource`, so the runner tests drive it with a fake source and the product with the real one.
- `write` takes the whole batch, because the writer issues one `UNNEST` per table per batch.
- `block_ts` gives the writer the time of a block, so it can set `checkpoint.last_block_ts` from the batch's last rows.
- `Rows` is `Sync`, because the writer task holds `&[Rows]` across `write().await`. With `Send + 'static` alone, spawning the writer fails to compile.
- `Every` holds a `NonZeroU32`, because the runner computes `head % k`, and `Every(0)` would divide by zero.

The runner is generic over `J: Job` and `S: BlockSource`, and `main` spawns one runner per concrete job. Jobs with different `Rows` types therefore run side by side in one supervisor.

### Read in order, write in one place

The runner for a job has two stages, the reads and one writer.

```mermaid
flowchart LR
    head[(chain_head watch)] --> plan["stream::iter(next..=target)<br/>.filter(schedule)"]
    plan --> reads["spawned reads<br/>.buffered(concurrency)"]
    reads -- bounded mpsc --> wr[Writer]
    wr --> db[(PostgreSQL)]
    reads <--> node[(Node)]
```

1. **Plan.** The runner builds `stream::iter(next..=target).filter(|b| schedule.selects(b))`, where `next` is the checkpoint plus one and `target` is the finalized head. When the stream ends, the runner waits on the head `watch` channel and builds the next range.
2. **Read.** Each selected block becomes its own task, and `.buffered(concurrency)` returns the results in block order.
3. **Write.** One bounded `tokio::sync::mpsc` channel carries `ToWriter::Rows(rows)` to the writer task, which asks `Job::block` for the block and its time, so a block's number travels once, and `ToWriter::End` after the last block of the range. The writer groups blocks into a batch and commits it.

```rust
pub fn spawn_read<J: Job, S: BlockSource>(job: Arc<J>, chain: Arc<Chain<S>>, n: BlockNumber)
    -> AbortOnDropHandle<Result<J::Rows, ChainError>> {
    AbortOnDropHandle::new(tokio::spawn(async move {
        let at = chain.block_ref(n).await?;
        job.read(&chain, at).await
    }))
}
```

The read stage calls `spawn_read` with `Arc` clones of the job and the chain. Three parts of this shape matter.

- **The spawn.** Without it, a `buffered` stream that the runner stops polling keeps its unfinished futures, and they keep RPC permits. In a test of two jobs sharing 8 permits, A held 6 of them that way, and B fell to 50% of the rate it had alone. With the spawn, each read runs to the end and releases its permits even while the writer is full, and B runs at 100%.
- **`Arc` and `async move`.** `tokio::spawn(job.read(chain, at))` does not compile, because the future borrows `&self` and `&chain` and so is not `'static`. Moving the `Arc`s into an `async move` block puts the borrows inside the task's own future.
- **`AbortOnDropHandle`.** A plain `JoinHandle` detaches its task on drop. A read stage that stops on cancel or on an error would leave its reads running and holding permits. `tokio_util::task::AbortOnDropHandle` (tokio-util feature `rt`) aborts the task instead. After a shutdown, no call is in flight and every permit is free.

If profiling shows that decoding limits the `events` job, it runs the decode on `spawn_blocking` inside the same ordered stream. It never adds a second pipeline.

### Write each batch in one transaction

The writer flushes when the batch holds `batch_blocks` blocks or when `batch_max_wait` passes, whichever comes first. It runs this sequence for each batch.

1. Begin a transaction.
2. Lock the job's `checkpoint` row with `SELECT last_block ... FOR UPDATE`, and compare it with the last block of the batch. [One ingest process per database](#one-ingest-process-per-database) gives the three outcomes.
3. Update the job's `checkpoint` row to the last block of the batch, with `WHERE last_block < $new`. `last_block_ts` comes from `J::block_ts` on the batch's last rows.
4. Call `job.write(&mut tx, &batch)`. It inserts each table's rows with one `INSERT ... SELECT * FROM UNNEST(...)` statement per table. Each insert ends with `ON CONFLICT DO NOTHING` on the natural key. `validators` and `identities` instead write only the rows that changed and delete the rows that vanished, so `updated_block` keeps its meaning. `epochs` then brings the sums behind the epoch APYs up to the checkpoint ([storage](04-storage.md#stake-yields)). The checkpoint moves before this step so that `write` can read where the job's history starts and ends, in the same row the API reads.
5. Commit.

A batch with no rows never begins a transaction.

If the process dies before the commit, the database keeps neither the rows nor the new checkpoint. The next run reads the same blocks again and writes the same rows. If the process dies after the commit, the next run starts after the batch. Either way, the database ends in the same state.

`UNNEST` sends a batch as one array per column, so one round trip writes the whole batch. One function per table, such as `fn columns(rows: &[StakingActionRow]) -> StakingActionCols`, builds all of that table's arrays. `query!` cannot check which array goes to which column when two columns share a type, such as `coldkey` and `hotkey`. A round-trip test per batch table, with a distinct value in every column, catches a swap. `UNNEST` also accepts arrays of unequal length, and a `NULL` then reaches the column, which a nullable column takes silently. So each column builder asserts that its arrays have equal lengths. [Storage](04-storage.md#write-batches-with-unnest) gives the rule.

### One ingest process per database

A job's rows are safe only while one process writes them. The append tables take the same block twice, because their inserts end with `ON CONFLICT DO NOTHING`. `validators` and `identities` replace what is stored with what the batch holds. A second process that is behind would put an older validator set over a newer one, while the checkpoint stays at the newer block. A rolling deploy, a second `docker compose up`, and a manual `bt-indexer ingest` each start a second process. Two guards keep that from happening ([D41](../decisions.md#d41-allow-one-ingest-process-per-database-and-fail-a-commit-that-is-behind-its-checkpoint)).

**The ingest lock.** `bt-indexer ingest` takes a PostgreSQL session advisory lock before it reads or writes anything else, with `pg_try_advisory_lock`. The key is the constant `INGEST_LOCK_KEY` in `crates/store/src/lock.rs`, the bytes of `btingest` as a `BIGINT`. PostgreSQL scopes the key to the database, so two databases on one server do not share a lock.

- The lock lives on a connection of its own, `IngestLock`, which the process holds until it exits. It is not a connection of the pool. A pool closes and reopens its connections, and a session lock ends with its connection.
- When another session holds the lock, the process does not wait. It exits with code 1 and the message ``another `bt-indexer ingest` is running against this database. One database takes one ingest process``.
- The server frees the lock when the connection ends. A process that crashes or is killed therefore leaves no lock behind, and the next start takes it.
- `serve`, `status`, and `migrate` take no lock.

**The check in the commit.** The lock is a session lock, so it holds only while its connection lives. If that connection drops and the process keeps running, a second process can start. The commit therefore checks for itself. Its first statement locks the job's `checkpoint` row with `FOR UPDATE` and reads `last_block`. `lock_checkpoint` in `crates/store/src/checkpoint.rs` compares it with the last block of the batch.

| Stored `last_block` | Meaning | What the commit does |
|---|---|---|
| Below the batch's last block | The batch is new | Writes the rows, moves the checkpoint, commits |
| Equal to the batch's last block | An earlier attempt committed this batch, and its reply was lost | Writes nothing, rolls back, and succeeds |
| Above the batch's last block | Another process has committed newer blocks | Fails with `StoreError::StaleCommit`, which stops the process |
| No row | The job never opened its checkpoint | Fails with `StoreError::NotFound`, which stops the process |

The row lock makes a second commit of the same job wait until the first ends. The second then compares with the row the first left, so two commits cannot both pass the check. `lock_checkpoint` returns a `LockedCheckpoint`, and only that value can move the row, so no code path moves a checkpoint without the check.

A replay still converges. A run that restarts reads on from the stored checkpoint, so its batches end above it. A batch that an earlier attempt committed ends exactly at it.

### Start each job where its setting says

`jobs.<name>.start` says where a job starts the first time it runs. `jobs.<name>.enabled` says whether `ingest` runs the job at all ([D45](../decisions.md#d45-configure-each-jobs-start-store-the-setting-with-the-checkpoint-and-find-a-window-by-chain-time)).

| Value | The job starts at |
|---|---|
| `head` | The newest block its schedule selects at or below the finalized head |
| `block:<number>` | That block, or the first block after it that the schedule selects |
| `window:<duration>` | The first block whose chain time is at most that long before the time of the head. The duration is a whole number and one unit of `s`, `m`, `h`, or `d`, such as `31d` |
| `full` | The first block the job can read. That is block 4,920,350, the first dTAO block, or the job's spec floor |

The job stores the block as `start_block` in its `checkpoint` row, and the setting as `start_setting`. The first row holds `last_block = start_block − 1`, the block its reads go on after, `NULL` in `last_block_ts` and `target_block`, and `blocks_per_sec = 0`, and it is inserted with `ON CONFLICT (worker) DO NOTHING` ([D16](../decisions.md#d16-set-the-stores-rules-for-migrations-writes-and-tests)).

A job keeps a history or a snapshot, and `Job::keeps` says which.

- A job that keeps a history reads every scheduled block after its checkpoint, so its start decides how much it backfills.
- A job that keeps a snapshot reads only the newest scheduled block at or below the finalized head. It never backfills. After a long stop it skips straight to the newest scheduled block. Its start is always `head`, and any other value is an error when the settings load.

Block 4,920,350 is the upgrade block of spec 233. Its state reports 233, but spec 219 executed it, so its events decode with 219's metadata. Its storage is still in the old layout, and the dTAO items have no keys until 4,920,351 ([D6](../decisions.md#d6-decode-storage-and-events-with-the-executing-spec-and-runtime-apis-with-the-blocks-own-spec)).

**A window is found by chain time.** `Chain::first_block_of_window` reads the time of the head and then searches for the first block inside the window. Each probe reads `Timestamp.Now` at one block. The first probe is the block that 12 s a block would give. Each later probe takes the block time between the last two blocks it read. After 6 probes the search halves what is left, so it always ends.

| Chain | Probes for a window of 31 days |
|---|---|
| A block every 12 s | 2 |
| One slot in 200 missed | 4 |
| A halt of 3 days inside the window | 4 |
| Any chain | At most `6 + ⌈log2(head − first readable block + 1)⌉`, which is 29 at block 9,700,000 |

A probe is 2 node requests, `chain_getBlockHash` and `state_queryStorageAt`. The time of the head is 1 more. The first read with a spec whose metadata is not stored fetches it in 5 more requests: the parent's hash, two runtime API calls, and the hash and the spec of the block, which check that the metadata is that of the spec. So the three default windows of a new database cost 20 to 40 requests in all, once. The search reads no block far below the window, so a node that keeps 40 days of state can serve a window of 31 days. A node that keeps no old state fails the search with `StatePruned`, whose message names the block. A window start needs archive state, and so does the backfill that follows it. On such a node, set the start to `head`.

The old rule was `head − d × 7,200 − 7,200` blocks: 12 s a block, and one day of blocks as a margin. The margin made a start of `0s` begin a day back, and the true block time decided how much of the margin was left.

**A changed setting stops the start.** A later run compares `jobs.<name>.start` with the row's `start_setting`. It compares the settings and not the blocks, because `head` and `window` give a new block at every start. Two spellings of one window, such as `window:2d` and `window:48h`, are the same setting. When they differ, `ingest` exits with an error that names the job and both settings, and says the two ways on. The operator sets the key back, or stops `ingest` and runs `bt-indexer checkpoint reset <job> --yes`. A row from before the column holds no setting. It takes the configured one, logs that it did, and keeps its `start_block`.

**A start past the retention is refused.** `prices`, `epochs`, and `baskets` each name the hypertable that holds their history. `ingest` reads that table's retention policy at every start. `full` is refused while the table has a policy. A window longer than the policy is refused. A `block:` start is refused when the chain time from that block to the head is longer than the policy, which costs 3 node requests on the job's first run. Without the check, the backfill would read blocks whose rows the policy drops. `block:<number>` below the first block the job can read is refused too.

A job whose schedule starts at a spec, such as `baskets` at spec 441, never starts below the first block that spec executes. `Schedule` cannot say "from spec 441", so the start carries the floor. Spec 441's upgrade block is 8,765,683, and the floor is 8,765,684, the block after it. The basket runtime API runs at the upgrade block itself, because the node runs the new code there ([D6](../decisions.md#d6-decode-storage-and-events-with-the-executing-spec-and-runtime-apis-with-the-blocks-own-spec)). But `BasketRate` is storage, read with the executing spec, and at 8,765,683 that is 440, which does not declare it. The floor comes from the `VersionTable`, through `basket_floor(&VersionTable)`. It does not bind for the default window today, which starts later.

**A job that is turned off does not start.** `ingest` writes `jobs.<name>.enabled` for every job to the `job` table at each start. `serve` and `bt-indexer status` do not load the settings of `ingest`, so they read that table. A job that is off is not counted by `/readyz`, and `status` and `GET /status` show it as disabled. Its checkpoint row, if it has one, stays where the job stopped. The gap check runs only while `prices` is on.

Windowed tables also have a retention policy, so rows older than the window plus 2 days, counted back from the chain time of the job's last commit, are dropped. [Storage](04-storage.md#drop-old-chunks-by-the-chain-time-of-each-job) gives the policies.

### Change where a job goes on from

Three subcommands read and change checkpoint rows, so that no operator writes SQL.

| Command | What it does |
|---|---|
| `bt-indexer checkpoint show` | Prints every row, with its start setting, start block, start time, last block, last time, and mode |
| `bt-indexer checkpoint reset <job> --yes` | Deletes the job's row. The next `ingest` creates it again from `jobs.<job>.start` |
| `bt-indexer checkpoint set <job> <block> --yes` | Moves the job's `last_block` back to `<block>`. The next `ingest` reads the job again from the block after it |

`reset` and `set` change a row that a running `ingest` holds in memory, and a commit of that process would fail on the changed row. Each therefore takes the [ingest lock](#one-ingest-process-per-database) first, and refuses while an `ingest` holds it. Without `--yes`, each prints what it would do, changes nothing, and exits with code 1.

`reset` keeps the rows the job stored. Each row is a fact about one block, and it stays true. No reader treats a row outside the job's new history as part of it. The span of a yield starts no earlier than the new `start_block_ts`, the gap check counts from the new `start_block`, and a snapshot table is replaced by the next snapshot. A new backfill writes over the rows it meets with `ON CONFLICT DO NOTHING`. The retention policy drops the rest. Deleting them would also need a rule for `subnet`, which `epochs` writes and every route reads.

`set` only moves a job back, and only inside its history: `<block>` is below `last_block` and not below `start_block − 1`. A move forward would leave blocks unread inside the history, and a yield would count them as blocks that earned nothing. To start at a later or an earlier block, set `jobs.<job>.start` to `block:<number>` and run `reset`. The time of `<block>` is not stored, so `set` clears `last_block_ts`. A yield that takes its time from the job is `null` until the first commit of the next run, which takes seconds.

### Switch each job between backfill and live settings

Each job has its own mode, which `mode(schedule, last_block, head)` in `bt-domain` derives and nothing stores. A job is in `backfill` while `last_block < newest_scheduled(schedule, head − 50)`, and in `live` otherwise. The 50 blocks are `BEHIND_BLOCKS`, the one rule for a job that is behind: it picks the settings below, and `/readyz` fails a job in `backfill` ([D70](../decisions.md#d70-derive-a-jobs-mode-and-use-one-rule-for-a-job-that-is-behind)). Once a job catches up, its writer logs the switch to `live` once. A job that falls behind switches back to `backfill`. The test uses the schedule for the same reason readiness does ([D20](../decisions.md#d20-measure-lag-and-readiness-against-the-schedule)). A 100-block job whose lag jumps to 100 at each new scheduled block is not behind. It stays live only if each snapshot commits within 50 blocks, about 600 s. A `validators` snapshot took 131 s at 8 in flight and 451 s at 1.

The read stage derives the mode from the last block it read and the newest head when it builds a range, and the writer from the last block it committed and the head at that commit. The first batch of a run takes the mode of the checkpoint's last block against the head when the first block arrives.

| Setting | Backfill | Live |
|---|---|---|
| `concurrency`, in blocks read at once | 8 | 4 |
| `batch_blocks` | 500 | 1 |
| `batch_max_wait` | 5 s | 0 |

The backfill `concurrency` is 8 because the measured costs below ran at 8 in flight, and because the rate cap, not the block count, bounds the node load ([D23](../decisions.md#d23-cap-the-call-rate-with-a-one-token-bucket-not-only-the-calls-in-flight)). Change these only after the dashboard shows which stage limits throughput. [Observability](07-observability.md#find-the-slow-stage) gives the rule.

### Bound every call with a timeout, a rate cap, and a permit

- **Timeout.** Every node request runs inside `tokio::time::timeout(chain.rpc_timeout, request)`, default 90 s ([D65](../decisions.md#d65-gate-each-node-request-not-each-call)), because one `get_all_validator_baskets` call takes 8.7 to 33.5 s, depending on node load. The timeout covers the call only. The wait for a permit and a rate token is outside it and has no limit, and `bt_rpc_permit_wait_seconds` shows it. That keeps a cap far below demand from stopping the process. At a cap of 1 with 8 reads, a timeout that also covered the wait timed out 23 of 31 attempts, against 0 of 85 with the timeout around the call only ([D23](../decisions.md#d23-cap-the-call-rate-with-a-one-token-bucket-not-only-the-calls-in-flight)). A timeout becomes `ChainError::Timeout`, which retries. Without it, a hung call holds its permit forever and never reaches the latency histogram. The reconnecting client also queues a call made while the socket is down, so during an outage only this timeout ends the call. The client has its own `request_timeout`, 60 s by default, which would fail a call before `rpc_timeout`. `connect` sets it to `chain.rpc_timeout + 30 s`, and `classify` maps the client's timeout to `ChainError::Timeout` too ([D22](../decisions.md#d22-classify-chain-errors-by-what-the-node-sends-and-bound-the-clients-waits-with-our-own-timeouts)).
- **Rate cap.** A token bucket of `chain.rpc_max_per_second` (default 120) covers every node call from every job ([D23](../decisions.md#d23-cap-the-call-rate-with-a-one-token-bucket-not-only-the-calls-in-flight)). A call takes its permit first and its rate token last, so a call that waits for a permit holds no token. With the token first, 20 calls started in one window at a cap of 10, against 10 with the permit first. The bucket holds one token, so calls start at least `1 / rpc_max_per_second` apart, and over real time the client counts at most the cap plus one in any second. The bucket counts node requests, and a `BlockSource` call that sends four requests takes four tokens ([D65](../decisions.md#d65-gate-each-node-request-not-each-call)). The keyed archive node allows 200 calls a second per key (`x-ratelimit-limit-sec: 200`), and 120 leaves room for other users of the key. Above the limit, a call fails with JSON-RPC error `-32029`. Over HTTP it arrives inside an HTTP 429, and over WebSocket it is an error on that call, with the socket left open. A run at 133 calls a second stayed clean for 60 s. The same gateway with no key accepts the connection and allows 10 calls a second, so a URL that lost its key starts and then answers mostly `-32029`. Permits alone do not bound the rate, because the rate they allow is the permit count divided by the call latency. At a p50 of 90 to 140 ms, a pool raised to 64 permits would ask for 450 to 700 calls a second, and retries under steady over-demand would use up `chain.rpc_retry_for`.
- **Global permits.** A `tokio::sync::Semaphore` with `chain.rpc_max_in_flight` permits (default 16) covers every node request from every job. A request holds its permit while it waits for its rate token and while it runs, and gives it back when it ends. A call of several requests takes a permit for each in turn.
- **Per-job concurrency.** `concurrency` limits the blocks a job reads at once. One block can make several calls, so a job's in-flight calls can exceed its `concurrency`.
- **Database.** The ingest pool has `ingest.db_max_connections` connections (default 10) and `ingest.acquire_timeout` (default 5 s). Each connection sets `statement_timeout` to `ingest.statement_timeout` (default 60 s) in `after_connect`.

`bt_rpc_in_flight{worker}` and `bt_rpc_permit_wait_seconds{worker}` show which job holds the permits and which waits for them. The gate that each `Chain` passes to its source takes the label from that `Chain` value. `main` builds one per job with `chain.for_worker(J::NAME)`, and one for the head tracker with `worker="head"`. They share the source, the metadata cache, and the limits behind `Arc` ([D21](../decisions.md#d21-call-the-node-in-two-layers)). The labels are accurate only because every read is spawned. A permit granted to a waiter that nobody polls is not a call in flight. In the 8-permit test above, job A without the spawn showed 2 calls in flight while it held 6 permits.

### Stop cleanly and fail loudly

`SIGTERM` and `SIGINT` cancel one `CancellationToken`. Every `.await` on a channel, the head `watch`, or a node call goes through `select!` on `token.cancelled()`, or through `token.run_until_cancelled(fut)`. A stage that waits therefore wakes up at once on cancel, even while it is blocked in `recv()`.

The writer waits in one function, `next_event`, and commits outside it.

```rust
async fn next_event<R>(rx: &mut mpsc::Receiver<ToWriter<R>>, deadline: Option<Instant>, token: &CancellationToken, draining: bool) -> Event<R> {
    let at = deadline.unwrap_or_else(Instant::now);
    tokio::select! {
        biased;
        _ = token.cancelled(), if !draining => Event::Cancelled,
        _ = tokio::time::sleep_until(at), if deadline.is_some() => Event::Deadline,
        msg = rx.recv() => match msg {
            Some(ToWriter::Rows(rows)) => Event::Rows(rows),
            Some(ToWriter::End) => Event::End,
            None => Event::Closed,
        },
    }
}

loop {
    match next_event(&mut rx, batch.deadline, &token, draining).await {
        Event::Rows(rows) => {
            if batch.push(J::block(&rows).0, rows, &settings) {
                commit(&mut batch).await?;
            }
        }
        Event::Deadline => commit(&mut batch).await?,
        Event::Cancelled => {
            rx.close();
            draining = true;
        }
        Event::End => return commit(&mut batch).await,
        Event::Closed if draining => return commit(&mut batch).await,
        Event::Closed => {
            commit(&mut batch).await?;
            return Err(RunnerError::UpstreamClosed);
        }
    }
}
```

`commit` takes the batch with `batch.take()` and runs `commit_batch`, which does nothing for an empty batch. Three details of this shape matter ([D18](../decisions.md#d18-give-every-job-one-trait-and-build-the-runner-from-a-spawned-read-stage-and-a-batching-writer)).

- **The commit runs outside the `select!`.** Inside a branch that can lose to `token.cancelled()`, the commit future is dropped halfway. The writer then returns `Ok` with no checkpoint and no rows written.
- **The order is cancel, then deadline, then `recv`.** With `recv` before the deadline, a busy channel never lets the deadline win, so `batch_max_wait` never flushes a batch.
- **The deadline uses `unwrap_or_else(Instant::now)`.** `select!` evaluates a disabled branch's expression too, so `deadline.unwrap()` behind `if deadline.is_some()` panics. The tokio documentation says so (`tokio-1.54.1/src/macros/select.rs:28-41`, "`<async expression>` is still evaluated but the resulting future is never polled").

**A shutdown commits every block that reached the writer's channel.** On cancel, the writer closes its channel, takes the blocks already in it, and commits them with the blocks it holds, in batches of the usual size. Then it returns. The read stage sends nothing after the cancel, and the close stops any send still under way, so the drain ends. A block whose read had not reached the channel is read again by the next run. The rule holds for a signal and for a cancel that a failed task caused. Those blocks lie before the failure, and their writes are idempotent. Without the drain, a cancel that came while the writer read its checkpoint, or before it took the next block, dropped every block in the channel, so where the checkpoint stopped depended on timing. At most `ingest.channel_capacity` blocks wait in the channel, 256 by default, so the drain fits in `shutdown_timeout`.

The process waits up to `shutdown_timeout` (default 30 s), then aborts what is left. An aborted transaction rolls back, which is safe for the reasons in [one transaction per batch](#write-each-batch-in-one-transaction), and the next run repeats the blocks.

- A task that `shutdown_timeout` aborts. The supervisor logs a warning that says how many tasks it aborted, and the process exits with code 3, so a supervisor sees that the stop was cut off ([D79](../decisions.md#d79-give-each-kind-of-failure-its-own-exit-code)). A second signal also exits with code 3.
- A cancel that arrives while the writer waits in a commit backoff. The writer gives up the batch and exits. `retry_with_backoff(policy, token, retried, op)` selects on the token only in its backoff sleep. An attempt never does, so a commit is never dropped halfway. On cancel, `retry_with_backoff` returns `RetryOutcome::Cancelled`, so the writer stops cleanly and the process exits 0. A fatal error is `RetryOutcome::Failed`, which stays an error, so a fatal error during shutdown still exits 1 ([D18](../decisions.md#d18-give-every-job-one-trait-and-build-the-runner-from-a-spawned-read-stage-and-a-batching-writer)).

Each job's tasks live in one `JoinSet`. The first task that returns `Err` or panics cancels the token, and the process exits with code 1. A failure of the start exits with code 69, a lock that another `ingest` holds with 75, and a config error with 78. A closed channel never counts as success. The read side sends `ToWriter::End` before it drops its sender, so a writer that sees the channel close without `End` returns `RunnerError::UpstreamClosed`. A backfill therefore never exits 0 with part of its range missing.

Every release 1 job feeds a data route, so a job that stops leaves its route serving data that grows older with every block. Release 1 therefore stops the process on any job failure. Finding B4 of [improvements](../improvements.md) revisits this, because `/readyz`, `bt_lag_blocks`, and the commit age already show stale data. [Error handling](06-error-handling.md#classify-errors-in-one-place) gives the classes.

### Run each backfill as one ordered pipeline

Each job has one runner, which reads its whole range in block order. More throughput comes from a higher `concurrency`. Parallel parts of a range would share the same permits and rate cap, so two parts at half the concurrency put the same calls in flight as one part at the full concurrency.

Because one ordered writer commits each job, every `checkpoint.last_block` is a contiguous frontier. Every block at or below it that the schedule selects is written.

### Follow the finalized head

A head tracker task polls `chain_getFinalizedHead` every 3 s ([D19](../decisions.md#d19-track-the-head-by-polling)). A poll that finds the hash of the last poll sends that one request. A new hash costs 3 more, its header and the spec in its own state and in its parent's, and then 1 for its time ([D66](../decisions.md#d66-ask-for-the-heads-header-only-when-its-hash-changed-and-read-a-blocks-netuid-set-once)). It publishes the latest finalized block on a `tokio::sync::watch` channel as a `BlockRef`: the block's number, the hash the node finalized, and both specs. No reader of the channel needs the block's time. It writes the number and the time to the one-row `chain_head` table, unless the row holds a higher block. A node that lags behind the head stored by an earlier poll or run then leaves the row and `bt_chain_finalized_block` as they are, and the tracker logs a warning. Every runner reads the `watch` channel, and none reads past it. A runner reads the head block itself at the published hash, and looks up every block below it by number ([chain data](02-chain-data.md#read-a-block-at-the-hash-the-node-finalized)).

The tracker polls instead of subscribing. A finalized-head subscription ends on any socket drop. The reconnecting client yields one `DisconnectedWillReconnect` item and then the stream ends, and the plain client's stream just ends. `BlockSource` also has no subscription method. Measured over 120 s on 2026-11-12, polling reached the same last head as a subscription, about 2.1 s later on average and 3.5 s at most, and never went backwards. Each poll is one `finalized_head` call, which makes two node requests.

On each new head, the tracker compares the head's state spec, which `finalized_head` already returns, with the spec the table gives the head's block. When they agree it makes no further request. When they differ it searches for the upgrade between the last head it stored and the new one, stores each upgrade it finds in `runtime_version`, and adds it to the spec table in memory. Only then does it publish the head, so the table is complete through the published head. `ingest` sets up no job before the first head is published. A job's setup reads blocks by number to find its start, and the source labels each block with the specs the table gives it. Before the first head, a table that lacks an upgrade inside a job's window would label the blocks past it with the spec before it. [Chain data](02-chain-data.md#keep-the-spec-table-in-the-database-and-learn-an-upgrade-from-the-head) gives the steps and [D44](../decisions.md#d44-learn-a-runtime-upgrade-from-the-head-and-keep-the-one-spec-table-in-the-database) the reasons. The tracker used to hash `:code` at the head and at the last known upgrade block on every head, and that block grew older with each one.

A poll that fails with a retryable error does not end the run. The tracker logs a warning and polls again at the next tick. It ends the run when a poll fails with an error of another class, or when no poll has succeeded for `chain.rpc_retry_for` ([D42](../decisions.md#d42-bound-a-retry-by-time-without-a-success-and-poll-the-head-again-after-a-failed-poll)). Until a poll succeeds the published head stands still, and no job reads past it.

GRANDPA can finalize several blocks at once, so two polls can jump from block 100 to block 104. The runners work from block ranges, not from single heads, so a jump never leaves a gap.

The indexer reads finalized blocks only. A finalized block cannot be reverted, so the indexer needs no rollback code. The cost is about two blocks of extra lag, roughly 24 seconds. Best head minus finalized head was 2 blocks in 6 of 6 samples 7 s apart on 2026-11-13. The polling adds about 2 s on average. The [decisions log](../decisions.md#d4-index-finalized-blocks-only) records the trade.

## See where every job is

Every job writes its progress in the same transaction as its rows. "Which block is each backfill on, and which block is live on?" has four answers, and all four read the same rows.

### The tables

`checkpoint` has one row per worker. `chain_head` has one row, written by the head tracker. [Storage](04-storage.md#pipeline-state) gives the DDL.

| Column | Meaning |
|---|---|
| `checkpoint.worker` | `prices`, `validators`, `epochs`, `baskets`, `identities`, and in release 2 `events`, `subnets`, and `positions` |
| `checkpoint.start_setting` | The `jobs.<name>.start` value that gave `start_block`, such as `window:31d`. `NULL` in a row from before the column, until the next start of `ingest` |
| `checkpoint.start_block` | Where this job's history starts, fixed on its first run |
| `checkpoint.start_block_ts` | The chain time of the first block the job committed, set by its first commit. `NULL` before it. The span of a yield starts no earlier ([analytics](08-analytics.md#the-covered-span)) |
| `checkpoint.last_block` | The last block committed, or the block before `start_block` when nothing is. The job's reads go on after it. `Checkpoint::committed` gives `None` for a row with nothing committed |
| `checkpoint.last_block_ts` | The chain time of `last_block`. `NULL` before the first commit, and after `checkpoint set` until the next commit |
| `checkpoint.target_block` | The finalized head that the writer reads from the head `watch` when it commits. `NULL` before the first commit. Only the read stage knows the head a batch was planned against, so the writer records the head it sees |
| `checkpoint.blocks_per_sec` | Blocks of chain covered per second, an EWMA over the last minute. It is stored, and not only exported, because `bt-indexer status` and `GET /status` read the database alone and print the rate and the ETA from it |
| `checkpoint.updated_at` | When the last commit happened |
| `chain_head.finalized_block`, `finalized_ts` | The newest finalized block and its time |
| `job.worker`, `job.enabled` | Whether the last start of `ingest` ran the job, from `jobs.<name>.enabled` |

A job's **lag** is the distance from its `last_block` to the newest block its schedule selects at or below the finalized head. For an every-block job that block is the head. For `validators`, which runs at multiples of 100, a job that has committed block 9,491,300 has a lag of 0 until the head reaches 9,491,400. Without this rule a healthy 100-block job would always look up to 99 blocks behind. The lag in `status`, `GET /status`, `bt_lag_blocks`, and the log line all use this definition. The mode and `/readyz` ask a different question, whether the job is behind, and answer it with `last_block < newest_scheduled(schedule, head − 50)`. Lag alone would call a 100-block job behind from the moment the head reaches its next scheduled block until that snapshot commits.

**Percent done** is `(last_block − start_block) / (newest_scheduled(schedule, head) − start_block) × 100`, and 100 when the divisor is not positive. Against the raw head, a caught-up `validators` or `identities` job would print 0.0%, and a caught-up `baskets` job 99.85%. **ETA** is `lag / blocks_per_sec` in backfill mode, and empty in live mode. One function, `progress(checkpoint, schedule, head)`, computes the mode, lag, percent done, and ETA, and prints percent done with one decimal. The checkpoint row does not hold the schedule, so `bt-domain` holds the enum `JobName`, whose `schedule()` gives each job's `Schedule` ([D20](../decisions.md#d20-measure-lag-and-readiness-against-the-schedule)). Every place below calls `progress` with that table, so they agree. The Grafana panel computes the percentage in PromQL and differs in one case, which [observability](07-observability.md#provision-the-dashboards-from-files) states.

### The command line

`bt-indexer status` reads the tables directly, so it works when the API is down. It prints one line per job. A job that is turned off has `disabled` in the `MODE` column, and a line even when it never ran. Add `--watch` to refresh every 2 seconds.

```
WORKER      MODE      BLOCK       HEAD        LAG         DONE    RATE     ETA      COMMITTED
prices      live      9,491,343   9,491,345   2           100.0%  0.1/s    -        4s ago
validators  live      9,491,300   9,491,345   0           100.0%  0.1/s    -        9m ago
epochs      backfill  9,450,000   9,491,345   41,345      82.1%   21.9/s   31m28s   1s ago
baskets     backfill  9,440,000   9,491,345   51,000      77.9%   83/s     10m14s   3s ago
identities  live      9,491,300   9,491,345   0           100.0%  0.1/s    -        9m ago
```

In this example, the jobs first ran at the head of 9,490,862, measured on 2026-11-12, under the old start rule. `epochs` started at block 9,260,462, 32 days of 12 s blocks before that head. `baskets` started at 9,260,500, the first multiple of 500 after that. Its newest scheduled block is 9,491,000, so its lag is 51,000, and it is 179,500 of 230,500 blocks done. The `epochs` rate is near the measured 21.95 blocks a second at 8 in flight. The `baskets` rate assumes the mean basket call of 24 s measured at up to 4 in flight. The `prices` row prints 100.0% because 22,081 of 22,083 blocks round up.

### The API

`GET /status` returns the same data as JSON, with the readiness result and each job's `history_seconds`. It is an operations route. [API](05-api.md#get-status) gives the shape.

### Metrics, the dashboard, and logs

The runner exports these gauges and counters per job. [Observability](07-observability.md) defines the alerts on them.

| Metric | Type | Value |
|---|---|---|
| `bt_chain_finalized_block` | gauge | `chain_head.finalized_block` |
| `bt_checkpoint_block{worker}` | gauge | `last_block` |
| `bt_start_block{worker}` | gauge | `start_block` |
| `bt_lag_blocks{worker}` | gauge | The lag defined above |
| `bt_worker_mode{worker,mode}` | gauge | 1 for the current mode, 0 for the other |
| `bt_last_commit_timestamp_seconds{worker}` | gauge | Unix time of the last commit |
| `bt_blocks_advanced_total{worker}` | counter | Chain blocks the checkpoint moved over |
| `bt_blocks_committed_total{worker}` | counter | Blocks whose rows were read and committed |

The Grafana indexer dashboard opens with a "Progress" row. The row has one stat panel per job, showing its block, mode, lag, percent done, and ETA.

Each commit logs one `debug` line, and a job logs its progress at `info` at most once a minute ([observability](07-observability.md#log-the-progress)).

The switch between modes logs once, at `info`, with the worker, the old and new mode, and the block.

## Slow stages push back

Every hop between a producer and a consumer has a limit. When a consumer is slow, its producer waits, and the wait travels back to the node. Memory stays bounded, and the node receives no more requests than the database can absorb. An unbounded queue would hide the slow stage. It grows until the process runs out of memory, and every metric looks normal until then.

| Hop | Mechanism | Limit | When the next stage is slow |
|---|---|---|---|
| Head tracker to runners | `tokio::sync::watch` | 1 value | A newer head replaces the old one. Nothing queues |
| Range to reads | `stream::iter(next..=target).filter(schedule)` | Lazy, no channel | The runner pulls the next block number only when `buffered` has room |
| Reads in flight | spawned tasks in `buffered(concurrency)` | `concurrency` blocks, 8 in backfill and 4 in live | The runner stops starting reads. Finished tasks keep their rows, at most `concurrency` blocks |
| Read to node | global `Semaphore` | `chain.rpc_max_in_flight` permits, default 16 | A request waits for a permit. Spawned reads release their permits even while the writer is full |
| Requests per second | token bucket of one token, taken after the permit | `chain.rpc_max_per_second`, default 120 | A request that holds a permit waits for a token |
| Each node request | `tokio::time::timeout`, around the request only | `chain.rpc_timeout`, default 90 s | The call fails with `ChainError::Timeout` and retries with backoff |
| Reads to writer | bounded `mpsc` | `ingest.channel_capacity` blocks, default 256 | The runner waits in `send`, so it stops polling `buffered` |
| Writer batch | count or time flush | `batch_blocks` or `batch_max_wait` | One transaction per batch |
| Writer to database | ingest `PgPool` | `ingest.db_max_connections` 10, `ingest.acquire_timeout` 5 s | The writer waits for a connection, then fails with a retryable error |
| Each statement | `statement_timeout` | `ingest.statement_timeout`, default 60 s | The statement fails, the transaction rolls back, and the batch retries |
| Folder to `events` (release 2) | the `events` checkpoint | The folder never passes it | The folder waits on the checkpoint |
| Folder to reconciler (release 2) | open `reconcile_request` rows | The folder never passes an open request | The folder waits. `IndexerStalled` pages if it waits too long |
| Reconciler to node (release 2) | global `Semaphore` and `reconcile.concurrency` | `reconcile.concurrency` calls, default 4 | The same as any read |

So the rows one job holds in memory peak at `batch_blocks + channel_capacity + concurrency` blocks, which are the writer's batch, the full channel, and the finished reads. With the backfill defaults that is 500 + 256 + 8 = 764 blocks. In a test with the writer stalled and `concurrency` raised to 32, rows alive stayed at 788 = 500 + 256 + 32 from 10 s to 70 s, no call was in flight, and new heads started no reads.

One job's slow writer stops only that job's reads. Its spawned reads finish and return their permits, so another job's RPC rate holds. [Quality](09-quality.md) tests that property.

[Observability](07-observability.md#find-the-slow-stage) gives the one backward rule that names the slow stage from `bt_pipeline_stage_busy_seconds`, `bt_pipeline_send_wait_seconds`, `bt_rpc_permit_wait_seconds`, and `bt_rpc_in_flight`.

## Survive restarts, node outages, and gaps

### Restart

`ingest` first takes the [ingest lock](#one-ingest-process-per-database). A crashed process leaves none, because the server frees the lock with the connection. A start while the old process still runs exits with code 1, and the orchestrator starts it again.

Each job reads its `checkpoint` row at start and continues from the block after `last_block`. `start_block` stays where it is. No worker keeps state in memory that the database does not also hold. The spec table refills from the `runtime_version` table, and the metadata cache reads a spec's metadata from it when a read first needs the spec, and the head tracker goes on from the head in `chain_head`, so a restart searches for an upgrade only in the blocks it missed.

**A job never reads blocks whose rows its table will drop.** A job whose table has a retention policy (`prices`, `epochs`, and `baskets`) checks at each start how old its next block is, against the time of the head. Its bound is its window for a `window:` start, and the policy's age for any other start. When the next block is older, the job skips to the first block of that window at the head, found as a `window:` start finds it. Its `start_block` moves there, the row holds nothing committed, and a `warn` line names the job, the block it would have read, and the block it reads now. The rows below stay, as after `checkpoint reset`, and the span of a yield starts no earlier than the new `start_block_ts`. After a stop of two months, `epochs` would otherwise read about 430,000 blocks, and retention would drop the rows of about 194,000 of them at its next run ([D69](../decisions.md#d69-skip-a-job-that-was-down-longer-than-its-window-to-the-window)). The check costs the time of the head, plus the time of the next block when the row holds none, as after `checkpoint set`. A skip costs the 2 to 4 probes of the search. Snapshot jobs skip ahead by design.

### Retry node requests

A node request that fails with a timeout, a lost connection, a rate-limit response, a server error (`-32603` or `-32000`), an unknown block at or below the finalized head, or a block that the node has not finalized yet retries with exponential backoff and full jitter. The first wait is 200 ms, and the wait doubles up to 60 seconds. The call is made again until it has gone `chain.rpc_retry_for` without a success, 10 minutes by default, counted from the start of its first attempt. Then the call fails, and [error handling](06-error-handling.md#classify-errors-in-one-place) decides what happens next. The bound is a time and not a count of attempts, because 8 attempts lasted under 30 s for an error that returns at once and 12 minutes for a call that times out ([D42](../decisions.md#d42-bound-a-retry-by-time-without-a-success-and-poll-the-head-again-after-a-failed-poll)). A rate-limited call recovers in under 0.4 s.

Each wait after the first logs one warning with the worker, the operation, the block, the number of the attempt that failed, and the error. `bt_job_retrying{worker}` is 1 while a call or a commit of the job waits for its next attempt.

A commit that fails with a retryable error is made again by the same function, with the same waits and a time of its own, `ingest.commit_retry_for`, 2 minutes by default. A restart of PostgreSQL must fit in it. The jitter comes from `rand::rng()`, created inside the `backoff` call and never held across the sleep. `ThreadRng` is not `Send`, and holding it across an await makes every spawned read fail to compile ([D23](../decisions.md#d23-cap-the-call-rate-with-a-one-token-bucket-not-only-the-calls-in-flight)).

The client reconnects when the WebSocket closes. subxt's reconnecting RPC client retries one URL forever, with a backoff from 10 ms that doubles to 60 s, and it does not fail over to another URL ([D22](../decisions.md#d22-classify-chain-errors-by-what-the-node-sends-and-bound-the-clients-waits-with-our-own-timeouts)). The indexer adds no failover code, so it connects to the first URL in `BT_CHAIN__URLS`. During an outage, a call waits until `chain.rpc_timeout` with no error. The signals are `bt_rpc_disconnects_total`, which counts each call that was in flight when the socket dropped, and the timeouts in `bt_rpc_requests_total{outcome="timeout"}`. A reconnect with no call in flight is not counted, because subxt exposes no reconnect counter or callback.

When the gateway rejects every new handshake, a call on the reconnecting client sees no error. It waits until `chain.rpc_timeout`, and it succeeds once a handshake is accepted again. So a rejected handshake shows up only as timeouts. The plain client returns an error at once.

### Find gaps

The checkpoint cannot skip a block, because one ordered writer commits each job. Two checks make sure of it.

**The writer refuses a block that passes a scheduled block.** For each job that keeps a history (`prices`, `epochs`, and `baskets`), the writer compares each block with the last block it took, which is the checkpoint at its start. A block above the first block after it that the schedule selects stops the job with `RunnerError::Skipped`, after the blocks before it are committed. The checkpoint then stands just before the missing block, and the next run reads it. The check costs no query, and it covers `epochs`, whose tables hold no row at most blocks, so no count of rows could find its gaps. A snapshot job skips blocks by design and has no such check.

**An hourly check counts the blocks of `prices` without a row.** `subnet_price` is the one table that holds rows at every block its job reads, so a block with no row there means a write that lost its rows. The first check after a start looks from the oldest retained block at or after the job's `start_block` to its `last_block`. A row below `start_block` is left from before a `checkpoint reset` and is not part of the range. Each later check looks only at the blocks after the last block of the check before it, and only at rows no older than that block's chain time, so its cost follows the blocks committed in an hour and not the size of the table. It finds a block missing at the start of that range too. It counts with a `SELECT DISTINCT` subquery, which hashes and took about 0.12 s over the whole table. `count(DISTINCT block_number)` spilled an 80 MB sort to disk and took 1.6 to 2.4 s.

Neither check sees a block that has rows for some subnets and not for others.

For `events` in release 2, the hourly check compares the `block` table with the range from the job's `start_block` to its checkpoint. `block` has no retention, so the range does not start at the oldest row as it does for `prices`.

**What an operator sees.** A block that reaches the writer too early stops the process. The `error` line of the supervisor names the job and says `block <n> reached the writer before block <m>, which the job never read`. A gap that the hourly check finds logs one `error` line per check with `worker`, `missing`, and `first_missing`, and with the command that repairs it: stop `ingest` and run `bt-indexer checkpoint set <job> <first_missing - 1> --yes`. Writes are idempotent, so the job rewrites the rows it already has without change. `bt_gap_blocks{worker}` counts every missing block found since the start of `ingest`, so `BlockGap` keeps firing until the restart after the repair.

## Estimate the backfill time

The per-job costs below were measured on the keyed archive node over HTTP, on 2026-11-12. The product uses one WebSocket. Over it, `prices` ran 10.99 blocks a second for 2,000 blocks under a cap of 40, near its HTTP rate. For windows of minutes the node slowed to about 2 blocks a second, with no error and whatever the number of reads in flight.

| Job | Calls per read | Bytes | Time | Basis |
|---|---|---|---|---|
| `prices`, spec 490 | 3 per block | 54 KB | 2.07 s at 1 in flight, 11.29 to 12.97 blocks a second at 8 | The block hash, one `state_queryStorageAt` for every netuid's items and `Timestamp.Now`, one `current_alpha_price_all` |
| `prices`, specs 290 to 390, by the runtime API | 131 per block | about 100 KB | 266 to 375 s per block at 2 in flight | One `current_alpha_price(netuid)` call per subnet, 128 at the measured block, plus the 3 fixed calls. Release 2 reads this era from storage instead ([D94](../decisions.md#d94-compute-every-price-before-spec-391-from-storage-in-the-chains-own-steps)) |
| `epochs` at 9,490,000 | 3.0 per block | 23 KB | 0.35 s at 1 in flight, 14.96 to 21.95 blocks a second at 8 | The block hash and one storage read every block, plus the dividend keys, the dividends, and the stakes at each subnet epoch. The head ran 0.345 subnet epochs per block. Older blocks cost fewer calls, 2.53 at 9,260,000 and about 2.3 at the dTAO start |
| `baskets` | 3 per snapshot | about 444 KB | one `get_all_validator_baskets` call of 8.7 to 33.5 s, depending on node load | The block hash, the runtime API call, and one `BasketRate` read. Bytes are 1,775,948 over 4 snapshots |
| `validators` at 9,490,000 | 286 per snapshot (140 key pages, 145 queries) | 57.4 MB | 451 s at 1 in flight, 131 s at 8 | Paged keys and values of `TotalHotkeyAlpha` and `StakingHotkeys` |
| `validators` at 8,636,100 | 480 per snapshot | 118.8 MB | 170.6 s at 8 | The same |
| `validators` at 4,920,400 | 367 per snapshot | 69.2 MB | 1,160 s at 1 in flight, 301 s at 8 | The same |
| `identities` | 8 | 605 KB | 1.6 s at 1 in flight, 1.2 s at 8 | The measurement also ran an `IdentitiesV2` scan that the job does not make. The job makes 3 calls, one key page, one query, and the block hash |
| `events` (release 2) | about 2 per block, an estimate | | | The block hash, and one `state_queryStorageAt` for `System.Events` and `Timestamp.Now`. The indexer stores no extrinsics, so it does not fetch block bodies |

Since these measurements, each read of a whole map sends one more `state_getKeysPaged`, which finds no key ([D63](../decisions.md#d63-end-a-paged-read-only-on-a-page-with-no-key)). On the recorded blocks that is 1 more call for `prices` and for `identities`, 1 more for `epochs` at every block and 1 for each subnet that ran an epoch, 5 more for `validators`, and none for `baskets`. The tables on this page do not include it.

**Release 1, measured.** The first full backfill ran on 2026-12-08 from an empty database, with the default configuration, from the head of 9,676,554. The [README](../../README.md#measured-backfill) holds the full record. All five jobs ran at the same time and shared 16 permits and the cap of 120 calls a second.

| Job | Read | Time to live | Rate | Node calls |
|---|---|---|---|---|
| `identities` | 1 snapshot | 1 min 44 s | | 3 |
| `validators` | 1 snapshot | 7 min 18 s | | 155 |
| `baskets` | 461 snapshots | 1 h 12 min 2 s | one snapshot every 9.4 s | 1,383 |
| `prices` | 21,998 blocks | 1 h 21 min 13 s | 4.5 blocks a second | 88,184 |
| `epochs` | 232,849 blocks | 8 h 12 min 34 s | 7.9 blocks a second | 861,040 |

The release 1 backfill is about 950,765 calls and takes about 8 h 15 min on the keyed node. The estimate before this run was 757,672 calls and 1 h 30 min to 5 h 35 min, from each job's rate alone. Three things differ from it.

- `epochs` costs 3.70 calls a block, not 3.0, and `prices` costs 4, not 3.
- The node sets the rate, not the indexer. An `epochs` call took 0.21 s on average and waited 12 ms for a permit. All jobs together made about 32 calls a second against the cap of 120.
- The jobs slow each other through the node. `prices` ran at 4.5 blocks a second beside the other jobs, and at 13 in an earlier run with no other job in backfill. `epochs` ran at 4 to 5 blocks a second until `baskets` and `prices` were live, then at 7 to 8 for five and a half hours, and at 10 to 14 in the last hour.

`baskets` reads at most 2 snapshots at once (`jobs.baskets.concurrency`). With 2 in flight a `get_all_validator_baskets` call took 17.3 s on average and 21.7 s at most, and none was retried. With 8 in flight a call took 84 to 90 s, reached `chain.rpc_timeout`, and stalled every job.

**Release 2.** About 4.57 million blocks lie between block 4,920,350 and the head of 9,490,862. The `events` and reconcile counts are estimates.

- `events` needs about 9.1 million calls at about 2 per block.
- `prices` with a `full` start needs about 14 million calls at 3 per block. That covers every block of the range, 4,570,513 × 3 ≈ 13.7 million, including the blocks of the per-subnet era below.
- Specs 290 to 390 cost one call per subnet per block. The last spec of that era that mainnet ran is 385. The era ran from block 5,947,548 to 7,782,856, which is 255 days and 1,835,309 blocks. At 128 subnets that is (7,782,856 − 5,947,548 + 1) × 128 = 234,919,552 calls, about 23 days at 120 calls a second. That figure counts the 128 price calls only. With the 5 other calls that the job makes now, a block costs 133 calls. The 23 days are a floor, and [the era's measured rate](#the-price-era-of-specs-290-to-390-measured) is far below it.
- The daily reconcile runs at about 650 boundaries, and each reads every coldkey's stake. That is about 3 million calls, depending on the coldkey count.

Without the per-subnet price era, release 2 needs about 26 million calls, about 2.5 days at 120 calls a second. With it, release 2 needs about 261 million calls, about 25 days at that rate, also a floor. The per-subnet price era dominates the cost, so release 2 computes its prices from storage ([D94](../decisions.md#d94-compute-every-price-before-spec-391-from-storage-in-the-chains-own-steps)). That takes 5 calls a block, 2 more than the 3 counted above. The total is then about 30 million calls, about 2.9 days at 120 calls a second, and still a floor.

The public archive node is too slow for a backfill. On 2026-11-12 it ran at about 9 calls a second at 4 in flight with no rate-limit error, and a heavier mix of 47 `state_getKeysPaged` and `state_call` calls drew no limit either ([D23](../decisions.md#d23-cap-the-call-rate-with-a-one-token-bucket-not-only-the-calls-in-flight)). Latency, not a limit, set that rate. On 2026-12-16 the same node did limit. It answered `-32004` with the message `Historical work rate limit exceeded` after about 10 minutes of the price era's calls at 16 permits, and about 73 s later it let 4 state calls through. Release 1's 950,765 calls would take about 29 hours on it, which is why the overview requires our own node or a keyed endpoint.

### The price era of specs 290 to 390, measured

`Chain::prices` read blocks of this era on 2026-12-16, with the limits of `config/default.toml`: 16 permits, 120 calls a second, and 8 blocks at once. The machine was an Apple M1 Pro with 8 cores and 32 GB, and the node was a public archive node. No keyed node was available, so its rate for this era is not measured.

The comparison reads the same prices from storage, with the swap pallet's items in the one `state_queryStorageAt` that the job already sends. The two readers ran in turn at five places in the era. Each storage run read 32 blocks from the block in the first column, and each runtime API run read 8 blocks that start 40 blocks later.

| First block | One `current_alpha_price` call per subnet | Share of requests refused | From storage |
|---|---|---|---|
| 5,950,000 | 0.059 blocks a second | 48% | 1.79 blocks a second |
| 6,411,700 | 0.035 | 50% | 1.22 |
| 6,900,000 | 0.061 | 50% | 2.16 |
| 7,300,000 | 0.059 | 49% | 1.52 |
| 7,782,700 | 0.075 | 50% | 2.15 |
| Median | 0.059 | 50% | 1.79 |
| Calls per block | 133 | | 5 |
| Answered calls a second, median | 7.9 | | 8.9 |
| The era's 1,835,309 blocks at the median | about 357 days | | about 12 days |
| The same at 120 calls a second, a floor | 23.5 days | | 21.2 hours |

- **The node's quota set both rates.** It refused about half of the runtime API requests, and each came back for a retry. On average 1.0 to 3.4 of those requests were in flight, of 16 permits, and a permit took at most 0.1 s to get. So neither the permits, the rate cap, nor the CPU was the limit.
- **The calls per block set the difference.** Both readers got about 8 to 9 answers a second. The runtime API needs 133 for a block, and storage needs 5.
- **The job could not use a faster node in full.** `per_subnet_prices` awaits its calls one after another, so 8 blocks at once hold at most 8 of the 16 permits.

## Correct positions from chain state

This section applies to release 2.

A position is the stake of one (coldkey, hotkey, subnet) triple. The position folder builds it by adding and subtracting alpha from staking actions. Built from staking actions alone, a position drifts.

- A hotkey swap moves the stake of every nominator on the hotkey, but carries no amounts.
- A coldkey swap, a root claim, and the swap pallet's liquidity events from specs 290 to 422 move stake with no stake event.
- Emissions and dividends grow stake on every epoch, with no event per position.
- A subnet's removal clears its stake, and later runtimes do that in a separate cleanup block.
- Some runtime migrations rewrote stake directly.

The reconciler corrects the drift by reading the true value from the chain. [Chain data](02-chain-data.md#watch-for-these-traps-in-the-data) cites each case in subtensor.

```mermaid
flowchart LR
    node[(Node)]
    ev[events job]
    pf[Position folder]
    rc[Reconciler]
    facts[(staking_action,<br/>position_event)]
    req[(reconcile_request)]
    settle[(position_settle)]
    pos[(position, subnet)]

    node --> ev --> facts --> pf
    pf --> req --> rc
    node --> rc --> settle --> pf
    pf --> pos
```

### Each column has one writer

| Worker | Writes | Order | Checkpoint |
|---|---|---|---|
| `events` job | `block`, `staking_action`, `transfer`, `basket_flow`, `position_event` | Block order, one runner | `checkpoint` row `events` |
| `subnets` job | `subnet_snapshot` | Block order, one runner | `checkpoint` row `subnets` |
| Position folder | `position`, `subnet`, `subnet_holder_count`, `reconcile_request` inserts, `position_settle.drift` | Strict block order | `checkpoint` row `positions` |
| Reconciler | `position_settle` inserts, `reconcile_request.fulfilled_at` | Any | none. It works from open `reconcile_request` rows |

Two workers share `reconcile_request` and `position_settle`, and each column has one of them as its writer. The folder inserts each request, and the reconciler sets only its `fulfilled_at`, in the same transaction as the settles it writes. The reconciler inserts each settle, and the folder sets only its `drift` when it applies the settle.

### The folder writes the requests, then waits

The `events` job writes facts only. `position_event` holds every event that changes positions or subnets without an amount. Its kinds are `hotkey_swapped`, `hotkey_swapped_on_subnet`, `coldkey_swapped`, `root_claimed`, `liquidity_changed`, `network_added`, `network_removed`, and `network_cleanup_completed`.

The folder never passes the `events` checkpoint. At each block `n`, it runs these steps.

1. **Collect the coldkeys to reconcile at `n`.**
	- For `hotkey_swapped`, every coldkey with a position on the old or the new hotkey, from `position` as of `n − 1` and from the staking actions at `n`.
	- For `hotkey_swapped_on_subnet`, the same, limited to the event's netuid.
	- For `coldkey_swapped`, both coldkeys.
	- For `root_claimed` and `liquidity_changed`, the event's coldkey.
	- For `network_removed` and `network_cleanup_completed`, every coldkey with a position on that netuid.
	- When `n % reconcile.interval_blocks == 0` (default 7,200, about one day), every key of `StakingHotkeys` at `n`. The folder reads those keys from the node. That set includes coldkeys that hold only emissions, which have no `position` row.
2. **Write the requests.** If the set is not empty, the folder inserts one `reconcile_request` row per coldkey at block `n` in its own transaction, and commits. The insert uses `ON CONFLICT DO NOTHING`, so a restart can repeat it.
3. **Wait.** The folder waits until every request at `n` has `fulfilled_at` set.
4. **Apply block `n` in one transaction.**
	- Apply the staking actions in event order.
	- Apply the subnet facts. `network_added` opens a `subnet` row keyed by `(netuid, registered_block)`. `network_removed` sets `removed_block` on the open row for that netuid.
	- Apply the settles. For each fulfilled coldkey, set every position of that coldkey to its settled alpha. Set to 0 every position of that coldkey that the settle does not list, because the runtime API skips zero positions. Record `drift` on each settle row.
	- Move the `positions` checkpoint to `n`, and commit.

Because the folder writes every request itself before it passes the block, no request can arrive after the folder has passed its block. The folder stays the only writer of `position`.

The folder waits without a time limit. `IndexerStalled` pages when the `positions` checkpoint stops moving, which covers a reconciler that cannot finish.

### The reconciler reads the true stake

The reconciler polls for open requests and groups them by block. For each block, it calls `StakeInfoRuntimeApi.get_stake_info_for_coldkeys` at that block with up to `reconcile.coldkeys_per_call` coldkeys per call. The runtime API has no cap of its own, so measure the call size that keeps each call under `chain.rpc_timeout`. In one transaction, it writes one `position_settle` row per returned position and sets `fulfilled_at` on the requests the call covered. Up to `reconcile.concurrency` calls run at once, under the global permits.

### Subtract with checked_sub

Stake grows between settles with no event, so a full unstake can remove more alpha than the folded value holds. The folder applies each removal with `checked_sub`. On underflow, it stores 0 and adds the missing amount to `position.shortfall`. The `CHECK (alpha >= 0)` constraint therefore always holds. The next settle resets `shortfall` to 0, and its `drift` includes the missing amount.

### Positions between settles

Most positions on non-root subnets earn emissions, so they grow between settles. A served position is therefore the last settled value plus the actions since then. The API shows the block of the last settle with every position.

## Configuration

These settings control ingestion. [Quality](09-quality.md#configuration) describes how configuration loads.

| Key | Default | Meaning |
|---|---|---|
| `chain.urls` | none | The archive node's WebSocket URL, set as `BT_CHAIN__URLS`. Exactly one URL, as a bare string or a list of one. Two or more fail at load ([D30](../decisions.md#d30-read-the-node-urls-the-database-url-and-the-api-address-from-config)), because the client never fails over ([D22](../decisions.md#d22-classify-chain-errors-by-what-the-node-sends-and-bound-the-clients-waits-with-our-own-timeouts)) |
| `chain.rpc_max_per_second` | 120 | Node requests started per second across all workers ([D65](../decisions.md#d65-gate-each-node-request-not-each-call)). A token bucket of one token, taken after the permit ([D23](../decisions.md#d23-cap-the-call-rate-with-a-one-token-bucket-not-only-the-calls-in-flight)) |
| `chain.rpc_max_in_flight` | 16 | Node requests in flight across all workers ([D23](../decisions.md#d23-cap-the-call-rate-with-a-one-token-bucket-not-only-the-calls-in-flight)) |
| `chain.rpc_timeout` | 90s | Time limit for one node request, not counting the wait for a permit and a token. One basket call took up to 33.5 s. The client's own `request_timeout` is set to this plus 30 s ([D22](../decisions.md#d22-classify-chain-errors-by-what-the-node-sends-and-bound-the-clients-waits-with-our-own-timeouts), [D23](../decisions.md#d23-cap-the-call-rate-with-a-one-token-bucket-not-only-the-calls-in-flight)) |
| `chain.rpc_retry_for` | 10m | Time a node call that keeps failing with a retryable error is made again before it fails. The head tracker ends the run once no poll has succeeded for this time ([D42](../decisions.md#d42-bound-a-retry-by-time-without-a-success-and-poll-the-head-again-after-a-failed-poll)) |
| `database.url` | none | PostgreSQL URL of the writer, set as `BT_DATABASE__URL`. `ingest`, `migrate` and `checkpoint` read it ([D30](../decisions.md#d30-read-the-node-urls-the-database-url-and-the-api-address-from-config)) |
| `database.read_url` | none | PostgreSQL URL of the reader, set as `BT_DATABASE__READ_URL`. `serve` and `status` read it ([storage](04-storage.md#connect-as-a-writer-and-a-reader)) |
| `ingest.db_max_connections` | 10 | Connections in the ingest pool |
| `ingest.acquire_timeout` | 5s | Time to wait for an ingest connection |
| `ingest.statement_timeout` | 60s | `statement_timeout` on each ingest connection |
| `ingest.commit_retry_for` | 2m | Time a commit that keeps failing with a retryable error is made again before it fails |
| `ingest.backfill.concurrency` | 8 | Blocks a job reads at once in backfill ([D23](../decisions.md#d23-cap-the-call-rate-with-a-one-token-bucket-not-only-the-calls-in-flight)) |
| `ingest.backfill.batch_blocks` | 500 | Blocks per transaction in backfill |
| `ingest.backfill.batch_max_wait` | 5s | Longest time a backfill batch waits before it commits |
| `ingest.live.concurrency` | 4 | Blocks a job reads at once in live mode |
| `ingest.live.batch_blocks` | 1 | Blocks per transaction in live mode |
| `ingest.channel_capacity` | 256 | Blocks in the channel from a job's reads to its writer |
| `jobs.<name>.start` | `window:2d` for `prices`, `window:31d` for `epochs` and `baskets`, `head` for `validators` and `identities` | Where the job starts on its first run: `head`, `block:<number>`, `window:<duration>`, or `full`. A snapshot job takes only `head`. `jobs.prices.history` is removed, and a value for it is an error that names this key ([D45](../decisions.md#d45-configure-each-jobs-start-store-the-setting-with-the-checkpoint-and-find-a-window-by-chain-time)) |
| `jobs.<name>.enabled` | `true` | Whether `ingest` runs the job |
| `jobs.baskets.concurrency` | 2 | Snapshots `baskets` reads at once, in either mode, when the mode's own concurrency is higher. One snapshot is one `get_all_validator_baskets` call. With 8 in flight each call took 84 to 90 s and reached `chain.rpc_timeout`, and every other job fell below 1 block a second. With 2 in flight a call took 13 to 17 s |
| `reconcile.interval_blocks` | 7200 | Blocks between full reconciles (release 2) |
| `reconcile.coldkeys_per_call` | 64 | Coldkeys per `get_stake_info_for_coldkeys` call (release 2) |
| `reconcile.concurrency` | 4 | Reconcile calls in flight (release 2) |
| `shutdown_timeout` | 30s | Time to wait for tasks to finish. `serve` waits as long for its requests in flight. A second signal stops either command at once |
| `api.listen_addr` | `127.0.0.1:8080` | Address where `serve` binds the API. A deployment sets the address its reverse proxy reaches ([D61](../decisions.md#d61-bind-to-loopback-by-default-allow-only-get-and-head-in-cors-and-leave-the-per-client-limit-to-the-proxy)) |
| `api.db_max_connections` | 20 | Connections in the API pool ([API](05-api.md)) |
| `api.max_concurrent_requests` | 20 | Requests to the data routes running at once before the next one is shed with 503. `serve` refuses a value above `api.db_max_connections` ([API](05-api.md#shed-load-instead-of-queueing)) |
| `api.response_cache_bytes` | 67108864 | The most bytes of encoded bodies the data routes keep in memory, 64 MiB. 0 keeps none ([API](05-api.md#answer-304-to-a-client-that-holds-the-newest-answer-and-encode-each-answer-once)) |
| `telemetry.log_format` | `json` | `json` in production, `pretty` in development ([Observability](07-observability.md)) |
| `telemetry.otlp_endpoint` | none | OpenTelemetry collector for spans. Unset, spans appear only in the logs |
| `telemetry.metrics_addr` | `127.0.0.1:9100` | Address of the `/metrics` listener. `ingest` uses the default, and `serve` overrides the default to `127.0.0.1:9101` ([D31](../decisions.md#d31-export-ingest-metrics-on-9100-and-serve-metrics-on-9101)). A deployment sets an address its Prometheus reaches |

Two values are constants rather than keys: the API request timeout of 10 s ([API](05-api.md)) and the live `batch_max_wait` of 0.
