-- No read uses the `ts DESC` index that `create_hypertable` gave these two tables. The sums of
-- the `epochs` job read `epoch_dividend` through its primary key, and the root APR reads
-- `basket_snapshot` through its primary key, which holds every column.
DROP INDEX epoch_dividend_ts_idx;
DROP INDEX basket_snapshot_ts_idx;

-- The sums read one subnet's rows of a span and group them by hotkey, and a write that comes
-- again checks its key, (netuid, hotkey, ts). A chunk is compressed once it ended 7 days ago,
-- which leaves the newest chunk to the writes of the head.
ALTER TABLE epoch_dividend SET (
    timescaledb.compress,
    timescaledb.compress_segmentby = 'netuid',
    timescaledb.compress_orderby = 'hotkey, ts'
);
SELECT add_compression_policy('epoch_dividend', INTERVAL '7 days');
