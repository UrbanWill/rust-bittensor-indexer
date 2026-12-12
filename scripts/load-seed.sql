-- Fills an empty, migrated database with generated rows for `scripts/load.sh`.
--
-- The row counts are the ones the first backfill measured (README, "Sizes"), and every job's
-- checkpoint is live at the tip, so /readyz answers 200. The rows are shaped like the chain's:
--
--   subnet_price     134 subnets, one row per subnet per block over 24,076 blocks (3.3 days).
--   epoch_dividend   128 subnets, an epoch every 361 blocks at (block + netuid + 1) % 361 = 0,
--                    645 epochs each (32 days), 51 to 119 paid hotkeys per epoch.
--   basket_snapshot  193 hotkeys, one row each every 500 blocks, 461 snapshots.
--   validator        32 hotkeys with stake on root and on all 128 subnets, 161 with stake on
--                    root and on 16 subnets, and 3,568 with stake on 1 or 2 subnets.
--
-- Rows go in by block, as the jobs write them, so one subnet's rows are spread over the heap.
-- Every time ends at the moment this file runs, so no retention policy drops a row. A value is
-- a hash of its key. The same file gives the same rows, apart from the times.
--
-- Run it with psql. `scripts/load.sh seed` does.

\set ON_ERROR_STOP on
\set tip 9687345
\set basket_tip 9687000
\set snapshot_tip 9687300

BEGIN;

DO $$
BEGIN
    IF EXISTS (SELECT FROM chain_head) OR EXISTS (SELECT FROM checkpoint) THEN
        RAISE EXCEPTION 'this database already holds indexed rows, so it is not seeded';
    END IF;
END
$$;

SET LOCAL work_mem = '256MB';

SELECT date_trunc('second', now()) AS tip_ts \gset

CREATE FUNCTION pg_temp.h(bigint) RETURNS bigint
LANGUAGE sql IMMUTABLE AS 'SELECT hashint8extended($1, 0) & 9223372036854775807';

CREATE TEMP TABLE hk ON COMMIT DROP AS
SELECT i,
    sha256(convert_to('hotkey-' || i, 'UTF8')) AS hotkey,
    CASE WHEN i <= 32 THEN 'big' WHEN i <= 193 THEN 'mid' ELSE 'tail' END AS class
FROM generate_series(1, 3761) AS i;

-- A tail hotkey's subnet. Low netuids get more of them, so subnet 1 holds 211 stakes and the
-- smallest subnet 56.
CREATE TEMP TABLE tail ON COMMIT DROP AS
SELECT i, 1 + ((134 * u * floor(sqrt(u * 3571.0))::bigint) / (3571::bigint * 3571))::int AS home
FROM (SELECT i, ((i - 193) * 7919) % 3571 AS u FROM hk WHERE i > 193) AS t;

CREATE TEMP TABLE member ON COMMIT DROP AS
SELECT m.i, m.netuid, hk.hotkey, hk.class,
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
    SELECT i, 1 + (i * 7 + j * 17) % 134 FROM hk, generate_series(0, 15) AS j
    WHERE i BETWEEN 33 AND 193
    UNION ALL
    SELECT i, home FROM tail
    UNION ALL
    SELECT i, 1 + (home + i % 133) % 134 FROM tail WHERE i - 193 <= 3016
) AS m
JOIN hk USING (i);

-- The hotkeys an epoch pays: every big one, and 45% of the others.
CREATE TEMP TABLE paid ON COMMIT DROP AS
SELECT i, netuid, hotkey, alpha_stake FROM member
WHERE netuid BETWEEN 1 AND 128
    AND (class = 'big' OR pg_temp.h(i * 1000 + netuid) % 1000 < 451);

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
    (SELECT count(*) FROM paid WHERE paid.i = hk.i) + (hk.i <= 193)::int,
    :snapshot_tip
FROM hk;

-- The rank of each validator with stake, as the `validators` job stores it.
UPDATE validator v SET rank = r.rank
FROM (
    SELECT hotkey, row_number() OVER (ORDER BY global_weighted_stake DESC, hotkey) AS rank
    FROM validator WHERE global_weighted_stake > 0
) r
WHERE v.hotkey = r.hotkey;

INSERT INTO validator_subnet (hotkey, netuid, alpha_stake, snapshot_block)
SELECT hotkey, netuid, alpha_stake, :snapshot_tip FROM member;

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
    CASE WHEN n % 3 = 0 THEN '' END,
    :tip - pg_temp.h(n + 17) % 2000000
FROM generate_series(0, 130) AS n;

-- One row per subnet per block. The 32 rows of one older block make the count the measured one.
INSERT INTO subnet_price (ts, block_number, netuid, price, tao_reserve, alpha_reserve,
    alpha_out, lifetime_volume)
SELECT :'tip_ts'::timestamptz - (:tip - b) * INTERVAL '12 seconds', b, n, price, tao_reserve,
    tao_reserve / (price / 1000) * 1000000,
    1000000000000000 + pg_temp.h(n + 2000) % 1000000000000000 + age * 1000000000,
    (5000000000000000 + pg_temp.h(n + 3000) % 5000000000000000)::numeric * (1 + n % 7)
        + age::numeric * step + pg_temp.h(b::bigint * 200 + n) % step
