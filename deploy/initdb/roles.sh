#!/bin/sh
# Runs once, when the database volume is first created. deploy/roles.sql says what it does.
set -eu
# The passwords reach psql in DB_WRITER_PASSWORD and DB_READER_PASSWORD, which compose and scripts/test-db.sh set.
psql --username "$POSTGRES_USER" --dbname postgres \
	-v writer=bt_writer -v reader=bt_reader -v database="$POSTGRES_DB" -f /bt/roles.sql
