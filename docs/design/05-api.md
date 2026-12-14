# API

`bt-indexer serve` runs an Axum 0.8 HTTP server that reads from the database. It serves six data routes under `/v1`, plus the operational endpoints. This document covers the routes and their response types, readiness, the middleware stack, and shutdown. [Error handling](06-error-handling.md) covers the error types behind the error responses.

<a id="move-every-route-under-v1-planned"></a>
<a id="the-five-routes-served-today"></a>

## The data routes

The data routes sit under one `/v1` prefix. The operations routes have no version ([D51](../decisions.md#d51-serve-the-data-routes-under-v1-with-one-row-per-subnet-and-stakes-named-as-stakes)).

| Route | Returns | State |
|---|---|---|
| `GET /v1/subnets` | Every subnet with a pool, with its pool fields and its identity, paged | Served |
| `GET /v1/subnets/{netuid}` | One subnet, 404 if unknown | Served |
| `GET /v1/subnets/{netuid}/stakes` | The hotkeys with stake on the subnet, with yield, paged | Served |
| `GET /v1/validators` | The validators with stake, by rank, paged, with a filter | Served |
| `GET /v1/validators/{hotkey}` | One validator, 404 if unknown | Served |
| `GET /v1/validators/{hotkey}/stakes` | The hotkey's stake per subnet, with yield | Served |
| `/healthz`, `/readyz`, `/status`, `/openapi.json`, `/docs` | The operations routes | Served, with no version |

No other data path answers. The first design served `/pools`, `/validators`, `/subnets/{netuid}/validators`, `/validators/{hotkey}/subnets`, and `/v1/subnet-identities`. Those paths are gone, with no alias and no redirect, and each answers 404 like any unknown path.

[Analytics](08-analytics.md#numbers-the-data-routes-serve) defines how each value is computed.

### Conventions of every data route

These hold for every response of a data route.

- **Keys are snake_case.**
- **Each field has one JSON type.** An integer amount is a JSON string of decimal digits, so a JavaScript client does not lose digits above 2^53. A count, a ratio, or a rate is a JSON number.
- **The name of an amount ends in its unit** ([D53](../decisions.md#d53-end-every-amounts-name-in-its-unit-and-give-a-stake-its-value-at-the-pool-price)). `_rao` is rao, of which 10^9 make one TAO. `_alpha_raw` is raw alpha, of which 10^9 make one alpha of the row's subnet. No amount is a decimal string, and no field holds one unit on one row and another unit on the next.
- **A missing measurement is `null`, never `0`.** Every key is always present, also when its value is `null`.
- **A yield is an object,** `{"kind": "apy" or "apr", "net": number or null, "gross": number or null, "window_seconds": n, "points": n}`. `net` and `gross` are `null` when the covered span is under 7 days or the points are under the minimum ([analytics](08-analytics.md#the-yield-object)).
- **Accounts are SS58 strings with prefix 42.**
- **Ties break by a second key.** Equal rows are ordered by `hotkey`, or by `netuid` where the hotkey is fixed, so the order and `rank` are the same on every request ([D28](../decisions.md#d28-anchor-apy-on-the-indexed-head-and-break-rank-ties-by-hotkey)).
- **Every list has one envelope,** `{"data": [...], "as_of": {...}, "next_cursor": string or null}`, and every single item `{"data": {...}, "as_of": {...}}` ([the envelope](#the-envelope-and-as_of)).
- **A list is paged** by `limit` and `cursor` ([pages](#pages-cursors-and-filters)).
- **Every error is a problem body.** An error answers `application/problem+json` with the RFC 9457 fields, and has no envelope. `type` names the kind of error by one fixed URI ([problem types](#name-each-kind-of-error-by-one-type-uri)).
- **Input that the route cannot read answers 400** ([validation](#validate-every-path-and-query-value)). A malformed netuid or hotkey, a malformed `limit`, `cursor`, or `min_stake_rao`, a query parameter the route does not take, and a parameter given twice each answer 400. No malformed request answers 200.
- **A thing that does not exist answers 404,** by one rule ([validation](#validate-every-path-and-query-value)). A list under a netuid or a hotkey answers 404 when it has no row and the route of that netuid or hotkey answers 404 too. Every other empty list answers 200 with an empty `data`.

### The envelope and `as_of`

Every list is one object with three keys. A single item is one object with `data` and `as_of`, and has no `next_cursor`.

```json
{
    "data": [],
    "as_of": {
        "block": 9491000,
        "time": "2026-11-12T15:01:12Z",
        "sources": {
            "validators": {"block": 9491300, "time": "2026-11-12T16:01:12Z"},
            "epochs": {"block": 9491345, "time": "2026-11-12T16:10:12Z"},
            "baskets": {"block": 9491000, "time": "2026-11-12T15:01:12Z"}
        }
    },
    "next_cursor": null
}
```

- **`data`** holds the rows.
- **`next_cursor`** is the cursor of the next page, and `null` when no row follows ([pages](#pages-cursors-and-filters)).
- **`as_of`** says which blocks the rows are from. One rule holds on every route ([D52](../decisions.md#d52-put-every-list-in-one-envelope-and-say-in-as_of-where-each-job-stood)).

The rule of `as_of`:

- **`sources`** has one entry for each job whose rows the answer reads, under the job's name. The entry gives the last block the job committed and the chain time of that block. A job writes its rows and its checkpoint in one transaction, so its rows in the answer are its rows as of that block.
- **`block` and `time`** are those of the source with the lowest block. Every value in the response is from that block or a later one. A client that wants one answer to "how old can this be" reads `as_of.block`. A client that lines up two routes compares the entries of `sources`.
- **A job that has committed no block** is `null` in `sources` and does not count for `block`. When no source has committed, `block` and `time` are `null`.
- **`time` is `null` next to a block** while the time of that block is not stored. That is the case from `bt-indexer checkpoint set` until the job's next commit.

| Route | Sources |
|---|---|
| `GET /v1/subnets` | `prices`, `epochs`, `identities` |
| `GET /v1/validators` | `validators` |
| `GET /v1/subnets/{netuid}/stakes` | `validators`, `epochs`, and `prices`. At netuid 0, `validators` and `baskets` |
| `GET /v1/validators/{hotkey}/stakes` | `validators`, `epochs`, `baskets`, `prices` |

On `GET /v1/subnets`, the pool fields are from the block of `sources.prices`, and the identity is from the block of `sources.identities`. `epochs` is a source because it writes each registration, which bounds the day-ago row. `identities` runs every 100 blocks, so `as_of.block` is up to 100 blocks behind the prices. On a stake route, the stake is from `sources.validators`, its value off root from the price of `sources.prices`, an `apy` from `sources.epochs`, and an `apr` from `sources.baskets`.

`as_of` and the `ETag` come from the same `checkpoint` rows, which the request reads before the data rows ([the request](#answer-304-to-a-client-that-holds-the-newest-answer-and-encode-each-answer-once)). Two answers with one `ETag` therefore carry one `as_of`. When a job commits between the two reads, its rows in that answer are one commit newer than `as_of` says. They are never older. The next request reads the new checkpoint and answers with the new `as_of`.

`GET /v1/subnets/{netuid}` has the sources of `GET /v1/subnets`, and `GET /v1/validators/{hotkey}` those of `GET /v1/validators`.

### Pages, cursors, and filters

Three lists are paged: `GET /v1/subnets`, `GET /v1/validators`, and `GET /v1/subnets/{netuid}/stakes` ([D54](../decisions.md#d54-page-the-lists-by-a-cursor-on-the-sort-key-and-store-the-rank-with-the-snapshot)). `GET /v1/validators/{hotkey}/stakes` returns every row, at most one per subnet, and its `next_cursor` is always `null`.

| Parameter | Value | Without it |
|---|---|---|
| `limit` | A whole number from 1 to 1,000, the most rows of the page | 100 |
| `cursor` | The `next_cursor` of the page before | The first page |
| `min_stake_rao` | On `GET /v1/validators` only. A string of decimal digits. Only validators whose `weighted_stake_rao` is that many rao or more | Every validator with stake |

- **A `limit` outside 1 to 1,000 answers 400,** with the detail `limit must be a whole number from 1 to 1000`. It is not cut down to 1,000, so a client never gets fewer rows than it asked for without being told.
- **`next_cursor` is `null` on the last page.** Otherwise it is the cursor of the next page. A client follows it until it is `null`.
- **A cursor is opaque.** It holds the sort key of the last row of its page: the netuid for the subnets, the rank for the validators, and the stake with the hotkey for the stakes on a subnet. The next page starts after that key, through the index that gives the list its order, so page 30 costs what page 1 costs.
- **A cursor belongs to its route.** A text that is not a `next_cursor` of the route answers 400, with the detail `cursor is not a next_cursor of this route`. A cursor does not hold `limit` or a filter, so a client sends those again with each page, and may change them.
- **A cursor has no expiry and no snapshot.** A job can commit between two pages. The second page is then read from the newer rows, after the same key. `as_of` says so: the `sources` entry of the job that orders the list has another block than on the page before.

| List | What a client sees when the snapshot moves between two pages |
|---|---|
| `GET /v1/subnets` | The order is the netuid, which no commit changes. No subnet is repeated. A subnet registered meanwhile under a higher netuid than the cursor is on a later page, and one under a lower netuid is not seen |
| `GET /v1/validators` | The ranks continue without a gap: a page after rank 100 starts at rank 101 of the newer snapshot. A validator that crossed that boundary is seen twice or not at all. Compare `as_of.sources.validators.block` |
| `GET /v1/subnets/{netuid}/stakes` | The page starts after the stake and hotkey of the last row. A hotkey whose stake rose above that key is not seen, and one whose stake fell below it is seen twice. Compare `as_of.sources.validators.block` |

A client that needs one consistent list reads it again from the first page when that block changed. With `limit=1000` the validators are four pages.

- **`limit`, `cursor`, and the filter select rows,** so they are part of the answer's `Resource`, of its `ETag`, and of its place in the cache. A `limit` of 100 names the same answer as no `limit`. The cache stays within `api.response_cache_bytes` whatever cursors a client sends ([the cache](#answer-304-to-a-client-that-holds-the-newest-answer-and-encode-each-answer-once)).
- **Any other query parameter answers 400,** as does a parameter given twice ([validation](#validate-every-path-and-query-value)).

## The API reads and never writes

The server connects with the URL in `database.read_url`, as a role that only reads. A bug in a handler cannot change indexed data. The migrations grant `SELECT` on the tables the server reads to every role that may connect, and an `INSERT` or `UPDATE` fails with 42501. `serve` refuses to start when its role can write a table, and names the role and the table ([storage](04-storage.md#connect-as-a-writer-and-a-reader)).

The server keeps its own `PgPool`, sized by `api.db_max_connections` (default 20). It lets in at most `api.max_concurrent_requests` requests at once (default 20), which is never more than the pool serves ([Shed load instead of queueing](#shed-load-instead-of-queueing)). It reads `database.read_url`, and never `database.url`, the writer's URL that `ingest` reads. It binds to `api.listen_addr`, default `127.0.0.1:8080`, so that a first run is reachable from no other host. A deployment sets the address its reverse proxy reaches, such as `0.0.0.0:8080` in a container ([D61](../decisions.md#d61-bind-to-loopback-by-default-allow-only-get-and-head-in-cors-and-leave-the-per-client-limit-to-the-proxy)). `/metrics` is served on a separate port (`telemetry.metrics_addr`) that is not exposed to the public. Its default is `127.0.0.1:9100`, and `serve` overrides it to `127.0.0.1:9101`, because `ingest` exports on 9100 ([D31](../decisions.md#d31-export-ingest-metrics-on-9100-and-serve-metrics-on-9101)).

- Each connection sets `statement_timeout` from `api.statement_timeout`, default 5 s, so one slow query cannot hold a connection for long. `after_connect` with `SET statement_timeout = '5s'` and `PgConnectOptions::options([("statement_timeout", "5s")])` both set it on every pooled connection, and the second needs no extra round trip. A query cut by the timeout fails with SQLSTATE 57014 after 5.0 s.
- `api.acquire_timeout` is 2 seconds by default. That is shorter than `api.request_timeout`, 10 seconds by default, so a request that cannot get a connection fails with 503 instead of waiting out its whole budget. `serve` refuses to start when `api.acquire_timeout` or `api.statement_timeout` is 0 or not shorter than `api.request_timeout`, and when `api.max_concurrent_requests` is 0. A request that was let in waits for a connection only in the two cases that [Shed load instead of queueing](#shed-load-instead-of-queueing) names.

The server does not depend on the `chain` crate. It keeps serving while the node is down, and `/status` and `/readyz` then report the lag.

### Write each read so it uses an index

These forms used the indexes in `EXPLAIN` at synthetic release 1 sizes (4,644,000 price rows, 3,072,000 epoch rows, 28,000 basket rows, 5,000 validators and 40,000 validator-subnet rows), measured on 2026-11-12.

- **The day-ago row of `/v1/subnets`.** Take each netuid at the tip, then `CROSS JOIN LATERAL (SELECT ... FROM subnet_price p WHERE p.netuid = c.netuid AND p.ts > tip − 26 h AND p.ts <= tip − 24 h ORDER BY p.ts DESC LIMIT 1)`. It reads one row per netuid through the primary key in 1.3 to 2.1 ms. The statement also joins `subnet` and keeps only rows with `p.block_number >= registered_block`, and joins `subnet_identity` by its primary key. Both were added after the measurement. `DISTINCT ON (netuid)` read 77,400 rows and sorted them, 31 to 44 ms.
- **The tip.** The newest `subnet_price` row comes from the `ts DESC` index that `create_hypertable` adds, in 0.22 ms.
- **The rows at the tip block of `/v1/subnets`.** Ask for `s.ts = tip.ts AND s.block_number = tip.block_number`. Every row of a block has the block's time, and the planner can count the rows of one time, so it reads them through the `ts DESC` index and sorts them by netuid. A range that starts a minute before the tip has no count the planner knows. The plan kept from the sixth run of a prepared statement then walked the whole primary key in the order of the netuid, 21.0 ms against 2.1 ms on the rows of the [route benchmark](../../README.md#benchmark-of-the-data-routes).
- **`/v1/subnets/{netuid}/stakes`** uses `(netuid, alpha_stake DESC, hotkey)`, 1.2 ms for a whole subnet. **`/v1/validators/{hotkey}/stakes`** uses the `validator_subnet` primary key, 0.04 ms.
- **`/v1/validators`** reads a page through the index of the unique constraint on `rank`, as `rank > $1 ORDER BY rank LIMIT $2`. This read was not measured. The whole list through the `(global_weighted_stake DESC, hotkey)` index, which migration `0013` drops, took 0.72 ms.
- **A page starts at its place in the index.** The stakes of a subnet come after a key as `alpha_stake <= $3 AND (alpha_stake < $3 OR hotkey > $4)`. The first comparison bounds the index scan, and the second drops the rows of an equal stake that the page before held. The first page sends a stake no row can exceed and an empty hotkey, so every page runs the same statement with the same plan. A form with `$3 IS NULL OR ...` would let a generic plan scan from the start of the subnet.
- **The price of a stake's subnet.** Each stake statement reads the newest `ts` of `subnet_price` and then one row per subnet through the primary key `(netuid, ts)`.
- **What the stakes of one subnet share.** The price, the `epochs` checkpoint, the registration, and the epochs of the span are the same for every row of `/v1/subnets/{netuid}/stakes`. The statement reads them once, in a `MATERIALIZED` common table expression of one row, and joins that row to each stake. Joined to each stake instead, the plan kept from the sixth run of a prepared statement expects one stake and reads the newest price again for each, 107 ms for 1,000 stakes against 2.2 ms on the rows of the route benchmark.
- **Stake and take in one statement.** The subnet and hotkey routes read `alpha_stake` from `validator_subnet` and `take` from `validator`. Read both in one statement with a join. Two statements can straddle a `validators` commit and pair a new stake with an old take. The same statement reads everything the epoch APY of the row is computed from, so those parts cannot straddle a commit of `epochs` either.
- **The sums behind an epoch APY** are not computed by a request. The `epochs` job stores them in `stake_yield` and `yield_span` in each of its commits ([storage](04-storage.md#stake-yields)). The stake statement joins `checkpoint`, `subnet`, `yield_span`, and `stake_yield` by their primary keys, so a route off the root subnet sends one statement. On generated rows where one subnet holds 598,000 `epoch_dividend` rows in its span, 1,000 paid hotkeys, and 594 stakes, that statement took 1.4 ms. The four statements it replaces took 372 ms together, of which the sums took 370 ms. For a hotkey with stake on 128 subnets it took 0.5 ms, against 68 ms for the sums it replaces. Each figure is the median of runs 7 to 12 of a prepared statement in `psql`, in three sessions, with the rows in memory ([D48](../decisions.md#d48-store-the-sums-behind-an-epoch-apy-and-bring-them-up-to-date-in-every-commit-of-the-epochs-job)).
- **Root APR rows** use the `basket_snapshot` primary key `(hotkey, ts)`, 0.31 ms. Since migration `0014` its index holds every column, so the read does not visit the heap and needs no sort ([D62](../decisions.md#d62-keep-every-column-of-a-basket-snapshot-in-the-index-of-its-primary-key)). On the rows of the route benchmark the sums of 100 hotkeys took 34.5 ms, against 50.5 ms through the heap.

### `GET /v1/subnets`

`data` holds one object per subnet that has a pool. It takes `limit` and `cursor`.

| Field | JSON type | Unit and format | Null |
|---|---|---|---|
| `netuid` | number | The subnet id | Never |
| `price_rao` | string | Rao per whole alpha, an integer. `"23400000"` is 0.0234 TAO per alpha | Never |
| `price_change_1d` | number or null | The ratio `(price − day-ago price) / day-ago price`, so a rise of 5 % is `0.05` and a fall to a third is `-0.6666666666666666`. `0` means the price is the same | When the subnet has no day-ago row, and when the day-ago price is 0 |
| `tao_reserve_rao` | string | Rao, an integer. The TAO in the pool | Never |
| `alpha_reserve_alpha_raw` | string | Raw alpha, an integer. The alpha in the pool | Never |
| `alpha_out_alpha_raw` | string | Raw alpha, an integer. The alpha outside the pool, which stakers hold | Never |
| `market_cap_rao` | string | Rao, an integer. `price_rao × (alpha_reserve_alpha_raw + alpha_out_alpha_raw) / 10^9`, floored | Never |
| `volume_1d_rao` | string or null | Rao, an integer. The rise of the chain's lifetime volume since the day-ago row. `"0"` means nothing traded | When the subnet has no day-ago row, and when the lifetime volume went down |
| `day_ago_block` | number or null | The block of the day-ago row | When the subnet has no day-ago row |
| `identity` | object or null | The identity the subnet's owner set, with the fields below | When the subnet has no `SubnetIdentitiesV3` entry |
| `identity.name`, `.description`, `.url`, `.github_repo`, `.discord`, `.contact`, `.logo_url`, `.additional` | string or null | The identity text, decoded as in [text fields](08-analytics.md#text-fields) | When the field is empty after trimming |
| `identity.updated_at_block` | number | The block at which the identity last changed | Never |

Rows and windows:

- **The tip** is the newest `subnet_price` row by `ts`. It gives the tip block and the tip time.
- **One row per subnet** comes from the rows at exactly the tip block. A subnet with no row at the tip block is left out. Root (netuid 0) has no pool, so it never appears.
- **The day-ago row** for a subnet is its newest row with `tip time − 26 h < ts ≤ tip time − 24 h`. The window is anchored on the tip time, not on the wall clock.
- **Order** is `netuid` ascending.
- A subnet younger than about 24 hours, or one with a gap in the 24 to 26 hour window, has no day-ago row. Its `price_change_1d`, `volume_1d_rao`, and `day_ago_block` are `null`, so a client can tell a missing measurement from a flat day.
- The chain only adds to a subnet's lifetime volume. When the day-ago row holds a larger value than the tip row, `volume_1d_rao` is `null`, and the handler logs one warning with the netuid and both values.
- **The identity** comes from `subnet_identity`, which the `identities` job replaces every 100 blocks. A subnet whose identity fields are all empty has an `identity` object with every text field null. A subnet with no entry has `"identity": null`. An identity whose netuid has no pool at the tip block is not served, which holds for root and for a subnet removed since the last `identities` snapshot.

### `GET /v1/subnets/{netuid}`

`data` is one object, the row that `GET /v1/subnets` holds for the netuid.

- **`netuid`** must be the decimal digits of a number from 0 to 65,535. Any other value gets 400, with the detail `the netuid is not a whole number from 0 to 65535`.
- **A netuid with no pool at the tip block** answers 404, with the detail `subnet not found`. That holds for root, for a netuid that was never registered, and for a subnet that was removed.
- The read is the list's statement for the one netuid, so both routes serve the same row.

### `GET /v1/validators`

`data` holds one object per validator. It takes `limit`, `cursor`, and `min_stake_rao`.

| Field | JSON type | Unit and format | Null |
|---|---|---|---|
| `hotkey` | string | SS58, prefix 42 | Never |
| `name` | string or null | The identity name of the hotkey's owner, decoded as in [text fields](08-analytics.md#text-fields) | When the hotkey has no owner, the owner has no identity, or the name is empty |
| `weighted_stake_rao` | **string** | Rao, an integer. One figure for the hotkey's stake over every subnet: each subnet's stake at the subnet's moving price, and the root stake times the chain's TAO weight. It is not the chain's stake weight, and not the sum of the `stake_value_rao` of the hotkey's stakes ([analytics](08-analytics.md#validators)) | Never |
| `nominators` | number | An integer count of coldkeys | Never |
| `active_subnets` | number | An integer count of subnets | Never |
| `rank` | number or null | An integer from 1 to N, as the `validators` job stored it with the snapshot | On `GET /v1/validators/{hotkey}`, for a validator with a `weighted_stake_rao` of 0. Never in the list |

Rows and order:

- **Filter.** Only validators with a `weighted_stake_rao` above 0.
- **Order.** `weighted_stake_rao` descending, then `hotkey` ascending.
- **Rank.** The row's position in that order among every validator with stake. `min_stake_rao` does not change it: the validators at or above a stake are the first ranks, so a filtered list is the first ranks of the whole list.
- **Order of the pages.** By `rank`. The read goes through the unique index on `rank`.

### `GET /v1/validators/{hotkey}`

`data` is one object with the fields of a row of `GET /v1/validators`.

- **`hotkey`** must be an SS58 address with prefix 42. Any other value gets 400.
- **A hotkey with no `validator` row** in the newest snapshot answers 404, with the detail `validator not found`.
- A validator with a `weighted_stake_rao` of 0 is served here, with a `rank` of `null`, and is not in the list.

### `GET /v1/subnets/{netuid}/stakes`

`data` holds one object for every hotkey with stake on the subnet. It takes `limit` and `cursor`.

| Field | JSON type | Unit and format | Null |
|---|---|---|---|
| `hotkey` | string | SS58, prefix 42 | Never |
| `stake_alpha_raw` | **string** | Raw alpha, an integer, from `TotalHotkeyAlpha(hotkey, netuid)`. At netuid 0 the stake is TAO, and this is its rao | Never |
| `stake_value_rao` | string or null | Rao, an integer. The TAO value of the stake: `stake_alpha_raw × price_rao / 10^9`, floored, at the subnet's `price_rao` of `GET /v1/subnets`. At netuid 0 it equals `stake_alpha_raw` | When the subnet has no price at the newest block of `subnet_price` |
| `yield` | object | The yield of the stake, with the fields below | Never |
| `yield.kind` | string | `"apy"`, a rate compounded per epoch, on every subnet but root. `"apr"`, a simple rate, at netuid 0, where it is the APR of the validator's root basket | Never |
| `yield.net` | number or null | A fraction, so 0.59 means 59 %, net of the validator's take | When `window_seconds` is under 604,800 (7 days), and when the span holds too few points |
| `yield.gross` | number or null | A fraction, before the take | Where `net` is null, when the take is 100 %, and always for an `apr` |
| `yield.window_seconds` | number | The seconds of chain time the value is annualized over. The span ends at the newest block the job has indexed. It starts 30 days earlier, or where the job's history starts, or where the subnet was registered, whichever is latest | Never. 0 when the span is unknown |
| `yield.points` | number | The earning epochs of the stake in the span, for an `apy`. The basket snapshots of the validator in the span, for an `apr` | Never |

Every key of `yield` is always present, also when a value is null. For example, 12 hours after a start at the head:

```json
{"hotkey": "5C62Ck4UrFPiBtoCmeSrgF7x9yv9mn38446dhCpsi2mLHiFT",
 "stake_alpha_raw": "1000", "stake_value_rao": "23",
 "yield": {"kind": "apy", "net": null, "gross": null, "window_seconds": 43200, "points": 11}}
```

Input, rows, and order:

- **`netuid`** must be the decimal digits of a number from 0 to 65,535. Any other value gets 400.
- **A netuid with no stake** answers 404, with the detail `subnet not found`, when `GET /v1/subnets/{netuid}` answers 404 for it. A subnet with a pool and no stake answers 200 with an empty `data`. Root has no pool and always exists, so `/v1/subnets/0/stakes` never answers 404. A subnet with stake is served also when it has no pool.
- **Filter.** Only rows with stake above 0 on that subnet.
- **Order.** `stake_alpha_raw` descending, then `hotkey` ascending. Every row has the subnet's price, so this is also the order by value.
- A `net` of `0` means the subnet is measurable and the validator earned nothing. `null` means there is not enough data. [Analytics](08-analytics.md#the-covered-span) defines the span, the 7-day minimum, the 10-epoch rule, and the root APR rules.

**How fresh a yield is.** Every part of a yield is as of the last commit of its job, `epochs` for an `apy` and `baskets` for an `apr`. The span ends at the last block of that commit. An epoch counts when it lies inside the span at that block, so an epoch that has left the 30 days no longer counts, also when its subnet ran no new epoch since. The gross sum uses the take that `validator` held at that commit, and gross is `null` when the take that the request reads is 100%. `window_seconds` is computed from the job's checkpoint row when the request is read. The sums behind an `apy` are stored, and the `epochs` job brings them up to date in the transaction of every commit, so a request never reads a sum that is behind the checkpoint it reads ([storage](04-storage.md#stake-yields)). While `epochs` is stopped, its yields stay as of its last commit, as its checkpoint does. The same rule holds for `GET /v1/validators/{hotkey}/stakes`.

### `GET /v1/validators/{hotkey}/stakes`

`data` holds one object per subnet the hotkey has stake on. It is not paged: a hotkey has at most one row per subnet, and the order by value is computed over all of them.

| Field | JSON type | Unit and format | Null |
|---|---|---|---|
| `netuid` | number | The subnet id | Never |
| `stake_alpha_raw` | **string** | Raw alpha of the row's subnet, an integer. At netuid 0 the stake is TAO, and this is its rao | Never |
| `stake_value_rao` | string or null | As in `GET /v1/subnets/{netuid}/stakes`, at the price of the row's subnet | As there |
| `yield` | object | As in `GET /v1/subnets/{netuid}/stakes`. Each row has the span of its own subnet | As there |

Input, rows, and order:

- **`hotkey`** must be an SS58 address with prefix 42. Any other value gets 400, with the detail `the hotkey is not an SS58 address with prefix 42`, so a typo does not look like a hotkey with no stake.
- **A hotkey with no stake** answers 404, with the detail `validator not found`, when `GET /v1/validators/{hotkey}` answers 404 for it. A validator of the newest snapshot with no stake answers 200 with an empty `data`.
- **Filter.** Only rows with stake above 0.
- **Order.** `stake_value_rao` descending, then `netuid` ascending. A row whose value is `null` comes last. Raw alpha of two subnets has two prices, so the order does not compare `stake_alpha_raw`.
- If the hotkey has root stake, the netuid 0 row appears, with a yield of kind `apr` and a null `gross`.

<a id="freeze-the-compat-dtos"></a>

## Write the response types by hand

The data routes live in `crates/api/src/v1/`, one module per route. Each response type is a plain struct with `Serialize`, written by hand to match the tables above.

```rust
#[derive(Serialize, ToSchema)]
pub struct SubnetStakeDto {
    pub hotkey: Hotkey,                      // serializes as the SS58 prefix-42 string
    pub stake_alpha_raw: AmountString,       // integer as a JSON string
    #[schema(required = true)]
    pub stake_value_rao: Option<AmountString>,
    #[serde(rename = "yield")]
    pub stake_yield: YieldDto,
}

#[derive(Serialize, ToSchema)]
pub struct YieldDto {
    pub kind: YieldKindDto,                  // "apy" or "apr"
    #[schema(required = true)]
    pub net: Option<f64>,                    // null, never omitted
    #[schema(required = true)]
    pub gross: Option<f64>,
    pub window_seconds: u64,
    pub points: u64,
}

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(subnets::list))
        .routes(routes!(subnets::one))
        .routes(routes!(subnet_stakes::list))
        .routes(routes!(validators::list))
        .routes(routes!(validators::one))
        .routes(routes!(validator_stakes::list))
}

/// What every data handler returns: 304, or the body with its `ETag` and `Cache-Control`.
/// `read` gets the checkpoint rows and the `as_of` they give, and returns the body to encode.
async fn answer<T: Serialize, F: Future<Output = Result<T, ApiError>>>(
    s: &AppState,
    resource: Resource,
    asked: &Asked,
    read: impl FnOnce(Reading) -> F,
) -> Result<Response, ApiError>;

/// The body of every list.
#[derive(Serialize, ToSchema)]
pub struct List<T> {
    pub data: Vec<T>,
    pub as_of: AsOf,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

pub fn router(state: AppState) -> Router {
    let cfg = &state.config;
    let (data, data_doc) = v1::routes().split_for_parts();
    let (ops, ops_doc) = ops::routes(cfg).split_for_parts(); // /status, /healthz, /readyz
    data
        .layer(middleware::shed(cfg.max_concurrent_requests, cfg.request_timeout)) // data routes only
        .merge(ops)
        .merge(docs(data_doc, ops_doc))          // /docs and /openapi.json
        .fallback(|| async { ApiError::NotFound { resource: "route" } })
        .method_not_allowed_fallback(|| async { ApiError::MethodNotAllowed })
        .layer(middleware::common())             // every route
        .with_state(state)
}

#[derive(Clone)]
pub struct AppState {
    db: PgPool,
    config: Arc<ApiConfig>,
}
```

`OpenApiRouter`, `routes!` and `split_for_parts` come from `utoipa-axum` 0.3.0. [Middleware stack](#middleware-stack) gives the layers inside `shed` and `common`. The two-part router, with shed data routes and unshed ops routes, compiles and serves with axum 0.8.9.

- `AmountString` wraps a `u128` and serializes it as a string, so no amount can reach JSON as a number ([D27](../decisions.md#d27-hold-amounts-in-u128-and-write-the-format-helpers-lint-clean)). It is made only from the typed amounts of `bt-domain`, through `From<Rao>`, `From<RaoSum>`, and `From<Alpha>`, and the name of the field that holds it ends in the unit of the amount ([D81](../decisions.md#d81-give-each-unit-its-own-type-from-the-decode-to-the-json-field)). The `weighted_stake_rao` of a validator is a `RaoSum`. A stored `NUMERIC(39,0)` of 18,446,744,073,709,551,620 serves only through it. A plain `u128` field serializes as a JSON number, and a JavaScript client reads a number above 2^53 with its last digits wrong.
- `Option<f64>` serializes `None` as `null`. No field carries `skip_serializing_if`, so every key is always present.
- serde prints a float in the shortest form that reads back to the same value. The APY sums run in an order that SQL does not fix, so a value can differ between two plans in the last digit. Tests compare floats with a tolerance.

Router tests in `crates/api/tests/v1/` pin each route's body on seeded rows. [Quality](09-quality.md#pin-each-routes-rules-with-a-router-test) describes them.

## Validate every path and query value

Handlers receive domain types, not strings. Extractors in `extract.rs` parse and validate the path and the query before the handler runs, and answer 400 with a problem body for anything they cannot read ([D55](../decisions.md#d55-refuse-input-a-route-cannot-read-and-answer-404-for-a-list-whose-parent-does-not-exist)).

- `NetuidPath` accepts the decimal digits of a number from 0 to 65,535, so `+7`, `0x7`, `-1`, and `70000` answer 400. `limit` and `min_stake_rao` take only decimal digits by the same rule, so `limit=%2B5` and `min_stake_rao=%2B1` answer 400. Rust's `str::parse` alone takes a leading `+`. The netuid is stored as `INTEGER`, so no value in that range can overflow a column.
- `HotkeyPath` accepts an SS58 address with prefix 42. Any other value answers 400, so a typo, which the SS58 checksum catches, does not look like a hotkey with no stake.
- `ApiQuery<T>` takes the names of the query parameters from `T`'s `IntoParams`, which also documents them in `openapi.json`. A name that `T` does not document answers 400, and so does a name given twice. A route that takes no parameter reads `ApiQuery<NoQuery>`, which documents none. Axum's `Query` ignores both cases, so a typo such as `min_stake=1` would answer the whole list without the filter.
- Each value is then parsed by the handler, which writes the detail: `limit`, `cursor`, and `min_stake_rao` ([pages](#pages-cursors-and-filters)).
- Axum's own rejections return plain text. The extractors turn every rejection into `ApiError`, so a bad path or query answers in the same format as every other error.
- The ops routes `/healthz`, `/readyz`, and `/status` take no parameter and ignore a query string, so a probe that adds one still gets its answer.

One rule decides between 404 and an empty list. A route that returns one item answers 404 when the item does not exist. A list under a parent, `GET /v1/subnets/{netuid}/stakes` and `GET /v1/validators/{hotkey}/stakes`, answers 404 when it has no row and the parent's own route answers 404 too. Root is the one exception, because it has no pool and always exists. The parent is checked only for an empty answer, so a list with rows costs no extra statement. A list with no parent, such as `GET /v1/validators?min_stake_rao=...`, answers 200 with an empty `data`.

| Request | Answer |
|---|---|
| `/v1/subnets/7/stakes` for a subnet with a pool and no stake | 200, empty `data` |
| `/v1/subnets/99/stakes` for a netuid with no pool and no stake | 404 `subnet not found` |
| `/v1/subnets/0/stakes` with no root stake | 200, empty `data` |
| `/v1/validators/{hotkey}/stakes` for a validator of the snapshot with no stake | 200, empty `data` |
| `/v1/validators/{hotkey}/stakes` for a hotkey not in the snapshot | 404 `validator not found` |
| `/v1/subnets/+7/stakes`, `/v1/validators/notahotkey/stakes` | 400 |
| `/v1/subnets?min_stake=1`, `/v1/subnets/7?limit=5`, `/v1/subnets?limit=1&limit=2` | 400 |

## Name each kind of error by one `type` URI

Every error body is an RFC 9457 problem document. A client branches on `type`, never on `detail`, which is a sentence for a person and may change ([D56](../decisions.md#d56-name-each-kind-of-error-by-one-fixed-type-uri)).

```json
{
    "detail": "limit must be a whole number from 1 to 1000",
    "invalid_params": [{"name": "limit", "reason": "limit must be a whole number from 1 to 1000"}],
    "status": 400,
    "title": "Bad Request",
    "type": "/problems/invalid-parameter"
}
```

| `type` | Status | When | `Retry-After` |
|---|---|---|---|
| `/problems/invalid-parameter` | 400 | A path or query value cannot be read, or the query holds a parameter the route does not take or one twice. `invalid_params` names the parameter | No |
| `/problems/not-found` | 404 | No route, subnet, or validator by that name | No |
| `/problems/method-not-allowed` | 405 | The route answers `GET` and `HEAD` only. `Allow` lists them | No |
| `/problems/overloaded` | 503 | As many data requests run as `api.max_concurrent_requests` allows, or the pool stayed full | `1` |
| `/problems/unavailable` | 503 | The database does not answer, or a query ran past `statement_timeout` | `1` |
| `/problems/not-ready` | 503 | `/readyz` only. `detail` lists each failed check | No |
| `/problems/timeout` | 504 | The request ran past the request timeout | No |
| `/problems/internal` | 500 | Anything else. The log holds the cause, the body never does | No |

- **The URIs are fixed.** A new kind gets a new URI. An existing URI keeps its meaning while `/v1` is served. They are references relative to the server, and the server serves no page at them. `openapi.json` lists them as the `enum` of the `ProblemType` schema.
- **`title` is the reason phrase of `status`,** such as `Bad Request`, and `status` repeats the HTTP status.
- **`invalid_params`** is present only on `/problems/invalid-parameter`. It holds one entry, with the name of the path or query parameter and the same sentence as `detail`.
- **The body has no `instance`.** The `x-request-id` header names the request, and the log line of a 500 or a 503 carries the same id in its span.

## GET /status

`GET /status` is for operators and for scripts. It is an operations route, so it stays unversioned. It reads the `checkpoint`, `chain_head`, and `job` tables on every request and returns the same numbers as `bt-indexer status`. One request runs at a time, and another one sent meanwhile answers `server overloaded` ([middleware stack](#middleware-stack)). [Ingestion](03-ingestion.md#see-where-every-job-is) describes the tables and the other places progress shows up.

```json
{
    "chain": {
        "finalized_block": 9491345,
        "finalized_time": "2026-11-12T16:10:12Z"
    },
    "ready": false,
    "not_ready": ["epochs: 41345 blocks behind"],
    "disabled": ["baskets"],
    "workers": [
        {
            "worker": "prices",
            "enabled": true,
            "mode": "live",
            "start": "window:2d",
            "start_block": 9469262,
            "history_seconds": 264972,
            "last_block": 9491343,
            "last_block_time": "2026-11-12T16:09:48Z",
            "target_block": 9491345,
            "lag_blocks": 2,
            "percent_done": 100.0,
            "blocks_per_sec": 0.1,
            "eta_seconds": null,
            "last_commit_time": "2026-11-12T16:10:08Z",
            "last_commit_age_seconds": 4
        },
        {
            "worker": "epochs",
            "enabled": true,
            "mode": "backfill",
            "start": "window:31d",
            "start_block": 9260462,
            "history_seconds": 2274456,
            "last_block": 9450000,
            "last_block_time": "2026-11-06T22:21:36Z",
            "target_block": 9491345,
            "lag_blocks": 41345,
            "percent_done": 82.1,
            "blocks_per_sec": 21.9,
            "eta_seconds": 1888,
            "last_commit_time": "2026-11-12T16:10:11Z",
            "last_commit_age_seconds": 1
        }
    ]
}
```

- **`lag_blocks`** is the distance from `last_block` to the newest block the job's schedule selects at or below the finalized head. For an every-block job that is the head itself. For `validators`, which runs at multiples of 100, a job that has committed block 9,491,300 has a lag of 0 until the head reaches 9,491,400. Without this rule a healthy 100-block job would always look up to 99 blocks behind.
- **`percent_done`** is `(last_block − start_block) / (newest_scheduled(schedule, head) − start_block) × 100`, and 100 when that divisor is not positive. Against the raw head, a caught-up `validators` job would print 0 % and a caught-up `baskets` job 99.85 % ([D20](../decisions.md#d20-measure-lag-and-readiness-against-the-schedule)).
- **`last_block`**, **`last_block_time`**, and **`target_block`** are `null` before the job's first commit. `last_block_time` is also `null` after `bt-indexer checkpoint set`, until the next commit.
- **`mode`** is derived from `last_block` and the head by the rule of `/readyz`: `backfill` while the job is behind, and `live` otherwise. It is `null` when `lag_blocks` is.
- **`eta_seconds`** is `lag_blocks / blocks_per_sec` in backfill mode, and `null` in live mode.
- **`ready`** and **`not_ready`** give the result of the readiness check below, with one line per failure. A short history is not a failure.
- **`history_seconds`** is the chain time from the first block the job committed to `last_block`. [Report readiness apart from history](#report-readiness-apart-from-history) says what it tells an operator.
- **`disabled`** names the jobs that `jobs.<name>.enabled` turns off. `ingest` does not run them, and the readiness check does not count them. Such a job has an entry in `workers` only when it ran before, and that entry has `"enabled": false`.
- **`start`** is the `jobs.<name>.start` setting that gave `start_block`. It is `null` for a row from before the setting was stored, until the next start of `ingest` ([ingestion](03-ingestion.md#start-each-job-where-its-setting-says)).

One function in `bt-domain`, `progress(checkpoint, schedule, head)`, computes these fields from a checkpoint row, the job's `Schedule`, and the head row. The checkpoint row does not hold the schedule, so `bt-domain` also holds the enum `JobName`, whose `schedule()` gives each job's `Schedule`, and every caller reads it. `bt-indexer status`, `GET /status`, `/readyz`, and the progress log line all call the same function, so they agree.

## Report readiness apart from history

- **`/healthz`** returns 200 while the process runs, also while the data routes shed load. Docker or Kubernetes uses it to restart a stuck process. The shed layers wrap only the data routes, so a busy process is not restarted ([middleware stack](#middleware-stack)).
- **`/readyz`** says whether to send traffic to this process. It returns 200 with an empty body when the checks below pass. Otherwise it returns 503 with a problem body whose `detail` lists each failure, separated by `; `. A load balancer uses it to stop sending traffic, and the `ApiNotReady` alert pages on it.

`/readyz` runs these checks in order ([D46](../decisions.md#d46-make-readiness-mean-that-the-jobs-follow-the-head-and-report-each-jobs-history-apart-from-it)). Each of the first three stops the probe when it fails. The last three run for every job, and `detail` lists every job that fails one:

| Check | Failure in `detail` |
|---|---|
| The database answers `SELECT 1` within one second | `database: no answer to SELECT 1 within 1 s`, or `database: unavailable` |
| The database holds the migrations of this binary, and no later one but those named `additive` | `database: migrations do not match this binary` |
| The head tracker has written a head | `chain: no finalized head yet` |
| Every job that `ingest` runs has a checkpoint row | `epochs: no checkpoint` |
| Every such job is not behind | `epochs: 41345 blocks behind` |
| Every such job has committed a block | `prices: no block committed` |

A job is behind when `last_block < newest_scheduled(schedule, head − 50)`, the rule that also puts it in `backfill` ([D20](../decisions.md#d20-measure-lag-and-readiness-against-the-schedule), [D70](../decisions.md#d70-derive-a-jobs-mode-and-use-one-rule-for-a-job-that-is-behind)). No setting changes the 50. The test reads the lag against the schedule, not the raw head. For `validators` and `identities` (every 100 blocks) and `baskets` (every 500), the lag at the raw head jumps to 100 or 500 when the head reaches the next scheduled block. A limit on that lag would fail `/readyz` from that block until the snapshot commits, every cycle. On synthetic heads, a healthy job stays ready at 9,612,400 and 9,612,500, and a real lag at 9,612,451 still fails.

A job that started at the head has a lag of 0 before its first commit, and its table is empty. The last check keeps `/readyz` at 503 until that commit, which took 131 s for a `validators` snapshot at 8 in flight.

A job that `jobs.<name>.enabled` turns off is not checked. `serve` checks the migrations at its start too, by the same rule. The probe checks them again because a newer `migrate` can run while an older `serve` serves. After an additive migration it stays ready, and after any other it answers 503 until the new `serve` replaces it ([storage](04-storage.md#deploy-in-this-order)).

**How far back a job's history reaches is not a readiness check.** A deployment that starts every job at the head answers 200 once each job has committed its first block. What a short history changes is one kind of value, and the response that holds the value says so. A yield whose covered span is under 7 days is `null`, and `window_seconds` gives the span behind every other yield ([D40](../decisions.md#d40-annualize-a-yield-over-the-span-the-indexer-covers)). A 24-hour price change with no row a day back is `null`.

An operator reads the history of each job in three places:

- `history_seconds` of each worker in `GET /status`, next to `start`, the setting that the history was configured with.
- The gauge `bt_history_seconds{worker}`, which the API sets every 10 seconds ([observability](07-observability.md#api)).
- `window_seconds` of a yield.

`history_seconds` is `last_block_time` minus the chain time of the first block the job committed. It grows during a backfill and keeps growing once the job is live. It is `null` while one of the two times is not known: before the first commit, after `bt-indexer checkpoint set` until the next commit, and for a row from before the time was stored that has no stored row to take it from.

| Job | What its `history_seconds` tells |
|---|---|
| `prices` | The 24-hour change of `/v1/subnets` reads a row from 24 to 26 hours before the newest one, so it needs 86,400 |
| `epochs` | The APY of a subnet stake is `null` under 604,800 (7 days), and its window is whole at 2,592,000 (30 days) |
| `baskets` | The same two values for the APR of a root stake |
| `validators`, `identities` | Nothing. Each keeps only its newest snapshot |

The value counts chain time, not rows. A table with a retention policy holds no more than its window plus 2 days back from its job's checkpoint, whatever a long history says ([storage](04-storage.md#drop-old-chunks-by-the-chain-time-of-each-job)). No route reads more than the last 30 days.

## Middleware stack

The stack has two parts ([D25](../decisions.md#d25-shed-load-on-the-compat-routes-and-do-not-rate-limit-or-cache-in-process)). The common part wraps every route, the ops routes `/healthz`, `/readyz` and `/status` included, and is applied with `Router::layer` after `.fallback(...)` and `.method_not_allowed_fallback(...)`. The shed part wraps the data router only, inside the common part. A data request therefore passes through every layer of the common part and then every layer of the shed part, in the order of the two tables below. Under overload the data routes shed while the ops routes keep answering, so Docker or Kubernetes does not restart a process that is only busy. With a limit of 4 and 8 requests in flight, the first design's `/pools` answered 503, `/healthz` 200, `/status` 200, `/nope` a 404 problem body, and a slow data request 504.

The common part, from the outside in:

| Layer | Crate | Setting |
|---|---|---|
| `map_request(plain_request_id)` | our middleware | Removes the client's `x-request-id` unless it is one value of 1 to 64 bytes of ASCII letters, digits, `.`, `_` and `-` ([D90](../decisions.md#d90-keep-a-client-request-id-only-when-it-is-short-and-plain)). The id goes into every log line of the request, so a client cannot write anything else there |
| `SetRequestIdLayer::x_request_id(MakeRequestUuid)` | `tower-http` | Sets `x-request-id` to a UUID if the request has none, and keeps the client's value otherwise |
| `TraceLayer::new_for_http()` | `tower-http` | One span per request. See [observability](07-observability.md) |
| HTTP metrics, `axum::middleware::from_fn(http_metrics)` | our middleware | Records the request count and latency by `MatchedPath`, and `route="unmatched"` when no route matched |
| `PropagateRequestIdLayer::x_request_id()` | `tower-http` | Copies `x-request-id` to the response |
| `CorsLayer::new()` | `tower-http` | Any origin, any request header, and every response header exposed, for `GET` and `HEAD` only. A preflight for another method gets `access-control-allow-methods: GET,HEAD`, so a browser does not send it. It sits outside every layer that can fail, so a 503 or a 504 also carries the CORS headers |
| `CatchPanicLayer::custom(panic_response)` | `tower-http` | Turns a handler panic into `ApiError::Internal`, a 500 problem response. A panic does not leak a concurrency permit |
| `CompressionLayer::new()` | `tower-http` | gzip, for a body that is not encoded yet. A data route sends its body already in gzip, from the cache, and the layer passes it on |

The shed part, applied with `.layer(...)` to the data router, from the outside in:

| Layer | Crate | Setting |
|---|---|---|
| `HandleErrorLayer::new(middleware_error)` | `axum` | Maps an overload error to `ApiError::Overloaded` (503 with `Retry-After: 1`) and an elapsed timeout to `ApiError::Timeout` (504) |
| `tower::timeout::TimeoutLayer::new(d)` | `tower` | `api.request_timeout`, 10 seconds by default. The `tower` layer returns an error that `HandleErrorLayer` maps. tower-http's `TimeoutLayer::new` is deprecated since 0.6.7 and answers 408 with no body and no content type, so the stack uses the `tower` layer |
| `.load_shed()` | `tower` | Rejects a request at once when the concurrency limit is full |
| `GlobalConcurrencyLimitLayer::new(n)` | `tower` | `api.max_concurrent_requests`, default 20, shared by every data route. Config load refuses a value above what the pool serves |

`/status` has a shed part of its own, with the same three layers, a limit of 1, and the timeout `api.request_timeout` ([D88](../decisions.md#d88-let-one-status-request-run-at-a-time-and-never-shed-readyz)). The ops routes read through a pool of their own of 2 connections, `OPS_DB_CONNECTIONS`, and a `/status` request holds one of them at a time. The limit keeps the other one for `/readyz` and the gauges, so a flood of `/status` cannot make `/readyz` wait for a connection past the one second it gives `SELECT 1`. A `/status` request over the limit answers `server overloaded` at once. The limit is not the one of the data routes, so a full data pool sheds neither. `/healthz` and `/readyz` are never shed. With 300 `/status` requests at once on a pool of 2, while every read of `checkpoint` waited for a lock, one ran, 299 answered `server overloaded`, and `/readyz` answered 200 once the lock was gone. Without the limit, `/readyz` answered `database: no answer to SELECT 1 within 1 s`.

The middleware functions have these signatures: `async fn middleware_error(err: BoxError) -> ApiError`, `fn panic_response(_: Box<dyn Any + Send + 'static>) -> Response`, and `async fn http_metrics(req: axum::extract::Request, next: axum::middleware::Next) -> Response`.

Use `GlobalConcurrencyLimitLayer`, not the plain `ConcurrencyLimitLayer`. The plain layer creates a new semaphore each time it wraps a service (`tower-0.5.3/src/limit/concurrency/layer.rs:24-25`), so under `Router::layer` each route gets its own semaphore. It still sheds within one route, but the total concurrency becomes the limit times the number of routes. With the plain layer and a limit of 4, 50 concurrent requests on one route gave 4 × 200 and 46 × 503, and other routes stayed at 200.

Metrics and traces use the matched route template, such as `/v1/subnets/{netuid}/stakes`, and never the raw path. Raw paths would create one time series per subnet and per hotkey.

### Shed load instead of queueing

Without a limit, every request that arrives waits for a database connection, and the waits add up. A burst then holds every request until the request timeout, and most of them fail late. The limit therefore counts database connections, not requests ([D49](../decisions.md#d49-let-in-no-more-requests-than-the-pool-serves)).

A request holds at most one connection of the pool at a time. Every data route awaits its reads one after another, and each read takes a connection for one statement and gives it back. `CONNECTIONS_PER_REQUEST` in `bt-api` holds that number, and a test sends every data route through a pool of one connection to keep it true. The pool therefore serves `api.db_max_connections / CONNECTIONS_PER_REQUEST` requests at once, which is 20 by default. `ApiConfig::validate` runs when `serve` loads its settings, and `serve` refuses to start when `api.max_concurrent_requests` is above that number. The error names both keys.

With the two settings in step, the pool is not a queue. A request that is let in finds a free connection, and the next request over the limit gets its 503 at once. With a pool of 2 whose connections were both busy, the third request got `server overloaded` in under a second. With the old limit of 64 requests on the same pool, it waited the 2 seconds of the acquire timeout and got `database unavailable`.

The stack fails fast at three points:

- `GlobalConcurrencyLimitLayer` lets at most `api.max_concurrent_requests` data requests run at once, and `LoadShedLayer` answers the next one with 503 instead of queueing it. With N+1 concurrent slow requests, exactly one got 503, at once, and none hung.
- The pool's `acquire_timeout` of 2 seconds is shorter than the request timeout. A request that was let in waits for a connection in two cases, and sqlx reports both as `PoolTimedOut`. `Store::conn` tells them apart by the size of the pool.
  - *The pool stayed full.* A request whose client hangs up, or that the request timeout ends, frees its place at once. Its connection stays busy until its statement ends, which `statement_timeout` bounds at 5 seconds, because sqlx waits for the statement before it reuses the connection. The next request is let in and finds no connection. It answers `server overloaded`, the same 503 with `Retry-After: 1` as a request over the limit.
  - *The database gave no connection.* The pool has room, and the connect did not succeed in time. A database server that is down answers this way, because sqlx tries a refused connection again until `acquire_timeout`, and the answer comes after 2,002 to 2,004 ms. It answers `database unavailable`.
- `statement_timeout` ends any query after 5 seconds. Its SQLSTATE 57014 maps to `ApiError::Unavailable`, a 503 with `Retry-After: 1` ([D25](../decisions.md#d25-shed-load-on-the-compat-routes-and-do-not-rate-limit-or-cache-in-process)), so a slow query reads as an unavailable database.

A fast 503 lets a client retry or fall back at once. A request that waits 10 seconds before it fails holds the client for those 10 seconds and gives the same result.

`serve` has no per-client rate limit. The reverse proxy in front of it limits each client ([D61](../decisions.md#d61-bind-to-loopback-by-default-allow-only-get-and-head-in-cors-and-leave-the-per-client-limit-to-the-proxy)). Behind a proxy every client shares the proxy's address, so `serve` could tell clients apart only by trusting a forwarded header, and the proxy already knows each client. The shed layers stay the only limit in `serve`: they hold its work to what the pool serves, for every client alike. A limit of the proxy that sends fewer requests leaves that design as it is. With no proxy, `serve` binds to loopback, so no other host reaches it by accident.

## Answer 304 to a client that holds the newest answer, and encode each answer once

<a id="do-not-cache-in-process"></a>

An answer changes only when a job commits. `/v1/validators` changes every 100 blocks, and the others change with a job that commits every block. Decision [D50](../decisions.md#d50-tag-each-answer-with-the-commits-it-was-computed-from-and-keep-its-encoded-bodies) records the design below.

**A resource and its version.** `Resource` in `bt-api` names one answer: the route, with the parameters that select its rows. It does not hold the path, so a renamed route keeps its cache key. A query parameter that selects rows is a field of its `Resource`: the page, which is `limit` and the key of `cursor`, and `min_stake_rao`. Any other query string selects nothing, so it changes neither the key nor the tag. `Resource::feeds` lists the jobs whose rows the answer reads. The same list gives the `sources` of `as_of`.

| Resource | Jobs | Why |
|---|---|---|
| `Subnets(page)`, `Subnet(netuid)` | `prices`, `epochs`, `identities` | The `subnet_price` rows, each registration in `subnet`, which `epochs` writes, and the `subnet_identity` rows |
| `Validators { page, min_stake }`, `Validator(hotkey)` | `validators` | The `validator` rows |
| `SubnetStakes(netuid, page)` | `validators`, `epochs`, `prices` | The stake and the take, the epoch sums, and the subnet's price |
| `SubnetStakes(0, page)` | `validators`, `baskets` | The stake, and the basket snapshots behind the root APR |
| `HotkeyStakes(hotkey)` | `validators`, `epochs`, `baskets`, `prices` | Its rows can be on root and on other subnets |

The version of an answer is, for each of those jobs, the last block of its `checkpoint` row and the time of that commit, `updated_at`. A job with no row counts as its own state. A job writes its rows and its checkpoint in one transaction, so no row of the answer changes while the version stays. The time is part of the version because `checkpoint set` moves a job back to a block it has committed before, over rows that differ from the ones it had then.

**The request.** Every data handler calls `respond::answer`.

1. It reads the `checkpoint` rows, in one statement. They give the version.
2. It makes the `ETag` from the resource and the version.
3. When `If-None-Match` holds that tag, it answers 304 with no body and reads nothing else.
4. Otherwise it takes the body from the cache, or reads the rows and encodes them.

The version is read before the rows. A commit that lands between the two puts newer rows under the older version. The client then holds a newer body than its tag says, and its next conditional request gets a 200 that it did not need. In the other order, older rows would carry the newer version, and a client would be told 304 for them until the next commit.

**The headers of a success.**

| Header | Value |
|---|---|
| `ETag` | `W/"` and 16 hex digits and `"`. A hash of the build, the resource and the version. Every process of one build gives the same tag |
| `Cache-Control` | `public, max-age=N` |
| `Vary` | `accept-encoding` |
| `Content-Encoding` | `gzip`, when the client reads gzip |

- **The tag is weak.** The same tag goes with the JSON and with its gzip, which are two byte sequences for one answer. `If-None-Match` compares weakly, so a client may send the tag with or without `W/`. A list of tags and `*` match as RFC 9110 says. `*` matches any answer that exists, so the route reads the rows first, and a request with `*` for an unknown netuid or hotkey answers 404.
- **The tag differs per resource.** `/v1/subnets/7/stakes` and `/v1/subnets/8/stakes` have different tags at the same version.
- **Every process of one build gives the same tag.** The hash has a fixed key, and takes the crate version, the API document, and the commit the binary was built from, which `bt-indexer` passes in with `AppState::built_from` ([D89](../decisions.md#d89-hash-the-build-commit-into-every-etag)). A client that revalidates at another replica, or after a restart, gets its 304. A build that changes the shape of a body, or how a value is computed, comes from another commit, so it gives other tags and no client keeps a body of the old build. A binary built outside git has the commit `unknown`, so two such builds of one crate version and one API document give the same tags.
- **`max-age`** is the time until the answer is due to change. `Schedule::fresh_secs` in `bt-domain` takes the chain time of the job's last block, adds 12 seconds for each block up to the next one the job reads, and subtracts the server's clock. The result is at least 12, also when the next block is overdue, and at most the job's interval times 12, also when the server's clock runs behind. A route with several jobs takes the smallest. A route that an every-block job feeds therefore says 12. `/v1/validators` says up to 1,200 right after a commit, and 12 near the next one. A fixed 1,200 would let a client serve a snapshot for 20 minutes after the next one landed.
- **A 304** carries the same `ETag`, `Cache-Control`, and `Vary`.
- **An error carries none of them.** A 400, a 404, a 503, or a 504 has no `ETag` and no `Cache-Control`, so a client never stores an error ([D26](../decisions.md#d26-set-cache-control-on-successful-compat-responses-only)). A read that fails leaves nothing in the cache.
- **The ops routes** `/healthz`, `/readyz`, and `/status` send `Cache-Control: no-store` on every answer. `/metrics` is served by the exporter's own listener on its own port, which sets no such header.

**The cache.** `ResponseCache` holds, for each resource, the bodies of one version: the JSON, and its gzip once a client has asked for it.

- **It never serves a body of another version.** A request names the version it read. When the cache holds another one for that resource, the request gets empty bodies, which replace the old ones.
- **It is bounded in bytes.** `api.response_cache_bytes` is the bound, 64 MiB by default. Each resource counts for its bodies plus 256 bytes. When the total passes the bound, the cache drops the resource that was asked for longest ago, until it fits. A body larger than the bound is served and not kept. With a bound of 0 the cache keeps nothing. A client that asks for many distinct hotkeys, pages, or cursors therefore fills the cache up to the bound and no further, and each new answer pushes out the one asked for longest ago. A read that fails, such as the 404 of an unknown hotkey, or a request dropped before its read ends, drops the place it took and pushes out nothing, so a stream of unknown hotkeys leaves the kept bodies where they are. The cache shrinks to its bound once a body is encoded, so while reads are under way it can count 256 bytes more for each new resource.
- **Requests for one answer share one read.** Each body is a `tokio::sync::OnceCell`. The first request for a resource at a version reads the rows and encodes them. A request that asks for the same answer meanwhile waits for that body and holds no connection. When the first one fails or is dropped, the next in line reads for itself. Without this, each commit of `validators` would make every request in flight read, encode, and compress the whole list. On that route gzip took 57% of the server's busy samples in the load test.
- **The gzip** is made by `flate2` at its default level, as `CompressionLayer` made it for each request before. The cache keeps it, so a version is compressed once. The JSON and the gzip are encoded on the task of the request that asks first.
- **Two metrics** show its work: `bt_api_cache_answers_total{outcome}` and `bt_api_cache_bytes` ([observability](07-observability.md#api)).

A request reads the checkpoint rows even when the body is in the cache, so every data request costs one small statement. A stake request for a root stake read those rows before, for the span of the root APR, and now takes them from this read.

The load test of the [roadmap](10-roadmap.md#m3-serve-the-five-original-routes) missed its p99 target on the two stake routes, and it was not repeated since findings S1 and E4. With canned data, the stack added a p99 of 1.88 ms at 200 requests a second (measured on 2026-11-12, AMD Ryzen 5 5600X, release build, before the cache).

## Describe the API with OpenAPI

Every handler carries a `#[utoipa::path]` attribute, and every response type derives `ToSchema`. `utoipa-axum` builds the router and the OpenAPI document from the same functions. Swagger UI serves the document at `/docs` through `SwaggerUi::new("/docs").url("/openapi.json", doc)`, and the raw document is at `/openapi.json`. The document is OpenAPI 3.1.0.

The versions are `utoipa` 6.0.0, `utoipa-axum` 0.3.0, and `utoipa-swagger-ui` 10.0.2 with feature `axum`, which compile together with axum 0.8.9. The emitted document lists the data paths and `/healthz`, `/readyz` and `/status`.

utoipa does not keep the document true on its own. Three rules close the gaps it leaves.

- **Register every route through `routes!`.** `OpenApiRouter::route` adds a route with no documentation (`utoipa-axum-0.3.0/src/router.rs:251`). A route added that way answers 200 and is absent from the document.
- **Mark every `Option` field `#[schema(required = true)]`.** Without it, utoipa documents the key as nullable but leaves it out of `required`, while the routes always send the key. `Option<f64>` renders `{"type":["number","null"],"format":"double"}`.
- **Give every `responses(...)` entry a `description = "..."`.** OpenAPI 3.1 requires it, and utoipa emits none by default.

`AmountString` and `Ss58Address` get their schemas from a hand-written `impl utoipa::PartialSchema` plus an empty `impl utoipa::ToSchema {}`. They render `{"type":"string","pattern":"^[0-9]+$"}` and `{"type":"string","pattern":"^5[1-9A-HJ-NP-Za-km-z]{47}$"}`. A hotkey field and the `{hotkey}` parameter take `Ss58Address` as their `value_type`. The `{netuid}` parameter states `maximum: 65535`, and `cursor` states its hex pattern.

**What every route shares is written once.** `openapi::split` builds the router and the document, and `share` adds to the document what no handler's attribute names ([D57](../decisions.md#d57-check-every-served-answer-against-the-document-with-every-object-schema-closed)):

- `components.headers` holds `x-request-id`, `ETag`, `Cache-Control`, `Vary`, and `Retry-After`. Every response refers to `x-request-id`, and every 200 and 304 of a data route to `ETag`, `Cache-Control`, and `Vary`.
- `components.responses` holds `Internal` (500), `Unavailable` (503, with `Retry-After`), and `Timeout` (504). Every data route refers to all three, and `/status` to the first two.
- A handler's attribute names only what is its own: the 200 with its body, the 304, and its 400 and 404 with what causes them.

**Examples.** Each response type of a data route, `AsOf`, `Problem`, and `Ss58Address` carry an example in `examples`.

**A test checks what the server sends against the document.** `crates/api/tests/v1/document.rs` sends requests to every route on seeded rows, on a database that is down, and with bad input, and checks each answer: its status is one the document lists for the route, it carries each header the response lists, its content type is the one listed, and its body matches the schema. Every object schema is closed with `additionalProperties: false` for the check, so a key that a handler adds, drops, or retypes without the document fails it. The test also fails when a listed route and status was not seen, except a 500 and a 504, which no route answers on purpose. A second test checks every example against its schema. `jsonschema` is a dev-dependency only. The published document leaves the objects open, because a field can be added within `/v1`.

`openapi.json` is committed at the repository root. A CI step generates it again and fails if the result differs. A change to a response type therefore shows up in review as a diff of the specification.

## Add the release 2 routes under `/v1`

Release 2 adds routes for the data of the event pipeline, positions, and the release 2 analytics. They join the [data routes](#the-data-routes) and follow their conventions. `GET /v1/subnets` and `GET /v1/subnets/{netuid}` gain the emission share.

| Method and path | Returns |
|---|---|
| `GET /v1/subnets/{netuid}/candles?resolution=&from=&to=` | OHLCV candles. Resolutions are `1m`, `5m`, `15m`, `1h`, `4h`, `1d`, and `1w` |
| `GET /v1/subnets/{netuid}/prices?from=&to=` | Raw price points, at most 5,000 per request, which is about 16.7 hours |
| `GET /v1/subnets/{netuid}/metrics?from=&to=&resolution=` | Snapshot series of reserves, emissions, moving price, and TAO flow |
| `GET /v1/subnets/{netuid}/flow?window=` | Net TAO staked into the subnet over a window |
| `GET /v1/subnets/{netuid}/holders` | Positions on the subnet, largest first, with a cursor |
| `GET /v1/subnets/{netuid}/holder-counts?from=&to=` | Daily holder counts |
| `GET /v1/validators/{hotkey}/basket` | The Root Reborn basket's rate, shares, and NAV, and the root APR |
| `GET /v1/accounts/{coldkey}/positions` | Current positions with value in TAO and the block of the last settle |
| `GET /v1/accounts/{coldkey}/staking-actions` | Staking actions, newest first, with a cursor |
| `GET /v1/accounts/{coldkey}/transfers` | TAO transfers, newest first, with a cursor |
| `GET /v1/quote/{netuid}?tao_in=` or `?alpha_in=` | A slippage quote. See [analytics](08-analytics.md#slippage-quote) |

The API serves no balances and no extrinsic rows. The indexer does not store them.

### Follow the release 2 conventions

- **Prices are rao per whole alpha**, as strings. `price_rao: "23400000"` means 0.0234 TAO per alpha.
- **Times are RFC 3339 strings in UTC.**

A list response has [the envelope](#the-envelope-and-as_of) of every data route, with a cursor when more rows follow.

Lists use keyset pagination, as the lists of release 1 do ([pages](#pages-cursors-and-filters)). The cursor is an opaque string that encodes the sort key of the last row, such as `(ts, block_number, event_index)` for staking actions. An `OFFSET` query reads and discards every row before the page, so page 1,000 is slow. A cursor query starts at the index position, and new rows arriving between two requests do not shift the next page.

Time-series endpoints take `from`, `to`, and `resolution`, and return at most 5,000 points. A request for one-minute candles over a year asks for 525,600 points, so it fails with 400 and a `detail` that names the largest range the resolution allows.

## Version the API by path

The `/v1` prefix versions every data route. Adding a field or a route does not change the version. Removing or renaming a field, or changing a unit, needs `/v2`, and `/v1` keeps serving until its users have moved.

The routes of the first design had no version prefix, apart from `/v1/subnet-identities`. They are gone, and nothing keeps their paths or shapes ([D51](../decisions.md#d51-serve-the-data-routes-under-v1-with-one-row-per-subnet-and-stakes-named-as-stakes)).

## Bound what a connection can hold

`bt_api::serve` runs the accept loop itself, with hyper's HTTP/1.1 connection builder and a timer, where `axum::serve` sets no timer and so no header-read timeout ([D58](../decisions.md#d58-run-the-accept-loop-with-a-header-read-timeout-and-a-connection-cap)).

- **`api.header_read_timeout`**, default 10 s, is the time a connection has to send a request head in full. It counts from the connection's start and from the end of each response. A client that sends half a header is disconnected when it runs out, and so is a keep-alive connection that sends no next request: hyper starts the same timer for the next head as soon as a response ends, so the two are one setting. The 10-second request timeout of the data routes starts only once the head has arrived.
- **`api.max_connections`**, default 512, is the number of connections open at once. The loop takes a slot before it accepts, so the next connection waits in the kernel's listen backlog until one closes. Keep it below the open-file limit of the process. An `accept` that fails, such as on `EMFILE`, is logged, and the loop tries again 100 ms later.
- **HTTP/1.1 only.** The loop serves no HTTP/2. A reverse proxy that speaks HTTP/2 to clients speaks HTTP/1.1 to `serve`.
- A reverse proxy that keeps connections to `serve` open must close an idle one before `api.header_read_timeout`. Otherwise it can send a request on a connection that `serve` closes at that moment, and that request fails.

Both settings are checked at load, and a value of 0 is refused with the key's name. `crates/api/tests/serve.rs` runs the loop on a real listener: a client that sends half a header is disconnected after the timeout, an idle keep-alive connection is closed after it, and a second connection with a cap of 1 is served only when the first closes.

## Shut down without dropping requests

`bt_api::serve` stops on the `CancellationToken` of the process ([D59](../decisions.md#d59-give-serve-a-shutdown-deadline-a-second-signal-and-its-timeouts-as-settings)). On `SIGTERM` or `SIGINT`, it stops accepting connections, closes the idle ones, and waits for the requests in flight.

- **The wait ends at `shutdown_timeout`,** default 30 s, the key that `ingest` reads too. `api.request_timeout` ends each data request sooner, so a data request finishes or answers 504 within the wait. A request that runs past the deadline, such as one whose client reads its answer slowly, is dropped, and `serve` logs one warning with the count, as `the shutdown deadline passed, and 1 requests in flight were dropped`, with the field `dropped`. When every request ends in time, it logs `every request in flight ended`.
- **A second signal stops the process at once,** with the error `stopped at once on a second signal, before the tasks ended` and exit code 1. This holds for `ingest` too.

The server uses the same `CancellationToken` as the ingest jobs, so when `ingest` and `serve` run in one process, one signal stops both. `crates/api/tests/serve.rs` shows both endings on a real listener: a request of 300 ms answers 200 during a shutdown, and a request that hangs is dropped at a deadline of 500 ms with that warning.
