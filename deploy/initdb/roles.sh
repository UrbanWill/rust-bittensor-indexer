#!/bin/sh
set -eu
psql --username "$POSTGRES_USER" --dbname postgres \
	-v writer=bt_writer -v reader=bt_reader -v database="$POSTGRES_DB" -f /bt/roles.sql
