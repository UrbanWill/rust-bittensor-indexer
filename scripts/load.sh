#!/usr/bin/env bash
# Load-tests the data routes of a release build, then checks that overload is shed.
#
#   scripts/load.sh seed   Create the database bt_load on the compose server, migrate it, and
#                          fill it from scripts/load-seed.sql. The seed writes no epoch APY
#                          sums, so the stake routes answer a null `net` off root.
#   scripts/load.sh        Run the load test and the overload run. Exits 1 when a check fails.
#   scripts/load.sh drop   Drop bt_load.
#
# The server and oha run on this machine, against the `db` service of deploy/compose.yaml.
# It needs docker, cargo, curl, and jq. It installs oha when PATH has none.
#
#   LOAD_DB                The database to read, default bt_load. `LOAD_DB=bt` reads the
#                          indexed one. `seed` and `drop` take only bt_load, or a name
#                          that adds a-z, 0-9, or _ to it.
#   LOAD_NETUID            The subnet of /v1/subnets/{netuid}/stakes. Default: the subnet with
#                          the most epoch_dividend rows.
#   LOAD_HOTKEY            The hotkey of /v1/validators/{hotkey}/stakes. Default: the validator
#                          of rank 1.
#   LOAD_RATE              Requests a second on each route, default 200.
#   LOAD_SECONDS           Seconds on each route, default 60.
#   LOAD_OVERLOAD_LIMIT    api.max_concurrent_requests of the overload run, default 2.
#   LOAD_OVERLOAD_RATE     Requests a second of the overload run, default 400.
#   LOAD_OVERLOAD_SECONDS  Seconds of the overload run, default 20.

set -euo pipefail

cd "$(dirname "$0")/.."

db=${LOAD_DB:-bt_load}
rate=${LOAD_RATE:-200}
seconds=${LOAD_SECONDS:-60}
overload_limit=${LOAD_OVERLOAD_LIMIT:-2}
overload_rate=${LOAD_OVERLOAD_RATE:-400}
overload_seconds=${LOAD_OVERLOAD_SECONDS:-20}

listen=127.0.0.1:18080
api=http://$listen
# The passwords of the compose server, from .env when the shell does not set them.
if [[ -f .env ]]; then
    set -a
    # shellcheck disable=SC1091
    . ./.env
    set +a
fi
database_url=postgres://bt:${DB_SUPERUSER_PASSWORD:?set DB_SUPERUSER_PASSWORD, as .env.example shows}@127.0.0.1:${DB_PORT:-55432}/$db
# serve refuses a role that can write. deploy/roles.sql creates this one on the compose server.
read_url=postgres://bt_reader:${DB_READER_PASSWORD:?set DB_READER_PASSWORD, as .env.example shows}@127.0.0.1:${DB_PORT:-55432}/$db
# oha opens this many connections. A request waits for a free one, and --latency-correction
# counts that wait, so the limit does not hide a slow server.
connections=200

server=
watchers=()
tmp=

die() {
    echo "load.sh: $*" >&2
    exit 1
}

psql() {
    docker compose -f deploy/compose.yaml exec -T db psql -U bt -v ON_ERROR_STOP=1 "$@"
}

# `seed` and `drop` put the name into SQL unquoted, where PostgreSQL folds `BT` to `bt`.
only_a_load_database() {
    local LC_ALL=C
    [[ $db =~ ^bt_load[a-z0-9_]*$ ]] \
        || die "\`$1\` refuses the database \`$db\`. It takes bt_load, or bt_load and then a-z, 0-9, or _"
}

binary() {
    cargo build --release -p bt-indexer >&2
    echo "$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/release/bt-indexer"
}

seed() {
    only_a_load_database seed
    local bin
    bin=$(binary)
    if [[ -z $(psql -d postgres -Atc "SELECT 1 FROM pg_database WHERE datname = '$db'") ]]; then
        psql -d postgres -c "CREATE DATABASE $db"
    fi
    BT_DATABASE__URL=$database_url "$bin" migrate
    psql -d "$db" -f - <scripts/load-seed.sql
    psql -d "$db" -c 'VACUUM ANALYZE'
}

drop() {
    only_a_load_database drop
    psql -d postgres -c "DROP DATABASE IF EXISTS $db WITH (FORCE)"
}

