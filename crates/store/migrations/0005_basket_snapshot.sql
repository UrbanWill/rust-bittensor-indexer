CREATE TABLE basket_snapshot (
    ts            TIMESTAMPTZ NOT NULL,
    block_number  INTEGER NOT NULL,
    hotkey        BYTEA NOT NULL CHECK (length(hotkey) = 32),
    rate_bits     NUMERIC(39,0) NOT NULL,
    shares        NUMERIC(39,0) NOT NULL CHECK (shares >= 0),
    nav_tao       BIGINT NOT NULL CHECK (nav_tao >= 0),
    PRIMARY KEY (hotkey, ts)
);
SELECT create_hypertable('basket_snapshot', 'ts', chunk_time_interval => INTERVAL '7 days');
SELECT add_retention_policy('basket_snapshot', INTERVAL '33 days');
