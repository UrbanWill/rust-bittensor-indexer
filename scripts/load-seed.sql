-- Fills an empty, migrated database with generated rows shaped like the chain's, for the
-- benchmark `crates/api/benches/routes.rs` and for `scripts/load.sh`.
--
-- Every job's checkpoint is live at the tip, with the start time of its history, so /readyz
-- answers 200 and every yield has its 30-day span. The rows:
--
--   subnet           128 subnets, registered long before the history starts.
--   subnet_price     128 subnets, one row per subnet per block over 26.5 hours.
--   subnet_epoch     one row per epoch: each subnet runs one every 361 blocks, at
--                    (block + netuid + 1) % 361 = 0, over the 31 days of the `epochs` history.
--   epoch_dividend   subnet 1, the largest, pays 1,000 hotkeys at each epoch, which is 598,000
--                    rows in the 30 days a yield covers. Every other subnet pays 8 hotkeys.
--   basket_snapshot  193 hotkeys, one row each every 500 blocks over 31 days.
--   validator        3,500 hotkeys with a rank. 32 have stake on root and on all 128 subnets,
--                    161 on root and on 16 subnets, and the rest on 1 or 2 subnets. Subnet 1
--                    holds 1,000 stakes.
--
-- Rows go in by block, as the jobs write them. Every time ends at the moment this file runs,
-- so no retention policy drops a row. A value is a hash of its key, so the same file gives the
-- same rows, apart from the times.
--
-- It is plain SQL in one transaction. Run `VACUUM ANALYZE` after it, as autovacuum would over
-- the hours the jobs take to write these rows. The sums behind the epoch APYs in `stake_yield`
-- are not written here: `bt_store::refresh_stake_yields` computes them, as each commit of the
-- `epochs` job does, and the benchmark calls it.

BEGIN;

DO $$
BEGIN
    IF EXISTS (SELECT FROM chain_head) OR EXISTS (SELECT FROM checkpoint) THEN
        RAISE EXCEPTION 'this database already holds indexed rows, so it is not seeded';
    END IF;
END
$$;

SET LOCAL work_mem = '256MB';

-- The tip block is a multiple of 500, so every job has committed the newest block its schedule
-- selects. The histories of `epochs` and `baskets` start 31 days before it.
CREATE TEMP TABLE k ON COMMIT DROP AS
SELECT 9700000 AS tip, date_trunc('second', now()) AS tip_ts, 9700000 - 223200 AS history_start;

CREATE FUNCTION pg_temp.ts(integer) RETURNS timestamptz
LANGUAGE sql STABLE AS $$ SELECT tip_ts - (tip - $1) * INTERVAL '12 seconds' FROM k $$;

CREATE FUNCTION pg_temp.h(bigint) RETURNS bigint
LANGUAGE sql IMMUTABLE AS 'SELECT hashint8extended($1, 0) & 9223372036854775807';

CREATE TEMP TABLE hk ON COMMIT DROP AS
SELECT i,
    sha256(convert_to('hotkey-' || i, 'UTF8')) AS hotkey,
    CASE WHEN i <= 32 THEN 'big' WHEN i <= 193 THEN 'mid' ELSE 'tail' END AS class
FROM generate_series(1, 3500) AS i;

-- Each hotkey's subnets. Subnet 1 holds the first 1,000 hotkeys.
CREATE TEMP TABLE member ON COMMIT DROP AS
SELECT DISTINCT ON (m.i, m.netuid) m.i, m.netuid, hk.hotkey, hk.class,
    CASE hk.class
        WHEN 'big' THEN 100000000000000 + pg_temp.h(m.i * 1000 + m.netuid) % 800000000000000
        WHEN 'mid' THEN 1000000000000 + pg_temp.h(m.i * 1000 + m.netuid) % 49000000000000
        ELSE 1000000000 + pg_temp.h(m.i * 1000 + m.netuid) % 999000000000
    END AS alpha_stake
FROM (
    SELECT i, 0 AS netuid FROM hk WHERE i <= 193
    UNION ALL
    SELECT i, n FROM hk, generate_series(1, 128) AS n WHERE i <= 32
    UNION ALL
    SELECT i, 2 + (i * 7 + j * 17) % 127 FROM hk, generate_series(0, 15) AS j
    WHERE i BETWEEN 33 AND 193
    UNION ALL
    SELECT i, 2 + (i * 7919) % 127 FROM hk WHERE i > 193
    UNION ALL
    SELECT i, 1 FROM hk WHERE i <= 1000
) AS m
JOIN hk USING (i)
ORDER BY m.i, m.netuid;

