#!/bin/bash

# Corrects the current state of the Uniswap V4 pools that logs from contracts other than the
# PoolManager changed, at the extractor's last stored block. See README.md for when to run it.
#
# Usage: ./correct_uniswap_v4_foreign_events.sh <database_name> <protocol_system> <chain> \
#            <fixed_spkg> <substreams_endpoint> [<port_number>]
#
#   protocol_system      extractor and protocol system name, e.g. uniswap_v4
#   chain                chain name in the database, e.g. bsc
#   fixed_spkg           the released spkg that indexes only PoolManager logs, for this chain
#   substreams_endpoint  e.g. bnb.streamingfast.io:443
#
# Needs SUBSTREAMS_API_TOKEN, substreams, jq, psql and cargo. The extractor must be stopped.

set -euo pipefail

if [ "$#" -lt 5 ] || [ "$#" -gt 6 ]; then
    echo "Usage: $0 <database_name> <protocol_system> <chain> <fixed_spkg> <substreams_endpoint> [<port_number>]"
    exit 1
fi

db_name=$1
protocol_system=$2
chain=$3
fixed_spkg=$(realpath "$4")
endpoint=$5
port_number=${6:-5432}

script_dir=$(cd "$(dirname "$0")" && pwd)
substreams_dir=$(realpath "$script_dir/../../../../protocols/substreams")
package_dir="$substreams_dir/ethereum-uniswap-v4/foreign-events"
work_dir="$PWD/${protocol_system}_${chain}_$(date '+%Y%m%d_%H%M%S')"
mkdir "$work_dir"

echo ""
echo 'RECOMMENDATION: As a precaution, please take a db snapshot before proceeding.'
echo "The $protocol_system extractor on $chain must be stopped before you continue."
read -p 'Are you ready to proceed? (y/n) ' -n 1 -r
echo
if [[ ! $REPLY =~ ^[Yy]$ ]]; then
    echo "Exiting..."
    exit 1
fi

read -r -p "Enter PostgreSQL username: " db_user
read -r -s -p "Enter PostgreSQL password: " db_password
echo
export PGPASSWORD="$db_password"
psql_cmd=(psql -d "$db_name" -h localhost -p "$port_number" -U "$db_user" -v ON_ERROR_STOP=1)

# A command substitution, so set -e stops on a psql error; an empty result still reaches the check.
extraction_block=$("${psql_cmd[@]}" -At -F ' ' -v protocol_system="$protocol_system" -v chain="$chain" <<'EOF'
SELECT b.number, encode(b.hash, 'hex')
FROM extraction_state es
JOIN chain c ON c.id = es.chain_id
JOIN block b ON b.id = es.block_id
WHERE es.name = :'protocol_system' AND c.name = :'chain';
EOF
)
read -r block_number block_hash <<<"$extraction_block"
if [ -z "$block_number" ]; then
    echo "No extraction state for $protocol_system on $chain."
    exit 1
fi
echo "Last stored block: $block_number"

# map_events of the fixed package takes the PoolManager address as its param. Packages that
# index logs of any emitter have no such param.
pool_manager=$(substreams info "$fixed_spkg" --json |
    jq -r '.modules[] | select(.name == "map_events") | .inputs[] | select(.type == "params") | .name')
if [ -z "$pool_manager" ]; then
    echo "map_events of $fixed_spkg takes no PoolManager param: not a package that checks the emitter."
    exit 1
fi
echo "PoolManager: $pool_manager"

# The components' balance owner is the PoolManager of the chain the database indexes.
pool_manager_components=$("${psql_cmd[@]}" -At -v protocol_system="$protocol_system" -v chain="$chain" \
    -v pool_manager="$pool_manager" <<'EOF'
SELECT count(*)
FROM protocol_state_default psd
JOIN protocol_component pc ON pc.id = psd.protocol_component_id
JOIN protocol_system ps ON ps.id = pc.protocol_system_id
JOIN chain c ON c.id = pc.chain_id
WHERE ps.name = :'protocol_system' AND c.name = :'chain'
  AND psd.attribute_name = 'balance_owner'
  AND psd.attribute_value = decode(lower(:'pool_manager'), 'hex');
EOF
)
if [ "$pool_manager_components" -eq 0 ]; then
    echo "No $protocol_system component on $chain has $pool_manager as balance owner: $fixed_spkg is for another chain."
    exit 1
