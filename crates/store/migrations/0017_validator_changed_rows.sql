-- The `validators` job writes only the rows that changed, so the block of a row is the block of
-- its last change and not the block of the snapshot. The `validators` checkpoint holds that.
ALTER TABLE validator RENAME COLUMN snapshot_block TO updated_block;
ALTER TABLE validator_subnet RENAME COLUMN snapshot_block TO updated_block;

-- A write that moves two validators past each other gives each the rank the other held. A
-- unique index checks each row as it is written, and fails on the first of the two.
DROP INDEX validator_rank_idx;
ALTER TABLE validator ADD CONSTRAINT validator_rank_key UNIQUE (rank) DEFERRABLE INITIALLY DEFERRED;