-- The hotkeys an epoch pays: every member of subnet 1, and the 8 largest validators elsewhere.
CREATE TEMP TABLE paid ON COMMIT DROP AS
SELECT i, netuid, hotkey, alpha_stake FROM member
WHERE netuid = 1 OR (netuid > 1 AND i <= 8);

INSERT INTO subnet (netuid, registered_block, seen_block, seen_ts)
SELECT n, 4000000 + n * 1000, history_start, pg_temp.ts(history_start)
FROM k, generate_series(1, 128) AS n;

INSERT INTO validator (hotkey, owner_coldkey, name, take, global_weighted_stake,
    global_nominators, active_subnets, snapshot_block)
SELECT hk.hotkey,
    sha256(convert_to('coldkey-' || hk.i, 'UTF8')),
    CASE WHEN hk.class <> 'tail' OR pg_temp.h(hk.i) % 10 < 3
        THEN 'Validator ' || left(md5(hk.i::text), (4 + pg_temp.h(hk.i + 5) % 12)::int)
    END,
    CASE pg_temp.h(hk.i + 7) % 10 WHEN 0 THEN 0 WHEN 1 THEN 5898 ELSE 11796 END,
    CASE hk.class
        WHEN 'big' THEN 1000000000000000 + pg_temp.h(hk.i + 11) % 9000000000000000
        WHEN 'mid' THEN 10000000000000 + pg_temp.h(hk.i + 11) % 90000000000000
        ELSE 1000000000 + pg_temp.h(hk.i + 11) % 999000000000
    END,
    CASE hk.class
        WHEN 'big' THEN 2000 + pg_temp.h(hk.i + 13) % 18000
        WHEN 'mid' THEN 50 + pg_temp.h(hk.i + 13) % 1950
        ELSE 1 + pg_temp.h(hk.i + 13) % 50
    END,
    (SELECT count(*) FROM paid WHERE paid.i = hk.i),
    k.tip
FROM hk, k;

-- The rank of each validator with stake, as the `validators` job stores it.
UPDATE validator v SET rank = r.rank
FROM (
    SELECT hotkey, row_number() OVER (ORDER BY global_weighted_stake DESC, hotkey) AS rank
    FROM validator WHERE global_weighted_stake > 0
) r
WHERE v.hotkey = r.hotkey;

INSERT INTO validator_subnet (hotkey, netuid, alpha_stake, snapshot_block)
SELECT hotkey, netuid, alpha_stake, k.tip FROM member, k;

INSERT INTO subnet_identity (netuid, name, description, url, github_repo, discord, contact,
    logo_url, additional, updated_block)
SELECT n,
    'Subnet ' || n || ' ' || left(md5(n::text), 6),
    rtrim(repeat(md5(n::text) || ' ', (2 + pg_temp.h(n) % 4)::int)),
    'https://subnet' || n || '.example.com',
    'https://github.com/example/subnet-' || n,
    CASE WHEN n % 5 <> 0 THEN 'subnet' || n END,
    'team@subnet' || n || '.example.com',
    'https://static.example.com/logos/' || md5(n::text) || '.png',
    NULL,
    k.tip - pg_temp.h(n + 17) % 2000000
FROM k, generate_series(0, 128) AS n;

-- One row per subnet per block over 26.5 hours, so each subnet has a row 24 to 26 hours old.
INSERT INTO subnet_price (ts, block_number, netuid, price, tao_reserve, alpha_reserve,
    alpha_out, lifetime_volume)
SELECT pg_temp.ts(b), b, n, price, tao_reserve,
    tao_reserve / (price / 1000) * 1000000,
    1000000000000000 + pg_temp.h(n + 2000) % 1000000000000000 + age * 1000000000,
    (5000000000000000 + pg_temp.h(n + 3000) % 5000000000000000)::numeric * (1 + n % 7)
        + age::numeric * step + pg_temp.h(b::bigint * 200 + n) % step
