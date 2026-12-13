-- Every role that may connect reads the tables that `serve` and `status` read, and no other.
-- The grants go to PUBLIC, so that no role name is written here. deploy/roles.sql lets only
-- the reader and the writer connect.
GRANT SELECT ON
    _sqlx_migrations, chain_head, checkpoint, job,
    subnet, subnet_price, subnet_identity, basket_snapshot,
    validator, validator_subnet, stake_yield, yield_span
TO PUBLIC;

-- A table that a later migration creates is read the same way. A migration that creates a table
-- neither process reads revokes SELECT on it from PUBLIC, as runtime_version, epoch_dividend
-- and subnet_epoch hold no grant.
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO PUBLIC;
