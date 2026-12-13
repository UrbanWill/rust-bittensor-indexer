#!/bin/sh
# Runs once, when the database volume is first created. deploy/roles.sql says what it does.
set -eu
psql --username "$POSTGRES_USER" --dbname postgres \
	-v writer=bt_writer -v writer_password="$BT_WRITER_PASSWORD" \
	-v reader=bt_reader -v reader_password="$BT_READER_PASSWORD" \
	-v database="$POSTGRES_DB" -f /bt/roles.sql
