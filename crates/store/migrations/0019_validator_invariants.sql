-- The job writes a stake row only for a hotkey with a `validator` row and a stake above 0, and
-- its next snapshot deletes any other row. The stake routes read such a row with a take of 0.
-- Rows an older binary left are deleted here, so the constraints below hold for every database.
DELETE FROM validator_subnet s
WHERE s.alpha_stake = 0 OR NOT EXISTS (SELECT FROM validator v WHERE v.hotkey = s.hotkey);

-- Deferred, because one write deletes a validator and its stakes, or inserts both, in any order.
ALTER TABLE validator_subnet
    DROP CONSTRAINT validator_subnet_alpha_stake_check,
    ADD CONSTRAINT validator_subnet_alpha_stake_check CHECK (alpha_stake > 0),
    ADD CONSTRAINT validator_subnet_hotkey_fkey FOREIGN KEY (hotkey) REFERENCES validator (hotkey)
        DEFERRABLE INITIALLY DEFERRED;

-- Every write since migration 0013 ranks exactly the validators with a stake above 0.
ALTER TABLE validator
    ADD CONSTRAINT validator_ranked_check CHECK ((rank IS NULL) = (weighted_stake = 0));
