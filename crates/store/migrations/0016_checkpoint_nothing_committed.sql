-- A row with nothing committed has no time for its last block and no head it was committed
-- against. Those columns held `to_timestamp(0)` and `start_block - 1` in its place, and hold NULL
-- now. `checkpoint set` leaves no time either.
ALTER TABLE checkpoint
    ALTER COLUMN last_block_ts DROP NOT NULL,
    ALTER COLUMN target_block DROP NOT NULL;
UPDATE checkpoint SET last_block_ts = NULL WHERE last_block_ts = to_timestamp(0);
UPDATE checkpoint SET target_block = NULL WHERE last_block < start_block;
