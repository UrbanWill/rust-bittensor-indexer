ALTER TABLE checkpoint ADD COLUMN start_block_ts TIMESTAMPTZ;

-- A job that committed before this column existed takes the time of the earliest row it
-- stored at or after its start block. That time is never before the start block's own time.
UPDATE checkpoint cp
SET start_block_ts = (SELECT min(p.ts) FROM subnet_price p WHERE p.block_number >= cp.start_block)
WHERE cp.worker = 'prices' AND cp.last_block >= cp.start_block;

UPDATE checkpoint cp
SET start_block_ts = (SELECT min(e.ts) FROM epoch_dividend e WHERE e.block_number >= cp.start_block)
WHERE cp.worker = 'epochs' AND cp.last_block >= cp.start_block;

UPDATE checkpoint cp
SET start_block_ts = (SELECT min(b.ts) FROM basket_snapshot b WHERE b.block_number >= cp.start_block)
WHERE cp.worker = 'baskets' AND cp.last_block >= cp.start_block;
