CREATE TABLE validator (
    hotkey                 BYTEA PRIMARY KEY CHECK (length(hotkey) = 32),
    owner_coldkey          BYTEA CHECK (length(owner_coldkey) = 32),
    name                   TEXT,
    take                   INTEGER NOT NULL CHECK (take BETWEEN 0 AND 65535),
    global_weighted_stake  NUMERIC(39,0) NOT NULL CHECK (global_weighted_stake >= 0),
    global_nominators      INTEGER NOT NULL CHECK (global_nominators >= 0),
    active_subnets         INTEGER NOT NULL CHECK (active_subnets >= 0),
    snapshot_block         INTEGER NOT NULL
);
CREATE INDEX ON validator (global_weighted_stake DESC, hotkey);

CREATE TABLE validator_subnet (
    hotkey          BYTEA NOT NULL CHECK (length(hotkey) = 32),
    netuid          INTEGER NOT NULL CHECK (netuid BETWEEN 0 AND 65535),
    alpha_stake     BIGINT NOT NULL CHECK (alpha_stake >= 0),
    snapshot_block  INTEGER NOT NULL,
    PRIMARY KEY (hotkey, netuid)
);
CREATE INDEX ON validator_subnet (netuid, alpha_stake DESC, hotkey);