fi

(cd "$substreams_dir" && cargo build --release --target wasm32-unknown-unknown -p ethereum-uniswap-v4-foreign-events)

echo "Running map_corrections at block $block_number (backfills the stores not yet cached)..."
(cd "$package_dir" && FIXED_SPKG="$fixed_spkg" substreams run foreign-events.yaml map_corrections \
    -e "$endpoint" \
    -s "$block_number" -t +1 \
    -p map_foreign_logs="$pool_manager" \
    --production-mode \
    --limit-processed-blocks 0 \
    -o jsonl) > "$work_dir/corrections.jsonl"

# Corrections always carry the block hash, so every block has an output line.
corrections=$(grep '^{' "$work_dir/corrections.jsonl" |
    jq -c --arg block "$block_number" 'select(."@module" == "map_corrections" and (."@block" | tostring) == $block) | ."@data"')
if [ -z "$corrections" ]; then
    echo "map_corrections gave no output for block $block_number."
    exit 1
fi
output_hash=$(echo "$corrections" | jq -r '.blockHash | ltrimstr("0x")')
if [ "$output_hash" != "$block_hash" ]; then
    echo "Block $block_number is 0x$output_hash on $endpoint and 0x$block_hash in the database: wrong endpoint."
    exit 1
fi

echo "$corrections" | jq -r '.pools // [] | .[]
    | [.poolId, .firstForeignBlock, .initializeLogs, .swapLogs, .modifyLiquidityLogs, .protocolFeeUpdatedLogs]
    | map(. // "0") | @tsv' > "$work_dir/pools.tsv"
echo "$corrections" | jq -r '.pools // [] | .[] | .poolId as $id
    | ((.attributes // [])[] | [$id, .name, (.value | ltrimstr("0x")), "false"]),
      ((.deletedAttributes // [])[] | [$id, ., "", "true"])
    | @csv' > "$work_dir/state.csv"
echo "$corrections" | jq -r '.pools // [] | .[] | .poolId as $id
    | (.balances // [])[] | [$id, (.token | ltrimstr("0x")), (.balance | ltrimstr("0x"))]
    | @csv' > "$work_dir/balances.csv"

if [ ! -s "$work_dir/pools.tsv" ]; then
    echo "No foreign log touched a pool up to block $block_number: nothing to correct."
    exit 0
fi

echo ""
echo "Pools touched by foreign logs (pool, first block, Initialize, Swap, ModifyLiquidity, ProtocolFeeUpdated):"
column -t "$work_dir/pools.tsv"

run_sql() {
    (cd "$work_dir" && "${psql_cmd[@]}" \
        -v protocol_system="$protocol_system" \
        -v chain="$chain" \
        -v block_number="$block_number" \
        -v finish="$1" \
        -f "$script_dir/correct_state.sql")
}

echo ""
echo "Inputs: $work_dir/state.csv and $work_dir/balances.csv. Edit them now to leave out a change."
read -p "Press enter to continue with the dry run. " -r

echo ""
echo "Changes (dry run, rolled back):"
run_sql ROLLBACK | tee "$work_dir/changes.log"

read -p "Do you want to apply these changes? (y/n) " -n 1 -r
echo
if [[ ! $REPLY =~ ^[Yy]$ ]]; then
    echo "Exiting without changes. Inputs and the dry run are in $work_dir."
    exit 1
fi

run_sql COMMIT > "$work_dir/applied.log"
echo "Applied. Inputs and logs are in $work_dir."
