-- The `jobs.<name>.start` setting that the job's row was created with. A row from before this
-- column holds NULL, and takes the configured setting at the next start of `ingest`.
ALTER TABLE checkpoint ADD COLUMN start_setting TEXT;

-- Whether `ingest` runs each job, as its last start read `jobs.<name>.enabled`. `serve` and
-- `status` do not load the settings of `ingest`, so they read this table.
CREATE TABLE job (
    worker      TEXT PRIMARY KEY,
    enabled     BOOLEAN NOT NULL,
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
