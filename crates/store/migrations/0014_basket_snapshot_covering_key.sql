-- The root APR reads every snapshot of a hotkey in its span. The job writes one snapshot of
-- every hotkey at a time, so the rows of one hotkey lie on a heap page each. With every column
-- in the index of the primary key, that read stays in the index, where the rows of a hotkey are
-- neighbours in the order of `ts`.
ALTER TABLE basket_snapshot
    DROP CONSTRAINT basket_snapshot_pkey,
    ADD PRIMARY KEY (hotkey, ts) INCLUDE (block_number, rate_bits, shares, nav_tao);

-- A read stays in the index only for the heap pages a vacuum has marked all-visible. The table
-- only receives inserts, and the default starts a vacuum of a chunk after 1,000 of them plus
-- 20% of its rows, which no longer comes once a chunk is nearly full.
ALTER TABLE basket_snapshot SET (
    autovacuum_vacuum_insert_scale_factor = 0,
    autovacuum_vacuum_insert_threshold = 1000
);
