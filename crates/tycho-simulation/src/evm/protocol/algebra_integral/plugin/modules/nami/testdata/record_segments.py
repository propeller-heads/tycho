"""Records `nyse_segments.csv` and `gold_segments.csv`: what the deployed fee sources' `segmentAt`
returns every 40,037 seconds from 1 January 2026 to 1 January 2031.

The NYSE source is read on Base, the gold source on Ethereum, each with `eth_call` at the chain's
latest block. The sources are pure functions of the timestamp, so the block does not matter.

Each row is `timestamp,id,next_id,blend_bps`; `segments_match_the_contract` in `fee_source.rs`
replays them.

Usage, from this directory:

    BASE_RPC_URL=<rpc url> RPC_URL=<rpc url> python3 -I record_segments.py

The RPC URLs are read from the environment, not the command line, since they usually carry a key.
"""

import json
import os
import pathlib
import sys
import urllib.request

# Seconds an RPC call may take before the recording fails.
HTTP_TIMEOUT = 120
# Calls per JSON-RPC batch.
BATCH = 200
SEGMENT_AT = "0xc10f28c1"
START = 1_767_225_600
END = 1_924_992_000
STEP = 40_037
SOURCES = [
    ("BASE_RPC_URL", "0x146669E5670c08730599ED8182AC979c5d04E5d2", "nyse_segments.csv"),
    ("RPC_URL", "0xA7f5e79C7c88A917993dd4785dA700214C4429a6", "gold_segments.csv"),
]


def rpc_batch(url, calls):
    body = [
        {"jsonrpc": "2.0", "id": index, "method": method, "params": params}
        for index, (method, params) in enumerate(calls)
    ]
    request = urllib.request.Request(
        url,
        data=json.dumps(body).encode(),
        headers={"Content-Type": "application/json", "User-Agent": "tycho-fixture"},
    )
    with urllib.request.urlopen(request, timeout=HTTP_TIMEOUT) as response:
        replies = json.load(response)
    replies.sort(key=lambda reply: reply["id"])
    results = []
    for reply in replies:
        if "error" in reply:
            sys.exit(f"call {calls[reply['id']]} failed: {reply['error']}")
        results.append(reply["result"])
    return results


def segment_rows(url, source):
    timestamps = list(range(START, END, STEP))
    rows = []
    for first in range(0, len(timestamps), BATCH):
        chunk = timestamps[first : first + BATCH]
        calls = [
            (
                "eth_call",
                [{"to": source, "data": SEGMENT_AT + f"{timestamp:064x}"}, "latest"],
            )
            for timestamp in chunk
        ]
        for timestamp, result in zip(chunk, rpc_batch(url, calls)):
            words = [int(result[2 + 64 * i : 2 + 64 * (i + 1)], 16) for i in range(3)]
            rows.append(f"{timestamp},{words[0]},{words[1]},{words[2]}\n")
    return rows


def main():
    here = pathlib.Path(__file__).resolve().parent
    for variable, source, name in SOURCES:
        url = os.environ.get(variable)
        if not url:
            sys.exit(f"set {variable} to read {name}")
        (here / name).write_text("".join(segment_rows(url, source)))


if __name__ == "__main__":
    main()
