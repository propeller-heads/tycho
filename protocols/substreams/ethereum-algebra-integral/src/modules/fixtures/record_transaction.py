"""Records one transaction for the recorded-block tests of `6_map_protocol_changes.rs`: its logs,
from the receipt, and the storage words it changed, from a `prestateTracer` diff.

Writes `<chain>_<block>.txt` next to this script:

    tx <hash> <block> <transaction index>
    log <log index> <address> <topics, comma separated> <data>
    write <address> <slot> <value before> <value after>

The diff gives each changed word once, with its value before and after the transaction, so a
word written twice appears as one write; the tests apply the writes after the logs.

With `--keep`, only the logs and writes of the listed addresses are kept, and every `Upgraded`
and `BeaconUpgraded` log, so a transaction that upgrades many proxies records only the ones a
test follows and the upgrades it must ignore.

Usage, from this directory:

    RPC_URL=<rpc url> python3 -I record_transaction.py ethereum <tx hash> [--keep <address,...>]

`<chain>` is ethereum, base or robinhood, read from `RPC_URL`, `BASE_RPC_URL` or
`ROBINHOOD_RPC_URL`. The node must serve `debug_traceTransaction`. The RPC URL is read from the
environment, not the command line, since it usually carries a key.
"""

import json
import os
import pathlib
import sys
import urllib.request

# Seconds an RPC call may take before the recording fails.
HTTP_TIMEOUT = 120
RPC_VARIABLES = {"ethereum": "RPC_URL", "base": "BASE_RPC_URL", "robinhood": "ROBINHOOD_RPC_URL"}
ZERO_WORD = "0x" + "0" * 64
UPGRADE_TOPICS = {
    # Upgraded(address)
    "0xbc7cd75a20ee27fd9adebab32041f755214dbc6bffa90cc0225b39da2e5c2d3b",
    # BeaconUpgraded(address)
    "0x1cf3b03a6cf19fa2baba4df148e9dcabedea7f8a5c07840e207e5c089be95d3e",
}


def rpc(url, method, params):
    body = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
    request = urllib.request.Request(
        url,
        data=json.dumps(body).encode(),
        headers={"Content-Type": "application/json", "User-Agent": "tycho-fixture"},
    )
    with urllib.request.urlopen(request, timeout=HTTP_TIMEOUT) as response:
        reply = json.load(response)
    if "error" in reply:
        sys.exit(f"{method} {params} failed: {reply['error']}")
    return reply["result"]


def storage_writes(url, tx, keep):
    diff = rpc(
        url,
        "debug_traceTransaction",
        [tx, {"tracer": "prestateTracer", "tracerConfig": {"diffMode": True}}],
    )
    writes = []
    addresses = set(diff["pre"]) | set(diff["post"])
    for address in sorted(addresses):
        if keep is not None and address.lower() not in keep:
            continue
        before = diff["pre"].get(address, {}).get("storage") or {}
        after = diff["post"].get(address, {}).get("storage") or {}
        for slot in sorted(set(before) | set(after)):
            old = before.get(slot, ZERO_WORD)
            # A word cleared to zero is in `pre` only.
            new = after.get(slot, ZERO_WORD)
            if old != new:
                writes.append(f"write {address.lower()} {slot} {old} {new}\n")
    return writes


def main():
    arguments = sys.argv[1:]
    keep = None
    if len(arguments) == 4 and arguments[2] == "--keep":
        keep = {address.lower() for address in arguments[3].split(",")}
        arguments = arguments[:2]
    if len(arguments) != 2 or arguments[0] not in RPC_VARIABLES:
        sys.exit("usage: record_transaction.py ethereum|base|robinhood <tx hash> [--keep <a,b>]")
    chain, tx = arguments
    url = os.environ.get(RPC_VARIABLES[chain])
    if not url:
        sys.exit(f"set {RPC_VARIABLES[chain]}")

    receipt = rpc(url, "eth_getTransactionReceipt", [tx])
    block = int(receipt["blockNumber"], 16)
    lines = [f"tx {tx} {block} {int(receipt['transactionIndex'], 16)}\n"]
    for log in receipt["logs"]:
        address = log["address"].lower()
        if keep is not None and address not in keep and log["topics"][0] not in UPGRADE_TOPICS:
            continue
        topics = ",".join(log["topics"])
        index = int(log["logIndex"], 16)
        lines.append(f"log {index} {address} {topics} {log['data']}\n")
    lines.extend(storage_writes(url, tx, keep))

    path = pathlib.Path(__file__).resolve().parent / f"{chain}_{block}.txt"
    path.write_text("".join(lines))


if __name__ == "__main__":
    main()
