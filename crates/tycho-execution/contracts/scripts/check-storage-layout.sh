#!/usr/bin/env bash
# Compares the storage layout of the TychoRouterV3 implementation, ERC-7201
# namespaced fields included, with storage-layout/TychoRouterV3.json. Each
# field in the snapshot must keep its slot, offset and type. A new field that
# moves no existing one passes; a moved, retyped, renamed or removed one fails.
# With --write, the script rewrites the snapshot.
set -euo pipefail

cd "$(dirname "$0")/.."
snapshot=storage-layout/TychoRouterV3.json

read_layout() {
	forge inspect src/TychoRouterV3.sol:TychoRouterV3 storageLayout --json |
		jq '.types as $t | [.storage[] | {label: .label, slot: .slot,
			offset: .offset, type: ($t[.type].label)}]'
}

if [[ "${1:-}" == "--write" ]]; then
	read_layout >"$snapshot"
	exit 0
fi

old=$(cat "$snapshot")
new=$(read_layout)
if ! jq -n -e --argjson old "$old" --argjson new "$new" \
	'all($old[]; . as $field | any($new[]; . == $field))' >/dev/null; then
	echo "Storage layout of TychoRouterV3 changed incompatibly:" >&2
	diff <(echo "$old") <(echo "$new") >&2 || true
	echo "Append new fields only. For a new deployment, run $0 --write." >&2
	exit 1
fi
echo "Storage layout matches $snapshot"
