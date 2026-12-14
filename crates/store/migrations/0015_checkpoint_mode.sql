-- A job's mode follows from its last block and the head, so it is derived where it is read.
ALTER TABLE checkpoint DROP COLUMN mode;
