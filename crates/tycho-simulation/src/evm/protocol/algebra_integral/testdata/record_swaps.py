"""Records `base_weth_usdc_swaps.csv`: swaps of Nami's Base WETH/USDC pool with the pool's state
before each, so `quotes_equal_the_pools_swaps_on_chain` in `state.rs` quotes each swap from that
state and compares it with what the pool paid.

For each transaction in `TRANSACTIONS`:

- the block must have no other transaction that logs from the pool, so the state at the block
  before is the state the swap met;
- `globalState()` and `liquidity()` at the block before give the price, tick and liquidity;
- the initialized ticks around the price come from walking the pool's tick list at the block
  before: five from `prevTickGlobal()` down and five from `nextTickGlobal()` up, each with its
  `liquidityDelta`;
- the `SwapFee` event gives the fee (`overrideFee`), the `Swap` event the amounts and the state
  after.

To add a swap, append its hash to `TRANSACTIONS`. Usage, from this directory:

    BASE_RPC_URL=<rpc url> python3 -I record_swaps.py

The node must serve calls at past blocks. The RPC URL is read from the environment, not the
command line, since it usually carries a key.
"""

import json
import os
import pathlib
import sys
import urllib.request

# Seconds an RPC call may take before the recording fails.
HTTP_TIMEOUT = 60
POOL = "0x0e8af367dba0c9cb4674d38539ef3465a25a7237"
TRANSACTIONS = [
    "0x0347e32e76103dbdbe9f6c111e02fc8fe8d94896108f3e552db04de560a3afdf",
    "0x9d2a26b54ae13a7f0dad90be9902cb659e5a55847523d45deaa516c64cccfd9f",
    "0x30ebeb8d9ba66e9f50899dd8b1baf9f32daac9b2f2f03932d4cef240bfd4b4b0",
    "0x7fdf6f4ef6411bc77fc6dce4dbdd7a6d28d2a8b9462627395a7d4f6b539c1d31",
    "0x60271cb60e1adc358cfadd731d58a6bebe5dfbd0d0f8e2c03ca55ec724eb561a",
    "0xd4c05893ef1d8738c7ac1f2afa4419d5725a6f3502a145a7d56b609dab46cc15",
    "0x7c22a8ccb5d3ff331f7ea64c68145f4e679fff4e62f844ecec70e42ec423452b",
    "0x94433b55433c6a3043f876eccc1cf9febd75c3232ce50527cd9457c746b6c0c8",
]
# Initialized ticks read on each side of the price.
TICKS_PER_SIDE = 5
SWAP_TOPIC = "0xc42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67"
SWAP_FEE_TOPIC = "0x9443903d84c9719611bd4bba871daaf18a3950d00d5d78b1a2fa701f76df54ff"
GLOBAL_STATE = "0xe76c01e4"
LIQUIDITY = "0x1a686502"
PREV_TICK_GLOBAL = "0x050a4d21"
NEXT_TICK_GLOBAL = "0xd5c35a7e"
TICKS = "0xf30dba93"
HEADER = """\
# Swaps of Nami's Base WETH/USDC pool 0x0e8af367dba0c9cb4674d38539ef3465a25a7237, each the only
# transaction touching the pool in its block. The pool's state and its initialized ticks around
# the price are read at the block before; the fee is the SwapFee event's overrideFee; amounts and
# the state after are the Swap event's. Ticks are index:liquidityDelta, separated by semicolons.
# Recorded by record_swaps.py.
# tx,block,zero_for_one,amount_in,amount_out,fee,price,tick,liquidity,price_after,tick_after,liquidity_after,ticks
"""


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


def words(data):
    data = data[2:]
    return [int(data[i : i + 64], 16) for i in range(0, len(data), 64)]


def signed(value, bits=256):
    return value - (1 << bits) if value >> (bits - 1) else value


def call(url, data, block):
    return words(rpc(url, "eth_call", [{"to": POOL, "data": data}, hex(block)]))


def tick_argument(tick):
    return f"{tick % (1 << 256):064x}"


def tick_list(url, block):
    """`TICKS_PER_SIDE` initialized ticks at or below the price and as many above it."""
    ticks = {}
    for start, step in ((PREV_TICK_GLOBAL, 2), (NEXT_TICK_GLOBAL, 3)):
        tick = signed(call(url, start, block)[0])
        for _ in range(TICKS_PER_SIDE):
            # (liquidityTotal, liquidityDelta, prevTick, nextTick, outerFeeGrowth0, outerFeeGrowth1)
            fields = call(url, TICKS + tick_argument(tick), block)
            ticks[tick] = signed(fields[1])
            tick = signed(fields[step])
    return ";".join(f"{index}:{net}" for index, net in sorted(ticks.items()))


def record(url, tx):
    receipt = rpc(url, "eth_getTransactionReceipt", [tx])
    block = int(receipt["blockNumber"], 16)
    pool_logs = rpc(
        url, "eth_getLogs", [{"address": POOL, "fromBlock": hex(block), "toBlock": hex(block)}]
    )
    if {log["transactionHash"] for log in pool_logs} != {tx}:
        sys.exit(f"{tx}: another transaction touches the pool in block {block}")

    logs = [log for log in receipt["logs"] if log["address"].lower() == POOL]
    [swap] = [log for log in logs if log["topics"][0] == SWAP_TOPIC]
    [swap_fee] = [log for log in logs if log["topics"][0] == SWAP_FEE_TOPIC]
    amount0, amount1, price_after, liquidity_after, tick_after = words(swap["data"])
    amount0, amount1 = signed(amount0), signed(amount1)
    zero_for_one = amount0 > 0
    amount_in, amount_out = (amount0, -amount1) if zero_for_one else (amount1, -amount0)

    before = block - 1
    price, tick = call(url, GLOBAL_STATE, before)[:2]
    [liquidity] = call(url, LIQUIDITY, before)
    columns = [
        tx,
        block,
        str(zero_for_one).lower(),
        amount_in,
        amount_out,
        words(swap_fee["data"])[0],
        price,
        signed(tick),
        liquidity,
        price_after,
        signed(tick_after),
        liquidity_after,
        tick_list(url, before),
    ]
    return ",".join(str(column) for column in columns) + "\n"


def main():
    url = os.environ.get("BASE_RPC_URL")
    if not url:
        sys.exit("set BASE_RPC_URL")
    rows = [record(url, tx) for tx in TRANSACTIONS]
    path = pathlib.Path(__file__).resolve().parent / "base_weth_usdc_swaps.csv"
    path.write_text(HEADER + "".join(rows))


if __name__ == "__main__":
    main()
