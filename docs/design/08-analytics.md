# Analytics

This document defines every derived number the API serves. Each definition gives the formula, the tables it reads, and the cases where the number is undefined. A number with no definition here does not ship.

Release 1 serves only the numbers in [numbers the data routes serve](#numbers-the-data-routes-serve). Release 2 adds the [release 2 analytics](#release-2-analytics).

All amounts are integers in rao or raw alpha units (10^9 per whole alpha) until the last step. Ratios are computed in `f64` (or `float8` in SQL) at query time and are never stored as amounts.

<a id="numbers-the-five-routes-serve"></a>

## Numbers the data routes serve

These numbers feed the routes in [API](05-api.md#the-data-routes). Each one is defined here from chain data. Some of them keep a form chosen for the old goal of compatibility with the reference squid, which [D38](../decisions.md#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal) drops. Where a definition does, it says that this is current behaviour and names the finding of [improvements](../improvements.md) that changes it.

<a id="pools"></a>

### `/v1/subnets`

`/v1/subnets` reads `subnet_price`, which the `prices` job writes every block for every netuid in `NetworksAdded` except 0. A subnet is listed when it has a row at the tip block. Root therefore never appears. Each row also carries the subnet's identity from `subnet_identity`, which the `identities` job writes, or `null` when the owner set none ([text fields](#text-fields)). An identity of a netuid with no row at the tip block is not served.

**The tip block.** The response describes one block, the tip.

- The tip is the newest `subnet_price` row by `ts`. Its `block_number` and `ts` anchor everything else.
- The current row for each netuid is its row at exactly the tip block. A netuid with no row at the tip block is left out of the response. The `prices` job writes a block's rows in one transaction, so the tip block always has a row for every subnet that existed at that block.
- The day-ago row for each netuid is its newest row with `tip.ts − 26 h < ts ≤ tip.ts − 24 h` and `block_number ≥ subnet.registered_block`. The window anchors on the tip's timestamp, not on `now()`.
- A netuid is given to a new subnet after the subnet that held it is removed. The bound on `registered_block` keeps a subnet from being compared with the subnet before it ([storage](04-storage.md#subnets)). A netuid with no `subnet` row has no day-ago row.
- Rows are ordered by `netuid` ascending.

**The fields.** Every amount is a JSON string of decimal digits, so it keeps every digit, and its name ends in its unit. The price change is a JSON number, and `day_ago_block` is a JSON integer.

| Field | Unit | Definition |
|---|---|---|
| `netuid` | | JSON integer |
| `price_rao` | rao per whole alpha, integer | The stored `price` |
| `price_change_1d` | ratio, `f64` | See below |
| `tao_reserve_rao` | rao, integer | `tao_reserve`, which is `SubnetTAO + SubnetTaoProvided` |
| `alpha_reserve_alpha_raw` | raw alpha, integer | `alpha_reserve`, the alpha in the pool |
| `alpha_out_alpha_raw` | raw alpha, integer | `alpha_out`, the alpha outside the pool |
| `market_cap_rao` | rao, integer | `alpha_value(price, alpha_reserve + alpha_out)`, see below |
| `volume_1d_rao` | rao, integer | `lifetime_volume(current) − lifetime_volume(day-ago)`. It is `null` when there is no day-ago row, and when the counter went down |
| `day_ago_block` | | The `block_number` of the day-ago row, a JSON integer. It is `null` when there is no day-ago row |

**The value of alpha.** `alpha_value(price, alpha)` is `price × alpha / 10^9`, floored, in rao. `price` is in rao per whole alpha and `alpha` in raw alpha, of which 10^9 make one alpha. Both are `u64`, so the product fits `u128`. The market cap is the value of all the subnet's alpha, `alpha_reserve + alpha_out`, summed in Rust as `u64`. Each is below 2^63, so the sum fits. The same function gives a stake its `stake_value_rao`.

**Price change.** Let `cur` be the current price and `old` the day-ago price, both integers in rao per alpha.

- If there is no day-ago row, or `old` is 0, the value is `null`.
- Otherwise the value is the ratio `(cur − old) / old`, a JSON number. A rise of 5% is `0.05`.
- The subtraction runs on the integers, as `|cur − old|`, and one `f64` division follows. The sign is added afterwards, so an equal price gives `0` and never `-0`.
- While both prices are below 2^53 rao per alpha, which is 9,007,199 TAO per alpha, `|cur − old|` and `old` convert to `f64` exactly. The division rounds once, so the value is the `f64` nearest the exact ratio. Above 2^53 each operand rounds once as well, and the relative error stays below 2^-51.
- For example, `cur = 1` and `old = 3` give `-0.6666666666666666`.

Dividing first and subtracting 1 afterwards loses digits. With `cur = 1,000,000,001` and `old = 1,000,000,000` it gives `1.000000082740371e-9`, and the rule above gives `1e-9`.

**Volume.** `SubnetVolume` is a lifetime counter, and the chain only adds to it. The volume of the day is the rise of the counter since the day-ago row.

- If there is no day-ago row, the value is `null`.
- If the counter at the tip is below the counter of the day-ago row, the value is `null`, and the handler logs one warning that names the netuid and both values. The bound on `registered_block` already keeps the counter of an earlier subnet out, so this case means the stored rows are wrong.
- `"0"` means the subnet has a day-ago row and nothing traded.

A subnet registered less than about 24 hours ago, or one with no row in the 24 to 26 hour window, therefore reports `null` for `price_change_1d`, `volume_1d_rao`, and `day_ago_block`. A client can tell a missing measurement from a flat day, and `day_ago_block` says which row a value was measured against.

**Rust helpers.** `bt-domain` denies `clippy::arithmetic_side_effects` with `#![deny(clippy::arithmetic_side_effects)]` at the top of `crates/domain/src/lib.rs` ([error handling](06-error-handling.md)), so the bodies use only operations that lint accepts ([D27](../decisions.md#d27-hold-amounts-in-u128-and-write-the-format-helpers-lint-clean)). The lint covers integer arithmetic, and the one `f64` division of the price change is outside it. The signatures are these.

```rust
pub fn alpha_value(price: u64, alpha: u64) -> u128;
pub fn price_change_1d(cur: u64, old: Option<u64>) -> Option<f64>;
pub fn volume_1d(cur: u128, old: Option<u128>) -> Result<Option<u128>, VolumeWentDown>;
```

The lint rejects a plain `/` by an integer that could be 0, the `u128` product in `alpha_value`, and `cur - old` in `volume_1d` (`spikes/crates/api`, `P33`). Each body uses an operation the lint accepts instead.

- `alpha_value` multiplies with `u128::strict_mul`, and divides by `const { NonZeroU128::new(1_000_000_000).unwrap() }`. Two `u64` values always fit a `u128` product.
- `price_change_1d` drops an `old` of 0, divides `cur.abs_diff(old) as f64` by `old as f64`, and negates the result when `cur < old`.
- `volume_1d` is `Ok(None)` with no `old`, `Ok(Some(cur − old))` from `checked_sub`, and `Err(VolumeWentDown { cur, old })` when the subtraction underflows. The caller decides what a counter that went down becomes, and `/v1/subnets` serves `null` and logs.

The unit tests in `crates/domain/src/format.rs` pin each case above.

<a id="validators"></a>

### `/v1/validators`

`/v1/validators` reads `validator`, which the `validators` job replaces as a whole set at every block where `n % 100 == 0`.

**Which hotkeys have a row.** A hotkey has a row when it is a key of `Delegates` and has a nonzero `TotalHotkeyAlpha` on at least one netuid. The response then keeps only rows with `global_weighted_stake > 0`.

| Field | JSON | Definition |
|---|---|---|
| `hotkey` | string | SS58 with prefix 42 |
| `name` | string or null | See [text fields](#text-fields) |
| `weighted_stake_rao` | string | Integer, rao. The stored `global_weighted_stake`. See below |
| `nominators` | number | The stored `global_nominators`. See below |
| `active_subnets` | number | See below |
| `rank` | number | See below |

**`weighted_stake_rao`.** A display figure, the TAO-equivalent sum of the hotkey's stake, stored as `global_weighted_stake`. The figure is kept from the old goal, and finding S6 stores the chain values it derives from. It is not the sum of the `stake_value_rao` of the hotkey's stakes, which use the pool price and count root stake in full. It is not the chain's stake weight, which [release 2](#chain-stake-weight) defines. For every netuid `n` where `alpha = TotalHotkeyAlpha(hotkey, n)` is nonzero, add one term, floored on its own.

- For `n ≠ 0`, the term is `alpha × SubnetMovingPrice(n).bits / 2^32`. `SubnetMovingPrice` is `I96F32`, an EMA of the price, not the spot price. A netuid missing from `NetworksAdded` has no moving price and adds 0, but its stake still gives the hotkey a row.
- For `n = 0`, the term is `alpha × TaoWeight / (2^64 − 1)`.

Compute the sum in `u128` with `checked_mul` and `checked_add`. An overflow is a `StopProcess` error, as [error handling](06-error-handling.md#classify-errors-in-one-place) describes.

**`nominators`.** The number of coldkeys whose `StakingHotkeys` list contains the hotkey, counting each coldkey once. The owner's coldkey counts when its list contains the hotkey. Stake is not checked.

**`active_subnets`.** The number of netuids in `NetworksAdded`, root included, where `AlphaDividendsPerSubnet(netuid, hotkey)` is nonzero at the snapshot block. That storage holds the dividends of each subnet's last epoch.

**`rank`.** The 1-based position among the validators with a `global_weighted_stake` above 0, ordered by `global_weighted_stake` descending, then by hotkey ascending. The hotkey order compares the 32-byte account IDs. The `validators` job stores it with the snapshot ([storage](04-storage.md#validators)), and the response rows are in its order. The tiebreaker makes `rank` the same on every request ([D28](../decisions.md#d28-anchor-apy-on-the-indexed-head-and-break-rank-ties-by-hotkey)).

### `/v1/subnets/{netuid}/stakes` and `/v1/validators/{hotkey}/stakes`

Both routes read `validator_subnet`, which the same `validators` job writes. A row exists for every pair of a hotkey with a `validator` row and a netuid with nonzero `TotalHotkeyAlpha`.

- `/v1/subnets/{netuid}/stakes` returns that netuid's rows with `alpha_stake > 0`, ordered by `alpha_stake` descending, then by hotkey. Every row has the same price, so this is also the order by value.
- `/v1/validators/{hotkey}/stakes` returns that hotkey's rows with `alpha_stake > 0`, ordered by `stake_value_rao` descending, then by netuid. A row with no value comes last.

| Field | JSON | Definition |
|---|---|---|
| `hotkey` or `netuid` | string or number | The other half of the key |
| `stake_alpha_raw` | string | `TotalHotkeyAlpha(hotkey, netuid)`, raw, as an integer string. At netuid 0 it is root TAO in rao |
| `stake_value_rao` | string or null | For `netuid ≠ 0`, `alpha_value(price, alpha_stake)`, where `price` is the subnet's `subnet_price` row at the newest `ts` of that table. It is the pool price, which `/v1/subnets` serves as `price_rao`, and not the moving price. `null` when the subnet has no row there. For netuid 0, `alpha_stake` itself, because root stake is TAO |
| `yield` | object | [The yield object](#the-yield-object). For `netuid ≠ 0` it holds the [epoch APY](#epoch-apy). For netuid 0 it holds the [root APR](#root-apr) |

### The yield object

A yield is one object, so a value never travels without the span it was measured over.

| Field | JSON | Definition |
|---|---|---|
| `kind` | string | `"apy"` for the epoch APY, which compounds. `"apr"` for the root APR, which is a simple rate |
| `net` | number or null | The yield after the validator's take, as a fraction. 0.59 means 59% |
| `gross` | number or null | The yield before the take. Always null for an `apr` |
| `window_seconds` | number | `W`, the whole seconds of the [covered span](#the-covered-span) |
| `points` | number | For an `apy`, the earning epochs of the stake in the span. For an `apr`, the basket snapshots of the validator in the span |

`net` and `gross` are null when `W` is under 7 days, whatever the points. The other null cases are those of the epoch APY and the root APR below. `window_seconds` and `points` are never null. They are both 0 when the span is unknown.

### The covered span

A yield is annualized over the span of chain time that the indexer covers, never over the time its rows happen to span. Each of the two yields has a job, `epochs` for the APY and `baskets` for the APR.

**The anchor.** `H` is the `last_block_ts` of the job's checkpoint, the chain time of the newest block the job has committed. The span ends at `H`, never at the wall clock. When the indexer lags, its rows and its span still describe the same time ([D28](../decisions.md#d28-anchor-apy-on-the-indexed-head-and-break-rank-ties-by-hotkey)).

**The start.** `S` is the latest of three times.

1. `H − 30 days`.
2. `T`, the `start_block_ts` of the job's checkpoint. It is the chain time of the first block the job committed. The indexer holds no row from before it.
3. For a stake on a subnet that was registered after the job started, the time of the registration. The subnet was registered after the job started when `subnet.registered_block > checkpoint.start_block`. The job reads every block, so it read the registration block, and `subnet.seen_ts` is that block's time ([storage](04-storage.md#subnets)). Where the job first read the registration at a later block, the span starts at that block. That is the case for a subnet registered after the job started and before the migration that added `subnet`.

A subnet registered at or before the job's `start_block` is older than the job's history, so rule 3 does not apply and the job covers the subnet from `T`. The indexer never reads old state to date a registration. The root APR belongs to no subnet, so only rules 1 and 2 apply to it.

**The span.** `W = H − S` in whole seconds, or 0 when `S` is not before `H`. A row counts when `S < ts` and its block is not after the checkpoint's `last_block`.

**The minimum.** A value is null when `W < 604,800`, which is 7 days. `bt-domain` names the constant `MIN_SPAN_SECS`. A database that started at the head therefore serves null for its first 7 days and reports how far it is in `window_seconds`. A subnet registered 3 days ago does the same.

**An unknown span.** `W` and `points` are 0, and both values are null, in three cases: the job has committed no block, the checkpoint row has no `start_block_ts`, or the netuid has no `subnet` row. A checkpoint row from before the column existed took its `start_block_ts` from the earliest row its job stored ([storage](04-storage.md#pipeline-state)).

The rule tells a new subnet from a young database, which the time of the first stored row cannot do ([D40](../decisions.md#d40-annualize-a-yield-over-the-span-the-indexer-covers)).

One bias remains. An epoch pays for the tempo before it. The first epoch after `S` counts in full, although a part of its tempo lies before `S`. A row exactly at `S` does not count. On a subnet with a tempo of 360 blocks, a span of 7 days holds about 140 epochs, so the excess is at most one part in 140.

### Epoch APY

Dividends compound. Each epoch's dividend raises the validator's stake, and the next epoch pays on the larger amount. The APY therefore compounds the per-epoch yields and annualizes them.

The inputs come from `subnet_epoch` and `epoch_dividend`. A subnet runs an epoch at each block where `LastMechansimStepBlock(netuid)` equals the block number. The `epochs` job writes one `subnet_epoch` row for the epoch, and one `epoch_dividend` row for each `(netuid, hotkey)` with nonzero `AlphaDividendsPerSubnet` at that block. `stake_at_epoch` is `TotalHotkeyAlphaLastEpoch`. That item does not exist before spec 261, and our decoder returns `None` there ([D6](../decisions.md#d6-decode-storage-and-events-with-the-executing-spec-and-runtime-apis-with-the-blocks-own-spec)), and release 1 never reads that era. What a full-history job stores there is an open question in the [release 2 outline](../plan/release-2-outline.md). Netuid 0 has no rows.

`H`, `S`, and `W` are those of [the covered span](#the-covered-span) for the `epochs` job and the subnet `n`.

For a hotkey `h` on netuid `n ≠ 0`:

- `take = validator.take / 65535`, or 0 when the hotkey has no `validator` row. Gross uses the take as of the last commit of the `epochs` job.
- `R` is `subnet.registered_block` of `n`, the block at which the subnet that holds the netuid now was registered ([storage](04-storage.md#subnets)). Only rows with `block_number ≥ R` belong to that subnet, and every set below keeps only those. With no `subnet` row for `n`, the span is unknown.
- `E` is the set of rows for `(h, n)` with `ts > S`, `block_number ≥ R`, and `dividend > 0`. `points` is `|E|`.
- `n` is **measurable** when `subnet_epoch` holds at least 10 of its epochs with `ts > S` and `block_number ≥ R`. An epoch that paid no hotkey counts. An epoch from before migration `0011` counts only when it paid a hotkey, because only those were stored.
- For each row in `E`, `y_i = dividend / stake_at_epoch` in `f64`, or `y_i = 0` when `stake_at_epoch` is 0.
- `Y = 31,557,600`, the seconds in 365.25 days.

| Case | `net` | `gross` |
|---|---|---|
| `W` under 7 days | null | null |
| `take ≥ 1` | as below | null |
| `\|E\| ≥ 10` | `exp(Σ ln(1 + y_i))^(Y / W) − 1` | `exp(Σ ln(1 + y_i / (1 − take)))^(Y / W) − 1` |
| `\|E\| = 0` and `n` is measurable | 0 | 0 |
| any other case | null | null |

A value that is not a finite `f64`, such as a compounded value that overflows, is null, for net and gross alike ([D29](../decisions.md#d29-return-a-null-apy-where-the-squids-sql-errors)).

- The take row wins for gross. A hotkey at 100% take that earned nothing on a measurable subnet has net 0 and gross null.
- A hotkey with 1 to 9 rows in `E` gets null on every subnet, measurable or not. A hotkey with no row in `E` gets 0 on a measurable subnet, because the subnet ran epochs and the hotkey earned nothing. That holds on a subnet whose epochs paid no hotkey at all.
- An epoch where the validator earned nothing has no row, so it counts as a yield of 0 inside `W`.
- `AlphaDividendsPerSubnet` is after the validator's take, so net is what a nominator receives. Gross applies `1 / (1 − take)` per epoch, because the take is charged at each epoch before the dividend compounds. `gross × (1 − take)` therefore does not equal net.
- The sum of logs avoids the precision loss of multiplying hundreds of small factors. The order of the sum is unspecified, so two correct implementations can differ in the last bits.
- The `epochs` job computes `|E|`, the two sums, and the count of the subnet's epochs in each of its commits, and stores them in `stake_yield` and `yield_span` ([storage](04-storage.md#stake-yields)). A request reads them and applies the table above in `bt-domain`. `W` comes from the checkpoint row that the same statement reads.

The APY measures yield in alpha. It leaves out changes in the alpha price.

`epoch_dividend` keeps 31 days, and its retention drops chunks older than 33 days. That is enough, because the span never starts more than 30 days before `H`.

### Root APR

A root position is a claim on the validator's basket. `BasketRate` is a running total of basket shares per rao of root stake, stored as raw `I96F32` bits. Netuid 0 serves this simple APR as a yield of kind `apr`, with no compounding, because root rewards stay in the basket and do not earn the root rate.

`H`, `S`, and `W` are those of [the covered span](#the-covered-span) for the `baskets` job. The inputs are the `basket_snapshot` rows for the hotkey with `ts > S`, ordered by `ts`. The `baskets` job writes a row every 500 blocks for each fund that the runtime API returns, with `rate_bits = BasketRate(hotkey).bits`, or 0 when the storage entry is missing.

For each row `i`, ordered by `ts`:

- `price_i = nav_tao_i / shares_i` in `f64`, or null when `shares_i` is 0.
- For `i ≥ 2`, `rate_delta_i = (rate_bits_i − rate_bits_{i−1}) / 2^32`, computed exactly in `numeric` or `i128`, then converted to `f64`. The first row has no delta.
- For `i ≥ 2`, `step_i = max(price_i / price_{i−1}, price_{i−1} / price_i)`.

Over the window:

- `n` is the number of rows. `points` is `n`.
- `priced` is the number of rows with `price_i > 0`. A row with zero shares or zero NAV is not priced.
- `window_yield = Σ over i ≥ 2 of rate_delta_i × price_i`.
- `step = max step_i`, or 1 when there is only one row.

`root_apr = window_yield × 31,557,600 / W`. It is `net`, and `gross` is always null. `net` is null unless all four conditions hold:

1. `n ≥ 10`.
2. `priced = n`. A fund that held no shares, or had zero NAV, at any snapshot in the window gets null.
3. `step ≤ 2`. A near-total redemption that leaves dust NAV over a few shares makes the share price jump, and the interval accrued at the old price would be valued at the new one.
4. `W` is at least 7 days.

The rows are keyed by hotkey, not by netuid, and the `epochs` job reads no registration for netuid 0. No registration bounds them.

A hotkey with no fund has no rows, so `n = 0` and the value is null. Each interval's new shares are valued at the share price of that interval. Valuing all of them at the end price would count later share price changes as yield. Slippage and fees are already inside `nav_tao`.

The rate is annualized over `W` and not over the time from the first snapshot to the last. A fund that has snapshots for only a part of the span earned nothing in the rest of it, so its rate is lower than the rate of its own days. A hotkey that earned on a subnet for only a part of the span is treated the same way by the epoch APY. The first snapshot after `S` has no snapshot before it to take a rate change from, so up to one interval of 500 blocks at the start of the span adds nothing. That is at most 1% of a span of 7 days.

### Text fields

The validator `name` and the eight text fields of a subnet's `identity` in `/v1/subnets` decode chain bytes the same way.

1. Decode the bytes as UTF-8, replacing each invalid sequence with U+FFFD.
2. Remove every NUL character.
3. Trim whitespace from both ends.
4. Map an empty result to null.

`name` comes from `IdentitiesV2(Owner(hotkey)).name`. It is null when the hotkey has no owner or the owner has no identity.

Step 3 trims the whitespace set of JavaScript's `String.prototype.trim`, which `crates/domain/src/text.rs` lists as 25 code points. It trims U+FEFF and keeps U+0085, where Rust's `str::trim` does the opposite. This is current behaviour, kept from the old goal. Finding G2 replaces it with `str::trim`.

## Release 2 analytics

These numbers need the `events` job, positions, or the candle aggregates, which release 2 adds.

### Candles

`candle_*` views give the open, high, low, and close of the price in each bucket. `open` is the first price point in the bucket and `close` is the last. A bucket with no price point has no candle. The API does not fill gaps.

Volume comes from the chain's own counter, `SubnetVolume`, which the `prices` job stores as `lifetime_volume` on every row. Each candle view stores `last(lifetime_volume, ts)` per bucket. The API computes the volume of a bucket at query time as that value minus the previous bucket's value, with `LAG` over the buckets, and uses 0 when the counter went down. For the first bucket of a range, or after a gap, it uses `last − first` within the bucket.

Volume does not come from stake events. Both swap functions add to `SubnetVolume` (`pallets/subtensor/src/staking/stake_utils.rs:1034,1087`), and many swaps emit no stake event.

### Market cap

The `/v1` API uses the [`/v1/subnets` formula](#pools), `price × (alpha_reserve + alpha_out) / 10^9` in rao, with the product in `u128`, or `numeric` in SQL. A `BIGINT` product overflows, for example `(500 × 10^9) × (20 × 10^6)`. The API also returns `alpha_out` alone, for clients that count only the alpha that stakers hold.

### Emission share

`emission_share(n) = tao_in_emission(n) / Σ tao_in_emission` over all subnets, from the same `subnet_snapshot` block. The value is between 0 and 1. It is undefined when the sum is 0.

### Net TAO flow

Net flow is the TAO that stakers moved into a subnet over a window.

```
net_flow(n, window) = Σ tao of StakeAdded on n − Σ tao of StakeRemoved on n
```

The sum covers every `staking_action` in the window, including the two legs of a move.

- A move from subnet A to subnet B is a real outflow from A and a real inflow to B. A cross-subnet move pays one swap fee, on the destination leg unless the origin is root (`pallets/subtensor/src/staking/move_stake.rs:509-510`).
- A move between two hotkeys on the same subnet adds and removes the same amount with a fee of 0 (`stake_utils.rs:1620`), so it cancels out. It never touches the pool.

The chain uses its own flow figure, `SubnetEmaTaoFlow`, to allocate emissions. It is stored as `(u64, I64F64)`, and the flow is the second field. The API returns both, as `net_flow` over the requested window and `ema_tao_flow` from the latest snapshot. If the 30-day `net_flow` and the chain's EMA disagree in sign for a long time, the indexer may have missed stake events. The analytics test suite compares the two on recorded data.

### Holders and concentration

- **Holders** of subnet `n` are the coldkeys whose positions on `n`, summed across hotkeys, hold more than 0 alpha. `subnet_holder_count` stores the count at the first block of each UTC day.
- **Top-10 share** is the alpha held by the 10 largest coldkeys divided by `alpha_out`.
- **HHI** is `Σ (alpha_c / alpha_out)²` over all coldkeys `c`. It is 1 when one coldkey holds everything, and close to 0 when stake is spread evenly.

Both concentration figures group positions by coldkey first, so one coldkey staked through several hotkeys counts once.

### Position value

`value_rao = alpha × price / 10^9` at the latest price, with the product in `u128`, or `numeric` in SQL. This is the mark value. It ignores slippage, which matters for a large position. The API also returns `exit_value_rao`, computed with the [slippage quote](#slippage-quote) for unstaking the whole position.

Root positions are TAO, so their value is their amount.

Every position carries `last_settle_block`. [Ingestion](03-ingestion.md#correct-positions-from-chain-state) explains why positions grow between settles from emissions. The API states that the value is exact at the last settle block and adds the actions since then. It does not claim the value is exact at the head.

### Cost basis (later release)

`cost_basis_rao` is the TAO staked in minus the TAO unstaked out, over the coldkey's actions on the position. `pnl_rao = value_rao − cost_basis_rao`. It needs actions from the first stake, so it is undefined for positions opened before the indexed range.

### Chain stake weight

The chain weighs a hotkey's stake on one subnet as `alpha + tao × tao_weight`, where `alpha` and `tao` are the hotkey's inherited alpha and inherited root TAO on that subnet, and `tao_weight` is `TaoWeight` as a fraction (`stake_utils.rs:263-287`). There is no price term. The `/v1` API serves this per subnet as `stake_weight`.

This is a different number from [`global_weighted_stake`](#validators), which sums stake across subnets at the moving price for display. One has a price term and the other does not, so keep the names apart.

### Slippage quote

`GET /v1/quote/{netuid}?tao_in=` returns what a swap would pay out now. The pool is a weighted balancer. The swap first takes the fee off the input (`pallets/swap/src/pallet/swap_step.rs:55-56`). It then pays out, for an input `dx` after the fee into a reserve `x`, with output reserve `y`:

```
dy = y × (1 − (x / (x + dx)) ^ (w_in / w_out))
```

The weights come from the `SwapBalancer` storage item, as a `Perquintill` quote weight. The fee comes from `FeeRate`. The `domain` crate ports `Balancer` from `pallets/swap/src/pallet/balancer.rs`, including its rounding.

The response contains:

- `amount_out` in rao or alpha.
- `fee` in the input unit.
- `spot_price` and `effective_price`, both in rao per alpha.
- `price_impact`, which is `|effective_price − spot_price| / spot_price`.
- `as_of_block`, the block of the reserves.
- `weights_block`, the block of the weights and the fee.

The quote reads the reserves from the latest `subnet_price` row. It reads the weights and the fee from the latest `subnet_snapshot`, which is at most 100 blocks old. `weights_block` makes that age visible.

The port has to match the chain to the last rao. A differential test checks it.

1. Record `SwapRuntimeApi.sim_swap_tao_for_alpha` and `sim_swap_alpha_for_tao` results for every subnet at 20 blocks across the balancer era, with several input sizes each. Store them as fixtures.
2. Run the ported function on the same reserves, weights, and inputs.
3. Assert equal output for every case.

A property test also checks invariants on random reserves.

- `amount_out` is less than the output reserve.
- A larger input never pays out less.
- `price_impact` is between 0 and 1.

### Later analytics

These need the events that [chain data](02-chain-data.md) lists for later releases.

- **Registration cost and churn.** Burn cost per registration over time, UID turnover per subnet, and the median time a UID lasts.
- **Weight-setting cadence.** Time between `WeightsSet` or `WeightsRevealed` events per validator and subnet.
- **Yuma and Null consensus.** Dividend spread, validator count, and churn for subnets in each mode, starting from the `EpochConsensusSet` event.
- **Epoch timing.** Deferred and skipped epochs per subnet, from `EpochDeferred` and `EpochSkipped`.
