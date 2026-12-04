CREATE EXTENSION IF NOT EXISTS timescaledb;

CREATE TABLE runtime_version (
    spec_version  INTEGER PRIMARY KEY,
    first_block   INTEGER NOT NULL UNIQUE,
    metadata      BYTEA NOT NULL,
    fetched_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE checkpoint (
    worker          TEXT PRIMARY KEY,
    mode            TEXT NOT NULL CHECK (mode IN ('backfill', 'live')),
    start_block     INTEGER NOT NULL,
    last_block      INTEGER NOT NULL,
    last_block_ts   TIMESTAMPTZ NOT NULL,
    target_block    INTEGER NOT NULL,
    blocks_per_sec  REAL NOT NULL,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (start_block <= last_block + 1)
);

CREATE TABLE chain_head (
    id               INTEGER PRIMARY KEY CHECK (id = 1),
    finalized_block  INTEGER NOT NULL,
    finalized_ts     TIMESTAMPTZ NOT NULL,
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);