FROM k
CROSS JOIN generate_series(k.tip - 7950, k.tip) AS b
CROSS JOIN generate_series(1, 128) AS n
CROSS JOIN LATERAL (
    SELECT 2000000 + pg_temp.h(n) % 400000000 AS base,
        (b - (k.tip - 7950))::bigint AS age,
        100000000 + pg_temp.h(n + 4000) % 10000000000 AS step
) AS subnet
CROSS JOIN LATERAL (
    SELECT base + base / 1000 * ((b / 50 + n) % 100 - 50)
            + pg_temp.h(b::bigint * 200 + n) % (base / 10000) AS price,
        5000000000000 + pg_temp.h(n + 1000) % 50000000000000 + age * 1000000 AS tao_reserve
) AS pool
ORDER BY b, n;

INSERT INTO subnet_epoch (ts, block_number, netuid)
SELECT pg_temp.ts(b), b, n
FROM k
CROSS JOIN generate_series(1, 128) AS n
CROSS JOIN LATERAL generate_series(k.history_start, k.tip) AS b
WHERE (b + n + 1) % 361 = 0
ORDER BY b, n;

-- A dividend of 0.08% to 0.12% of the stake at each epoch, and a stake that shrinks by 0.005%
-- an epoch back from the tip.
INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch)
SELECT e.ts, e.block_number, e.netuid, paid.hotkey,
    stake / 1000000 * (800 + pg_temp.h(e.block_number::bigint * 4000 + paid.i) % 400), stake
FROM subnet_epoch e
JOIN paid ON paid.netuid = e.netuid
CROSS JOIN k
CROSS JOIN LATERAL (
    SELECT paid.alpha_stake - paid.alpha_stake / 20000 * ((k.tip - e.block_number) / 361) AS stake
) AS s
ORDER BY e.block_number, e.netuid, paid.i;

INSERT INTO basket_snapshot (ts, block_number, hotkey, rate_bits, shares, nav_tao)
SELECT pg_temp.ts(b), b, hk.hotkey,
    1000000000000 + hk.i * 1000000000::bigint
        + step * (60000 + pg_temp.h(hk.i + 19) % 40000) + pg_temp.h(hk.i * 1000 + j) % 5000,
    shares,
    shares / 1000000 * (1000000 + step * 200 + pg_temp.h(hk.i * 1000 + j) % 100)
FROM hk
CROSS JOIN k
CROSS JOIN generate_series(0, 446) AS j
CROSS JOIN LATERAL (
    SELECT k.tip - 500 * j AS b,
        (446 - j)::bigint AS step,
        10000000000000 + pg_temp.h(hk.i + 23) % 900000000000000 + (446 - j) * 1000000000::bigint
            AS shares
) AS snapshot
WHERE hk.i <= 193
ORDER BY b, hk.i;

INSERT INTO chain_head (id, finalized_block, finalized_ts)
SELECT 1, tip, tip_ts FROM k;

INSERT INTO checkpoint (worker, mode, start_setting, start_block, start_block_ts, last_block,
    last_block_ts, target_block, blocks_per_sec)
SELECT worker, 'live', start_setting, start_block, pg_temp.ts(start_block), k.tip, k.tip_ts,
    k.tip, 0.083
FROM k
CROSS JOIN LATERAL (VALUES
    ('prices', 'window:2d', k.tip - 14400),
    ('validators', 'head', k.tip),
    ('epochs', 'window:31d', k.history_start),
    ('baskets', 'window:31d', k.history_start - k.history_start % 500 + 500),
    ('identities', 'head', k.tip)
) AS job (worker, start_setting, start_block);

DO $$
DECLARE
    want CONSTANT jsonb := '{"subnet": 128, "subnet_price": 1017728, "subnet_epoch": 79164,
        "epoch_dividend": 1246368, "basket_snapshot": 86271, "validator": 3500,
        "subnet_identity": 129, "checkpoint": 5, "chain_head": 1}';
    name text;
    have bigint;
    largest bigint;
BEGIN
    FOR name IN SELECT jsonb_object_keys(want) LOOP
        EXECUTE format('SELECT count(*) FROM %I', name) INTO have;
        IF have <> (want ->> name)::bigint THEN
            RAISE EXCEPTION '% holds % rows, not %', name, have, want ->> name;
        END IF;
    END LOOP;
    SELECT count(*) INTO largest FROM epoch_dividend, k
    WHERE netuid = 1 AND ts > k.tip_ts - INTERVAL '30 days';
    IF largest NOT BETWEEN 590000 AND 610000 THEN
        RAISE EXCEPTION 'subnet 1 holds % epoch_dividend rows in 30 days', largest;
    END IF;
END
$$;

COMMIT;
