-- One row per epoch a subnet ran. `epoch_dividend` holds no row for an epoch that paid nobody.
CREATE TABLE subnet_epoch (
    ts            TIMESTAMPTZ NOT NULL,
    block_number  INTEGER NOT NULL,
    netuid        INTEGER NOT NULL CHECK (netuid BETWEEN 1 AND 65535),
    PRIMARY KEY (netuid, ts)
);
SELECT create_hypertable('subnet_epoch', 'ts', chunk_time_interval => INTERVAL '7 days',
    create_default_indexes => false);
SELECT add_retention_policy('subnet_epoch', INTERVAL '33 days');

-- The epochs the database already knows of are those that paid a hotkey.
INSERT INTO subnet_epoch (ts, block_number, netuid)
SELECT DISTINCT ts, block_number, netuid FROM epoch_dividend;
