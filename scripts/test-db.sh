#!/usr/bin/env bash
# Starts one TimescaleDB server for test runs, so that the test binaries share it instead of
# starting a container each.
#
#   eval "$(scripts/test-db.sh)"   Start the server, or find it running, and export its URL.
#   scripts/test-db.sh stop        Remove the server and every database the tests made in it.
#   scripts/test-db.sh image       Print the image of the server.
#
# Then run `cargo test --workspace` in the same shell. The tests read BT_TEST_DATABASE_URL.
#
#   BT_TEST_DB_NAME   The container name, default bt-test-db. Give two concurrent sessions
#                     different names.
set -euo pipefail

deploy=$(cd "$(dirname "$0")/../deploy" && pwd)
image=$(sed -n 's/^ *image: \(timescale\/timescaledb:.*\)$/\1/p' "$deploy/compose.yaml")
name=${BT_TEST_DB_NAME:-bt-test-db}

case ${1:-start} in
start)
	if [[ -z $(docker ps --quiet --filter "name=^${name}$") ]]; then
		docker rm --force --volumes "$name" >/dev/null 2>&1 || true
		# The first start runs deploy/roles.sql as the db service of deploy/compose.yaml does,
		# for postgres://bt_writer:bt_writer@.../bt and postgres://bt_reader:bt_reader@.../bt,
		# which a local `ingest` or `serve` takes. The tests create roles of their own.
		# The scheduler keeps a session open in a template database, and cloning it then
		# fails with SQLSTATE 55006.
		docker run --detach --rm --name "$name" --label bt-test=1 \
			--env POSTGRES_PASSWORD=postgres --env POSTGRES_DB=bt \
			--env DB_WRITER_PASSWORD=bt_writer --env DB_READER_PASSWORD=bt_reader \
			--volume "$deploy/roles.sql:/bt/roles.sql:ro" \
			--volume "$deploy/initdb/roles.sh:/docker-entrypoint-initdb.d/roles.sh:ro" \
			--publish 127.0.0.1::5432 \
			"$image" -c timescaledb.max_background_workers=0 -c timescaledb.telemetry_level=off >/dev/null
	fi
	# The image's first start runs a server that listens on no TCP port, so a TCP check
	# passes only on the final server.
	for _ in $(seq 60); do
		docker exec "$name" pg_isready --quiet --host 127.0.0.1 --username postgres && break
		sleep 1
	done
	docker exec "$name" pg_isready --quiet --host 127.0.0.1 --username postgres
	port=$(docker port "$name" 5432/tcp | head -n 1)
	echo "export BT_TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:${port##*:}/postgres"
	;;
stop)
	docker rm --force --volumes "$name" >/dev/null
	;;
image)
	echo "$image"
	;;
*)
	echo "usage: $0 [start|stop|image]" >&2
	exit 2
	;;
esac
