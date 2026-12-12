-- The sums over each hotkey's earning epochs on each subnet, in the span a yield covers. The
-- `epochs` job writes them in the transaction that commits a block. `take` is the validator's
-- take that the gross sum was divided by.
CREATE TABLE stake_yield (
    netuid            INTEGER NOT NULL CHECK (netuid BETWEEN 1 AND 65535),
    hotkey            BYTEA NOT NULL CHECK (length(hotkey) = 32),
    epochs            INTEGER NOT NULL CHECK (epochs > 0),
    log_growth        DOUBLE PRECISION NOT NULL,
    log_growth_gross  DOUBLE PRECISION,
    take              INTEGER NOT NULL CHECK (take BETWEEN 0 AND 65535),
    PRIMARY KEY (netuid, hotkey)
);

-- The epochs of each netuid that its `stake_yield` rows sum: how many, and the times of the
-- first and the last. A netuid whose span holds no epoch has a row with 0 and no times.
CREATE TABLE yield_span (
    netuid          INTEGER PRIMARY KEY CHECK (netuid BETWEEN 1 AND 65535),
    epochs          INTEGER NOT NULL CHECK (epochs >= 0),
    first_epoch_ts  TIMESTAMPTZ,
    last_epoch_ts   TIMESTAMPTZ
);

-- The sums of a subnet read its dividends through the primary key, and no other read is left.
DROP INDEX epoch_dividend_netuid_ts_idx;