FROM generate_series(:tip - 24076, :tip) AS b
CROSS JOIN generate_series(1, 134) AS n
CROSS JOIN LATERAL (
    SELECT 2000000 + pg_temp.h(n) % 400000000 AS base,
        (b - (:tip - 24076))::bigint AS age,
        100000000 + pg_temp.h(n + 4000) % 10000000000 AS step
) AS subnet
CROSS JOIN LATERAL (
    SELECT base + base / 1000 * ((b / 50 + n) % 100 - 50)
            + pg_temp.h(b::bigint * 200 + n) % (base / 10000) AS price,
        5000000000000 + pg_temp.h(n + 1000) % 50000000000000 + age * 1000000 AS tao_reserve
) AS pool
WHERE b > :tip - 24076 OR n <= 32
ORDER BY b, n;

SELECT 5216204 / count(*) AS full_epochs, 5216204 % count(*) AS partial_rows FROM paid \gset

-- `k` counts epochs back from each subnet's newest one. The oldest epoch is cut short so the
-- count is the measured one.
INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch)
SELECT :'tip_ts'::timestamptz - (:tip - b) * INTERVAL '12 seconds', b, netuid, hotkey,
    stake / 1000000 * (80 + pg_temp.h(b::bigint * 4000 + i) % 40), stake
FROM (
    (
        SELECT paid.i, paid.netuid, paid.hotkey, b,
            paid.alpha_stake - paid.alpha_stake / 20000 * k AS stake
        FROM paid
        CROSS JOIN generate_series(0, :full_epochs - 1) AS k
        CROSS JOIN LATERAL (SELECT :tip - (:tip + paid.netuid + 1) % 361 - 361 * k AS b) AS epoch
    )
    UNION ALL
    (
        SELECT paid.i, paid.netuid, paid.hotkey, b,
            paid.alpha_stake - paid.alpha_stake / 20000 * :full_epochs AS stake
        FROM paid
        CROSS JOIN LATERAL (
            SELECT :tip - (:tip + paid.netuid + 1) % 361 - 361 * :full_epochs AS b
        ) AS epoch
        ORDER BY b DESC, paid.netuid, paid.i
        LIMIT :partial_rows
    )
) AS rows
ORDER BY b, netuid, i;

-- The 33 rows of one older snapshot make the count the measured one.
INSERT INTO basket_snapshot (ts, block_number, hotkey, rate_bits, shares, nav_tao)
SELECT :'tip_ts'::timestamptz - (:tip - b) * INTERVAL '12 seconds', b, hotkey,
    1000000000000 + hk.i * 1000000000::bigint
        + step * (60000 + pg_temp.h(hk.i + 19) % 40000) + pg_temp.h(hk.i * 1000 + k) % 5000,
    shares,
    shares / 1000000 * (1000000 + step * 200 + pg_temp.h(hk.i * 1000 + k) % 100)
FROM hk
CROSS JOIN generate_series(0, 461) AS k
CROSS JOIN LATERAL (
    SELECT :basket_tip - 500 * k AS b,
        (461 - k)::bigint AS step,
        10000000000000 + pg_temp.h(hk.i + 23) % 900000000000000 + (461 - k) * 1000000000::bigint
            AS shares
) AS snapshot
WHERE hk.i <= 193 AND (k < 461 OR hk.i <= 33)
ORDER BY b, hk.i;

INSERT INTO chain_head (id, finalized_block, finalized_ts)
VALUES (1, :tip, :'tip_ts');

INSERT INTO checkpoint (worker, mode, start_block, last_block, last_block_ts, target_block,
    blocks_per_sec)
SELECT worker, 'live', start_block, last_block,
    :'tip_ts'::timestamptz - (:tip - last_block) * INTERVAL '12 seconds', :tip, 0.083
FROM (VALUES
    ('prices', :tip - 24076, :tip),
    ('validators', :snapshot_tip - 2000, :snapshot_tip),
    ('epochs', :tip - 232848, :tip),
    ('baskets', :basket_tip - 230000, :basket_tip),
    ('identities', :snapshot_tip - 2000, :snapshot_tip)
) AS job (worker, start_block, last_block);

DO $$
DECLARE
    want CONSTANT jsonb := '{"subnet_price": 3226216, "epoch_dividend": 5216204,
        "basket_snapshot": 89006, "validator": 3761, "validator_subnet": 13449,
        "subnet_identity": 131, "checkpoint": 5, "chain_head": 1}';
    name text;
    have bigint;
BEGIN
    FOR name IN SELECT jsonb_object_keys(want) LOOP
        EXECUTE format('SELECT count(*) FROM %I', name) INTO have;
        IF have <> (want ->> name)::bigint THEN
            RAISE EXCEPTION '% holds % rows, not %', name, have, want ->> name;
        END IF;
    END LOOP;
END
$$;

COMMIT;

-- The jobs fill the tables over hours, and autovacuum visits them meanwhile.
VACUUM ANALYZE;

SELECT name AS hypertable,
    pg_size_pretty(total_bytes) AS total,
    pg_size_pretty(table_bytes) AS heap,
    pg_size_pretty(index_bytes) AS indexes
FROM (VALUES ('subnet_price'), ('epoch_dividend'), ('basket_snapshot')) AS t (name)
CROSS JOIN LATERAL hypertable_detailed_size(name::regclass);
