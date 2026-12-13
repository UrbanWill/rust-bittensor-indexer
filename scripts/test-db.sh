#!/usr/bin/env bash
# Starts one TimescaleDB server for test runs, so that the test binaries share it instead of
# starting a container each.
#
#   eval "$(scripts/test-db.sh)"   Start the server, or find it running, and export its URL.
#   scripts/test-db.sh stop        Remove the server and every database the tests made in it.
#
# Then run `cargo test --workspace` in the same shell. The tests read BT_TEST_DATABASE_URL.
#
#   BT_TEST_DB_NAME   The container name, default bt-test-db. Give two concurrent sessions
#                     different names.
set -euo pipefail

image=timescale/timescaledb:2.31.0-pg17@sha256:b56a3f51991df1f79d0c1a0841cad5c5fa8058fdd6a3ee6886394a6d4c174538
name=${BT_TEST_DB_NAME:-bt-test-db}

case ${1:-start} in
start)
	if [[ -z $(docker ps --quiet --filter "name=^${name}$") ]]; then
		docker rm --force --volumes "$name" >/dev/null 2>&1 || true
		# The scheduler keeps a session open in a template database, and cloning it then
		# fails with SQLSTATE 55006.
		docker run --detach --rm --name "$name" --label bt-test=1 \
			--env POSTGRES_PASSWORD=postgres --publish 127.0.0.1::5432 \
			"$image" -c timescaledb.max_background_workers=0 -c timescaledb.telemetry_level=off >/dev/null
	fi
	# The image's first start runs a server that listens on no TCP port, so a TCP check
	# passes only on the final server.
	for _ in $(seq 60); do
		docker exec "$name" pg_isready --quiet --host 127.0.0.1 --username postgres && break
		sleep 1
	done
	docker exec "$name" pg_isready --quiet --host 127.0.0.1 --username postgres
	# The two roles of deploy/roles.sql and their database bt, for a local `ingest` or `serve`:
	# postgres://bt_writer:bt_writer@.../bt and postgres://bt_reader:bt_reader@.../bt. The tests
	# create roles of their own.
	DB_WRITER_PASSWORD=bt_writer DB_READER_PASSWORD=bt_reader \
		docker exec --interactive --env DB_WRITER_PASSWORD --env DB_READER_PASSWORD "$name" \
		psql --quiet --username postgres --dbname postgres \
		-v writer=bt_writer -v reader=bt_reader -v database=bt \
		-f - <"$(dirname "$0")/../deploy/roles.sql" >/dev/null
	port=$(docker port "$name" 5432/tcp | head -n 1)
	echo "export BT_TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:${port##*:}/postgres"
	;;
stop)
	docker rm --force --volumes "$name" >/dev/null
	;;
*)
	echo "usage: $0 [start|stop]" >&2
	exit 2
	;;
esac
