#!/bin/bash
set -e

# Check arguments
if [ "$#" -lt 1 ]; then
	echo "Usage: $0 protocol1[=filter] [protocol2 ...] or \"$0 'protocol1[=filter] protocol2'\""
	exit 1
fi
if [ "$#" -eq 1 ] && [[ "$1" == *" "* ]]; then
	IFS=' ' read -r -a args <<< "$1"
else
	args=("$@")
fi

# Check required binaries
errors=()
for bin in tycho-indexer tycho-protocol-sdk substreams forge cast; do
    if command -v "$bin" >/dev/null 2>&1; then
        "$bin" --version || echo "$bin does not support --version"
    else
        errors+=("Binary '$bin' not found in PATH")
    fi
done
if [ "${#errors[@]}" -ne 0 ]; then
    for err in "${errors[@]}"; do
        echo "$err"
    done
    exit 1
fi

# Infer the chain from the protocol name prefix.
infer_chain() {
    local protocol="$1"
    case "$protocol" in
        arc-*)      echo "arc" ;;
        # Named for no chain; their integration tests cover the Base deployments.
        base-*|evm-aero-basic|evm-aero-cl) echo "base" ;;
        arbitrum-*) echo "arbitrum" ;;
        unichain-*) echo "unichain" ;;
        bsc-*)      echo "bsc" ;;
        polygon-*)  echo "polygon" ;;
        robinhood-*) echo "robinhood" ;;
        elysium-*)  echo "elysium" ;;
        *)          echo "ethereum" ;;
    esac
}

# The per-protocol loop below exports RPC_URL for the package it is about to run, so keep the
# generic endpoint in a separate variable that stays intact across iterations.
GENERIC_RPC_URL="${RPC_URL:-}"

# Return the appropriate RPC URL for the given protocol.
# Most chain-specific URLs fall back to generic RPC_URL. Arc, Robinhood and Elysium require
# explicit archive endpoints.
get_rpc_url() {
    local protocol="$1"
    case "$protocol" in
        arc-*)      echo "${ARC_RPC_URL:?ARC_RPC_URL must be set to an archive RPC to test an arc-* package}" ;;
        base-*|evm-aero-basic|evm-aero-cl) echo "${BASE_RPC_URL:-$GENERIC_RPC_URL}" ;;
        arbitrum-*) echo "${ARBITRUM_RPC_URL:-$GENERIC_RPC_URL}" ;;
        unichain-*) echo "${UNICHAIN_RPC_URL:-$GENERIC_RPC_URL}" ;;
        bsc-*)      echo "${BSC_RPC_URL:-$GENERIC_RPC_URL}" ;;
        polygon-*)  echo "${POLYGON_RPC_URL:-$GENERIC_RPC_URL}" ;;
        robinhood-*) echo "${ROBINHOOD_RPC_URL:?ROBINHOOD_RPC_URL must be set to an archive RPC to test a robinhood-* package}" ;;
        elysium-*)  echo "${ELYSIUM_RPC_URL:?ELYSIUM_RPC_URL must be set to an archive RPC to test an elysium-* package}" ;;
        *)          echo "$GENERIC_RPC_URL" ;;
    esac
}

# Test mode: "range" (block ranges from the yaml, default) or "full" (continuous sync from the
# initial block to the chain tip). Full mode runs indefinitely.
MODE="${MODE:-range}"
case "$MODE" in
	range|full) ;;
	*) echo "Invalid MODE '$MODE' (expected 'range' or 'full')"; exit 1 ;;
esac

# Run tests
for test in "${args[@]}"; do
	protocol="${test%%=*}"
	suffix="${test#*=}"
	chain=$(infer_chain "$protocol")
	rpc_url=$(get_rpc_url "$protocol")
	export RPC_URL="$rpc_url"
	echo "Running '$MODE' tests for protocol: $protocol (chain: $chain)"
	# --prebuilt-wasm: the builder stage compiled every WASM binary and this image ships no Rust
	# toolchain, so the packages must be packed as they are.
	cmd=(tycho-protocol-sdk "$MODE" --package "$protocol" --chain "$chain" \
		--rpc-url "$rpc_url" --db-url "$DATABASE_URL" --prebuilt-wasm)
	# The "=" suffix in PROTOCOLS means different things per mode:
	#   range → --match-test (run the test cases whose name contains it)
	#   full  → --initial-block (start syncing from this block)
	if [[ "$test" == *"="* ]]; then
		if [ "$MODE" = "full" ]; then
			cmd+=(--initial-block "$suffix")
		else
			cmd+=(--match-test "$suffix")
		fi
	fi
	# REPORT_DIR: write each package's test report there, as <package>.json for range and
	# <package>.jsonl for full (one line per failed update, strict packages only).
	if [ -n "${REPORT_DIR:-}" ]; then
		mkdir -p "$REPORT_DIR"
		if [ "$MODE" = "full" ]; then
			cmd+=(--report "$REPORT_DIR/$protocol.jsonl")
		else
			cmd+=(--report "$REPORT_DIR/$protocol.json")
		fi
	fi
	"${cmd[@]}"
done
