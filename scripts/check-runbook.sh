#!/usr/bin/env bash
# Fails when an alert of deploy/prometheus/alerts.yaml has no `### <alert>` section in
# docs/operations.md, or when its runbook_url does not link to that section. Names each offender.
#
#   scripts/check-runbook.sh
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
alerts=$root/deploy/prometheus/alerts.yaml
runbook=$root/docs/operations.md

# One line per rule: the alert's name, a tab, and its runbook_url, empty when it has none.
rules=$(awk '
	/^[[:space:]]*- alert:/ { if (name != "") print name "\t" url; name = $3; url = "" }
	/^[[:space:]]*runbook_url:/ { url = $2 }
	END { if (name != "") print name "\t" url }
' "$alerts")

if [[ -z $rules ]]; then
	echo "no alert found in ${alerts#"$root"/}" >&2
	exit 1
fi

failed=0
while IFS=$'\t' read -r name url; do
	if ! grep -qx "### $name" "$runbook"; then
		echo "$name: ${runbook#"$root"/} has no section \"### $name\"" >&2
		failed=1
	fi
	# GitHub's anchor of a heading that is one word is the word in lower case.
	anchor=$(printf '%s' "$name" | tr '[:upper:]' '[:lower:]')
	if [[ $url != *"/docs/operations.md#$anchor" ]]; then
		echo "$name: runbook_url is \"$url\", which does not end in /docs/operations.md#$anchor" >&2
		failed=1
	fi
done <<<"$rules"

if [[ $failed -eq 0 ]]; then
	echo "every alert has a runbook section: $(wc -l <<<"$rules" | tr -d ' ') alerts"
fi
exit "$failed"
