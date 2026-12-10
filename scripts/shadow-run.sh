#!/usr/bin/env bash
# Records the shadow run. Runs `bt-indexer compat diff --json` every 10 minutes and appends the
# line each run prints to runs.jsonl. A difference never stops it, and neither does a run that
# fails: that run is recorded as one line with an `error` and one difference.
#
#   SQUID_URL=<the squid's base URL> scripts/shadow-run.sh
#
# The squid URL comes only from the environment. This script never prints it, and neither does
# `compat diff`. The database URL and our API's address come from the indexer's configuration:
# BT_DATABASE__URL, and INDEXER_URL or api.listen_addr.
# It needs jq, and cargo unless SHADOW_BIN names a binary.
#
#   SHADOW_RUNS      Runs to record, default 144, which is 24 hours.
#   SHADOW_INTERVAL  Seconds from the start of one run to the start of the next, default 600.
#                    A run that takes longer is followed at once by the next one.
#   SHADOW_OUT       The file to append to, default runs.jsonl. It must not hold runs already,
#                    because a record starts again after a fix.
#   SHADOW_BIN       A binary to run as it is. Without it, the script builds the release
#                    binary of this checkout first, so a record after a fix runs the fix.
#
# What `compat diff` writes to stderr goes to the file beside SHADOW_OUT that ends in .log.
#
# The check of M4, after the last run:
#
#   jq -s 'length, (map(.differences) | add)' runs.jsonl    prints 144 and 0
#   jq -s 'map(.skipped // 0) | add' runs.jsonl             routes that were not compared

set -euo pipefail

cd "$(dirname "$0")/.."

runs=${SHADOW_RUNS:-144}
interval=${SHADOW_INTERVAL:-600}
out=${SHADOW_OUT:-runs.jsonl}
bin=${SHADOW_BIN:-}
log=${out%.jsonl}.log

if [[ -z ${SQUID_URL:-} ]]; then
	echo "SQUID_URL is not set. Export the squid's base URL and run again." >&2
	exit 2
fi
command -v jq >/dev/null || { echo "jq is not on the PATH" >&2; exit 2; }
if [[ -s $out ]]; then
	echo "$out already holds $(wc -l <"$out" | tr -d ' ') runs. Move it away, or name another" \
		"file in SHADOW_OUT." >&2
	exit 2
fi
if [[ -z $bin ]]; then
	SQLX_OFFLINE=true cargo build --release -p bt-indexer
	bin=target/release/bt-indexer
elif [[ ! -x $bin ]]; then
	echo "SHADOW_BIN names $bin, which is not an executable file." >&2
	exit 2
fi
echo "indexer commit $(git rev-parse HEAD)$(git diff --quiet HEAD || echo ', with local changes')"

summary() {
	[[ -s $out ]] || return 0
	jq -rs '"\(length) runs, \(map(.differences) | add) differences, " +
		"\(map(.deviations // 0) | add) documented deviations, " +
		"\(map(.skipped // 0) | add) routes skipped"' "$out"
}
# A signal ends the record after the run in progress is written, not before.
stopping=
trap 'stopping=1' INT TERM

is_report_line() {
	[[ $(wc -l <<<"$1") -eq 1 ]] &&
		jq -e 'type == "object" and (.differences | type == "number")' <<<"$1" >/dev/null 2>&1
}

failed_run_line() {
	jq -cn --arg at "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --argjson status "$1" \
		'{at: $at, error: "compat diff exited \($status) without a report line", differences: 1}'
}

start=$(date +%s)
for ((run = 1; run <= runs; run++)); do
	wait_secs=$((start + (run - 1) * interval - $(date +%s)))
	if ((wait_secs > 0)); then
		sleep "$wait_secs" &
		wait $! || kill $! 2>/dev/null || true
	fi
	[[ -z $stopping ]] || break

	status=0
	line=$("$bin" compat diff --json 2>>"$log") || status=$?
	if ! is_report_line "$line"; then
		# Ctrl-C reaches the run too, and a run that was stopped is not a failed run.
		[[ -z $stopping ]] || break
		line=$(failed_run_line "$status")
	fi
	echo "$line" >>"$out"

	jq -r --arg run "$run/$runs" '"run \($run) \(.at): \(.differences) differences, " +
		"\(.deviations // 0) documented deviations, \(.skipped // 0) routes skipped" +
		(if .error then ", error: \(.error)" else "" end)' <<<"$line"
	[[ -z $stopping ]] || break
done

summary
[[ -z $stopping ]] || exit 130
