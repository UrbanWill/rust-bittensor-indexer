-- The position of a validator among those with a `global_weighted_stake` above 0, from 1, the
-- largest first, and equal ones by hotkey. NULL for a validator with a stake of 0. The
-- `validators` job writes it with each snapshot, so a page of the list is one range of the index.
ALTER TABLE validator ADD COLUMN rank INTEGER CHECK (rank > 0);

UPDATE validator v SET rank = r.rank
FROM (
    SELECT hotkey, row_number() OVER (ORDER BY global_weighted_stake DESC, hotkey) AS rank
    FROM validator WHERE global_weighted_stake > 0
) r
WHERE v.hotkey = r.hotkey;

CREATE UNIQUE INDEX validator_rank_idx ON validator (rank);

-- The list read this index for its order, and now reads `validator_rank_idx`.
DROP INDEX validator_global_weighted_stake_hotkey_idx;
