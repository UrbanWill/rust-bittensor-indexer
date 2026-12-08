CREATE TABLE epoch_dividend (
    ts              TIMESTAMPTZ NOT NULL,
    block_number    INTEGER NOT NULL,
    netuid          INTEGER NOT NULL CHECK (netuid BETWEEN 1 AND 65535),
    hotkey          BYTEA NOT NULL CHECK (length(hotkey) = 32),
    dividend        BIGINT NOT NULL CHECK (dividend > 0),
    stake_at_epoch  BIGINT NOT NULL CHECK (stake_at_epoch >= 0),
    PRIMARY KEY (netuid, hotkey, ts)
);
SELECT create_hypertable('epoch_dividend', 'ts', chunk_time_interval => INTERVAL '7 days');
CREATE INDEX ON epoch_dividend (netuid, ts DESC);
SELECT add_retention_policy('epoch_dividend', INTERVAL '33 days');
