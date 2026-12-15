#!/usr/bin/env bash
# Builds the image and starts `db`, `migrate` and `api` of deploy/compose.yaml, in a compose
# project of its own with passwords made for this run. It passes when the API answers from the
# migrated database. It needs no node, and it removes the project and its volumes when it ends.
#
#   scripts/smoke.sh
#
#   API_PORT, DB_PORT   The host ports, default 18080 and 15432.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
export API_PORT=${API_PORT:-18080} DB_PORT=${DB_PORT:-15432}
export DB_SUPERUSER_PASSWORD DB_WRITER_PASSWORD DB_READER_PASSWORD GRAFANA_ADMIN_PASSWORD
DB_SUPERUSER_PASSWORD=$(openssl rand -hex 24)
DB_WRITER_PASSWORD=$(openssl rand -hex 24)
DB_READER_PASSWORD=$(openssl rand -hex 24)
GRAFANA_ADMIN_PASSWORD=$(openssl rand -hex 24)
# `ingest` does not start here. Compose refuses the file while its node URL is empty.
export BT_CHAIN__URLS=ws://127.0.0.1:9
BT_GIT_COMMIT=$(git -C "$root" rev-parse --short=12 HEAD)
# A tag of its own, so that the image of a stack on this machine stays as it is.
export BT_GIT_COMMIT BT_IMAGE=bt-indexer-smoke

compose() {
	docker compose --project-name bt-smoke --env-file /dev/null -f "$root/deploy/compose.yaml" "$@"
}
finish() {
	local status=$?
	[[ $status -eq 0 ]] || compose logs --no-color migrate api >&2 || true
	compose down --volumes --remove-orphans >/dev/null 2>&1 || true
	docker image rm "$BT_IMAGE" >/dev/null 2>&1 || true
	exit "$status"
}
trap finish EXIT

compose up --detach --wait --build db migrate api

version=$(compose exec -T api bt-indexer --version)
echo "$version"
[[ $version == *"(commit $BT_GIT_COMMIT)" ]] || {
	echo "smoke.sh: the image does not name commit $BT_GIT_COMMIT" >&2
	exit 1
}

api=http://127.0.0.1:$API_PORT
curl --fail --silent --show-error --retry 30 --retry-connrefused --retry-delay 1 --output /dev/null "$api/healthz"
curl --fail --silent --show-error "$api/v1/subnets"
echo
compose exec -T api bt-indexer status
