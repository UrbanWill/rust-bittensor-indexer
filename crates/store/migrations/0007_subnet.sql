CREATE TABLE subnet (
    netuid            INTEGER PRIMARY KEY CHECK (netuid BETWEEN 0 AND 65535),
    registered_block  INTEGER NOT NULL CHECK (registered_block >= 0),
    seen_block        INTEGER NOT NULL,
    seen_ts           TIMESTAMPTZ NOT NULL,
    CHECK (registered_block <= seen_block)
);