stop_server() {
    [[ -n $server ]] || return 0
    kill "$server" 2>/dev/null || true
    wait "$server" 2>/dev/null || true
    server=
}

stop_watchers() {
    local pid
    for pid in "${watchers[@]:-}"; do
        [[ -n $pid ]] || continue
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    done
    watchers=()
}

cleanup() {
    stop_watchers
    stop_server
    [[ -z $tmp ]] || rm -rf "$tmp"
}

# Starts `serve` and waits until /readyz answers 200, so the load meets a server that reads
# the seeded database.
# $2 is api.max_concurrent_requests, or empty for the default. A server that already answers
# on the port would take the load in the place of this build, so it refuses to start beside one.
start_server() {
    local bin=$1 limit=${2:-} ready
    ! curl -s -o /dev/null --max-time 2 "$api/healthz" \
        || die "a server already answers on $listen. Stop it first"
    env BT_DATABASE__READ_URL="$read_url" \
        BT_API__LISTEN_ADDR="$listen" \
        BT_TELEMETRY__METRICS_ADDR=127.0.0.1:19101 \
        BT_TELEMETRY__LOG_FORMAT=json \
        ${limit:+BT_API__MAX_CONCURRENT_REQUESTS=$limit} \
        "$bin" serve >"$tmp/serve.log" 2>&1 &
    server=$!
    for _ in $(seq 100); do
        kill -0 "$server" 2>/dev/null || die "serve stopped: $(tail -n 5 "$tmp/serve.log")"
        ready=$(curl -s -o "$tmp/readyz" -w '%{http_code}' "$api/readyz" || true)
        [[ $ready != 200 ]] || return 0
        sleep 0.1
    done
    die "/readyz answers $ready: $(cat "$tmp/readyz")"
}

# Sends `$2` requests a second at `$1` for `$3` seconds and writes oha's JSON report to `$4`.
#
# With -q and --latency-correction oha times each request from the moment its rate schedules
# it, not from the moment a connection is free to send it. -w lets the requests in flight at
# the end finish, where oha would otherwise count each as an error.
fire() {
    oha -q "$2" -z "${3}s" -c "$connections" --latency-correction -w \
        --no-tui --output-format json -o "$4" "$api$1"
}

