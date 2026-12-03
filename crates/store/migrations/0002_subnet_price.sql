CREATE TABLE subnet_price (
    ts               TIMESTAMPTZ NOT NULL,
    block_number     INTEGER NOT NULL,
    netuid           INTEGER NOT NULL CHECK (netuid BETWEEN 1 AND 65535),
    price            BIGINT NOT NULL CHECK (price >= 0),
    tao_reserve      BIGINT NOT NULL CHECK (tao_reserve >= 0),
    alpha_reserve    BIGINT NOT NULL CHECK (alpha_reserve >= 0),
    alpha_out        BIGINT NOT NULL CHECK (alpha_out >= 0),
    lifetime_volume  NUMERIC(39,0) NOT NULL CHECK (lifetime_volume >= 0),
    PRIMARY KEY (netuid, ts)
);
SELECT create_hypertable('subnet_price', 'ts', chunk_time_interval => INTERVAL '1 day');
ALTER TABLE subnet_price SET (
    timescaledb.compress,
    timescaledb.compress_segmentby = 'netuid',
    timescaledb.compress_orderby = 'ts DESC'
);
SELECT add_compression_policy('subnet_price', INTERVAL '2 days');
SELECT add_retention_policy('subnet_price', INTERVAL '4 days');
