-- The two figures are named for what they count, as the API names them.
ALTER TABLE validator RENAME COLUMN global_weighted_stake TO weighted_stake;
ALTER TABLE validator RENAME COLUMN global_nominators TO nominators;
ALTER TABLE validator RENAME CONSTRAINT validator_global_weighted_stake_check
    TO validator_weighted_stake_check;
ALTER TABLE validator RENAME CONSTRAINT validator_global_nominators_check
    TO validator_nominators_check;