# Prints one row of the table from an oha report: the percentiles in ms, each status with its
# count, the requests that got no answer, and the mean bytes of a body as sent. oha asks for
# gzip, so that is the compressed size. `$2` is appended as further columns.
report() {
    jq -r --arg route "$1" --arg more "$2" '
        def ms: . * 100000 | round | . / 100;
        [
            $route,
            (.latencyPercentiles.p50 | ms),
            (.latencyPercentiles.p95 | ms),
            (.latencyPercentiles.p99 | ms),
            (.statusCodeDistribution | to_entries | map("\(.key)=\(.value)") | join(" ")),
            (.errorDistribution | [.[]] | add // 0),
            (.summary.sizePerRequest // 0)
        ] + ($more | split(" ")) | @tsv' "$3"
}

# The items a JSON body holds, to tell a real answer from `[]`.
items() {
    jq -r '.data | length' "$1"
}

# Prints a FAIL line for each check that route `$1` does not pass, from its oha report `$2` and
# its body `$3`, and returns 1 after any.
check() {
    local bad=0
    if [[ $(items "$3") == 0 ]] || ! jq -e --argjson sent "$((rate * seconds))" '
            (.statusCodeDistribution | keys == ["200"] and .["200"] >= $sent * 0.99)
            and (.errorDistribution | [.[]] | add // 0) == 0' "$2" >/dev/null; then
        echo "FAIL $1: not every request got 200 with a body that holds items"
        bad=1
    fi
    if ! jq -e '.latencyPercentiles.p99 | type == "number" and . < 0.1' "$2" >/dev/null; then
        echo "FAIL $1: p99 is $(jq -r '.latencyPercentiles.p99 * 100000 | round | . / 100' "$2") ms, not below 100"
        bad=1
    fi
    return "$bad"
}

run() {
    local bin failed=0 netuid hotkey route name out body status
    command -v curl >/dev/null || die "curl is not installed"
    command -v jq >/dev/null || die "jq is not installed"
    command -v oha >/dev/null || cargo install oha --locked
    bin=$(binary)
    tmp=$(mktemp -d)
    trap cleanup EXIT

    start_server "$bin"
    netuid=${LOAD_NETUID:-$(psql -d "$db" -Atc \
        "SELECT netuid FROM epoch_dividend GROUP BY netuid ORDER BY count(*) DESC, netuid LIMIT 1")}
    hotkey=${LOAD_HOTKEY:-$(curl -fsS "$api/v1/validators" | jq -r '.data[0].hotkey')}
    local routes=(
        "/v1/subnets"
        "/v1/validators"
        "/v1/subnets/$netuid/stakes"
        "/v1/subnets/0/stakes"
        "/v1/validators/$hotkey/stakes"
    )

    echo "database $db, commit $(git describe --always --dirty), $(oha --version), $(date -u +%FT%TZ)"
    echo "$rate requests a second for $seconds s on each route, after 5 s of the same load that is not counted."
    echo "Latency in ms, from each request's scheduled start to its last byte."
    echo
    {
        printf 'route\tp50\tp95\tp99\tstatus\tno answer\tgzip bytes\tjson bytes\titems\n'
        for route in "${routes[@]}"; do
            name=${route//\//_}
            out=$tmp/$name.json
            body=$tmp/$name.body
            status=$(curl -s -o "$body" -w '%{http_code}' "$api$route")
            [[ $status == 200 ]] || die "$route answers $status: $(head -c 300 "$body")"
            fire "$route" "$rate" 5 /dev/null
            fire "$route" "$rate" "$seconds" "$out"
            report "$route" "$(wc -c <"$body" | tr -d ' ') $(items "$body")" "$out"
        done
    } | column -t -s $'\t'
    echo

    for route in "${routes[@]}"; do
        name=${route//\//_}
        check "$route" "$tmp/$name.json" "$tmp/$name.body" || failed=1
    done

    stop_server
    start_server "$bin" "$overload_limit"
    route=/v1/subnets/$netuid/stakes
    out=$tmp/overload.json
    (while sleep 0.05; do curl -s -o /dev/null -w '%{http_code}\n' "$api/healthz"; done) \
        >"$tmp/healthz" &
    watchers+=($!)
    (until [[ $(curl -s -D "$tmp/shed.headers" -o "$tmp/shed.body" -w '%{http_code}' "$api$route") == 503 ]]; do
        sleep 0.01
    done) &
    watchers+=($!)
    fire "$route" "$overload_rate" "$overload_seconds" "$out"
    stop_watchers

    echo "Overload: api.max_concurrent_requests = $overload_limit, $overload_rate requests a second on $route for $overload_seconds s."
    echo
    {
        printf 'route\tp50\tp95\tp99\tstatus\tno answer\tgzip bytes\n'
        report "$route" "" "$out"
    } | column -t -s $'\t'
    echo "/healthz meanwhile: $(sort "$tmp/healthz" | uniq -c | awk '{ printf "%s=%s ", $2, $1 }')"
    echo "A 503 of $route: $(tr -d '\r' <"$tmp/shed.headers" | grep -i '^retry-after:' || echo 'no Retry-After'), $(cat "$tmp/shed.body")"

    jq -e '.statusCodeDistribution | (.["503"] // 0) > 0 and (keys - ["200", "503"] == [])' "$out" >/dev/null \
        || { echo "FAIL overload: the answers are not 200 and 503 only, with at least one 503"; failed=1; }
    # oha counts from the scheduled start, so a queue at this rate shows as seconds.
    jq -e '.latencyPercentiles.p99 < 1' "$out" >/dev/null \
        || { echo "FAIL overload: p99 is not below 1 s, so requests queued"; failed=1; }
    grep -qi '^retry-after: 1[[:space:]]*$' "$tmp/shed.headers" \
        || { echo "FAIL overload: a 503 carries no Retry-After: 1"; failed=1; }
    if [[ ! -s $tmp/healthz ]] || grep -qv '^200$' "$tmp/healthz"; then
        echo "FAIL overload: /healthz did not answer 200 every time"
        failed=1
    fi

    [[ $failed == 0 ]] && echo "PASS"
    return "$failed"
}

case ${1:-run} in
    seed) seed ;;
    run) run ;;
    drop) drop ;;
    *) die "unknown command \`$1\`. Read the top of this file" ;;
esac
