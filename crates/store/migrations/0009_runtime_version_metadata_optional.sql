-- A row now records a spec and its upgrade block as soon as the upgrade is found. The metadata
-- is stored when a read first decodes with the spec, so until then the row has none.
ALTER TABLE runtime_version ALTER COLUMN metadata DROP NOT NULL;
