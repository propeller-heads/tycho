"""Records `live_build_swaps.csv`: one swap per Nami plugin build its beacons point at since the
upgrades of 2026-11-28, with the pool and its plugin as they stood at the block before, so
`quotes_equal_swaps_on_the_live_builds` in `state.rs` quotes each swap through the plugin's
handler and compares it with what the pool paid.

For each `(chain, transaction, pool)` in `SWAPS`:

- the block must have no other transaction that logs from the pool, so the state at the block
  before is the state the swap met;
- the pool's `globalState()` and `liquidity()` give the price, tick, last fee, plugin
  configuration and liquidity; its tick list gives five initialized ticks from
  `prevTickGlobal()` down and five from `nextTickGlobal()` up;
- the plugin is the pool's `plugin()`, its implementation is what its beacon's `implementation()`
  returns, and each module field the chain's manifest indexes is cut from the plugin's storage
  as `src/plugin/modules/` in the Substreams package lays it out;
- the swap block's timestamp is the one the plugin priced at; the `Swap` event gives the amounts
  and the state after.

Columns: chain, tx, block, timestamp, pool, last_fee, plugin_config, plugin, implementation,
zero_for_one, amount_in, amount_out, price, tick, liquidity, price_after, tick_after,
liquidity_after, ticks (index:liquidityDelta, separated by semicolons), fields (name=hex,
separated by semicolons).

Usage, from this directory:

    RPC_URL=<rpc url> BASE_RPC_URL=<rpc url> ROBINHOOD_RPC_URL=<rpc url> \\
        python3 -I record_live_build_swaps.py

The nodes must serve calls at past blocks. The RPC URLs are read from the environment, not the
command line, since they usually carry a key.
"""

import json
import os
import pathlib
import sys
import urllib.request

# Seconds an RPC call may take before the recording fails.
HTTP_TIMEOUT = 60
RPC_VARIABLES = {"ethereum": "RPC_URL", "base": "BASE_RPC_URL", "robinhood": "ROBINHOOD_RPC_URL"}
SWAPS = [
    # WETH/USDC on implementation 0x5312f83b…9d9e, no fee override.
    (
        "ethereum",
        "0x36cc31a50314991406c4d2e2efa9ce98e68ad6a36114eb290bf92fb7112bc55b",
        "0x152cfc187a0c0695eb946c3a2f0a8c6604f0026d",
    ),
    # USDC/ANTc on implementation 0x1dec404f…cf2e, with the NYSE fee source.
    (
        "base",
        "0x0c31b0a7ef1d7a5a8c0086ad375e0f86429985a49b783eda9ad774854720f85c",
        "0x46a365ffdbd4247d12f77b0b6b8f354131f91055",
    ),
    # WETH/NAMI on the AntiSniper implementation 0x5438f824…9f80.
    (
        "base",
        "0xfcab58664f459b040b8dcd32a6b0d17ace9a8eac37856f5105573f0c0f687942",
        "0x22c96e2873ac34462addf0160e1b69d3373c64ae",
    ),
    # Pool 0xa730c5d0…52f3 on implementation 0x62930c50…964c.
    (
        "robinhood",
        "0x53ec005dd67414750ce6f65192cf71d4310913163cb46b5d503c84b727f575c1",
        "0xa730c5d09dd9926f798530d52e572d7594b952f3",
    ),
]
# Initialized ticks read on each side of the price.
TICKS_PER_SIDE = 5
SWAP_TOPIC = "0xc42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67"
GLOBAL_STATE = "0xe76c01e4"
LIQUIDITY = "0x1a686502"
PLUGIN = "0xef01df4f"
PREV_TICK_GLOBAL = "0x050a4d21"
NEXT_TICK_GLOBAL = "0xd5c35a7e"
TICKS = "0xf30dba93"
IMPLEMENTATION = "0x5c60da1b"
# ERC-1967's beacon slot.
BEACON_SLOT = "0xa3f0ad74e5423aebfd80d3ef4346578335a9a72aeaee59ff6cb3582b35133d50"

DYNAMIC_FEE = "0xfbbf1a562c70d290e080160018965a1e5db682cf55e666eca8f391a4ceef9a00"
FEE_OVERRIDE = "0x4e6a83909802af262770f859c245d2a01fddbd871c0bec861e01a093143bd6"
MEVX = "0x0265d00335a0dde512278a67fe4cbfe91190506046edc3e7f5f678ec695c65"
ANTI_SNIPER = "0x357b3a127c4f79e0ebf0d5870644df9091bce82e8475ae045079b03838a13b"
FARMING = "0xdefe014d06c76a87f6a6efbd410e650d6bcbb85e816546b55f626b436c8a1000"
# (name, slot, byte offset from the low end, width): the Substreams package's module tables.
MODULE_FIELDS = {
    "dynamic_fee": [
        ("dynamic_fee/alpha1", DYNAMIC_FEE, 0, 2),
        ("dynamic_fee/alpha2", DYNAMIC_FEE, 2, 2),
        ("dynamic_fee/base_fee", DYNAMIC_FEE, 16, 2),
    ],
    "fee_override": [
        ("fee_override/floor", FEE_OVERRIDE + "00", 0, 2),
        ("fee_override/cap", FEE_OVERRIDE + "00", 2, 2),
        ("fee_override/premium_zero_for_one", FEE_OVERRIDE + "00", 4, 2),
        ("fee_override/premium_one_for_zero", FEE_OVERRIDE + "00", 6, 2),
        ("fee_override/decay_window", FEE_OVERRIDE + "00", 8, 4),
        ("fee_override/fee_zero_for_one", FEE_OVERRIDE + "00", 12, 2),
        ("fee_override/fee_one_for_zero", FEE_OVERRIDE + "00", 14, 2),
        ("fee_override/expires_at", FEE_OVERRIDE + "00", 16, 5),
        ("fee_override/source_enabled", FEE_OVERRIDE + "00", 21, 1),
        ("fee_override/max_discount_bps", FEE_OVERRIDE + "00", 22, 2),
        ("fee_override/source", FEE_OVERRIDE + "01", 0, 20),
        ("fee_override/segment_fees", FEE_OVERRIDE + "02", 0, 32),
    ],
    "mevx": [
        ("mevx/router", MEVX + "00", 0, 20),
        ("mevx/min_gas_left", MEVX + "04", 0, 32),
        ("mevx/call_gas_budget", MEVX + "05", 0, 32),
    ],
    "farming": [("farming/incentive", FARMING, 0, 20)],
    "anti_sniper": [
        ("anti_sniper/period", ANTI_SNIPER + "00", 20, 4),
        ("anti_sniper/starting_fee", ANTI_SNIPER + "00", 24, 3),
        ("anti_sniper/start_timestamp", ANTI_SNIPER + "01", 0, 8),
    ],
}
# The modules each chain's manifest names in `map_protocol_changes`.
CHAIN_MODULES = {
    "ethereum": ["dynamic_fee", "farming", "fee_override", "mevx"],
    "base": ["dynamic_fee", "farming", "fee_override", "mevx", "anti_sniper"],
    "robinhood": ["dynamic_fee", "farming", "fee_override", "mevx"],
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


def words(data):
    data = data[2:]
    return [int(data[i : i + 64], 16) for i in range(0, len(data), 64)]


def signed(value, bits=256):
    return value - (1 << bits) if value >> (bits - 1) else value


def call(url, to, data, block):
    return words(rpc(url, "eth_call", [{"to": to, "data": data}, hex(block)]))


def address(value):
    return "0x" + f"{value:040x}"


def tick_list(url, pool, block):
    """`TICKS_PER_SIDE` initialized ticks at or below the price and as many above it."""
    ticks = {}
    for start, step in ((PREV_TICK_GLOBAL, 2), (NEXT_TICK_GLOBAL, 3)):
        tick = signed(call(url, pool, start, block)[0])
        for _ in range(TICKS_PER_SIDE):
            # (liquidityTotal, liquidityDelta, prevTick, nextTick, outerFeeGrowth0, outerFeeGrowth1)
            fields = call(url, pool, TICKS + f"{tick % (1 << 256):064x}", block)
            ticks[tick] = signed(fields[1])
            tick = signed(fields[step])
    return ";".join(f"{index}:{net}" for index, net in sorted(ticks.items()))


def module_fields(url, chain, plugin, block):
    fields = []
    words_read = {}
    for module in CHAIN_MODULES[chain]:
        for name, slot, offset, width in MODULE_FIELDS[module]:
            if slot not in words_read:
                value = rpc(url, "eth_getStorageAt", [plugin, slot, hex(block)])
                words_read[slot] = bytes.fromhex(value[2:].rjust(64, "0"))
            word = words_read[slot]
            field = word[32 - offset - width : 32 - offset]
            fields.append(f"{name}={field.hex()}")
    return ";".join(fields)


def record(chain, url, tx, pool):
    receipt = rpc(url, "eth_getTransactionReceipt", [tx])
    block = int(receipt["blockNumber"], 16)
    [swap] = [
        log
        for log in receipt["logs"]
        if log["address"].lower() == pool and log["topics"][0] == SWAP_TOPIC
    ]
    pool_logs = rpc(
        url, "eth_getLogs", [{"address": pool, "fromBlock": hex(block), "toBlock": hex(block)}]
    )
    if {log["transactionHash"] for log in pool_logs} != {tx}:
        sys.exit(f"{tx}: another transaction touches the pool in block {block}")

    amount0, amount1, price_after, liquidity_after, tick_after = words(swap["data"])
    amount0, amount1 = signed(amount0), signed(amount1)
    zero_for_one = amount0 > 0
    amount_in, amount_out = (amount0, -amount1) if zero_for_one else (amount1, -amount0)

    before = block - 1
    price, tick, last_fee, plugin_config = call(url, pool, GLOBAL_STATE, before)[:4]
    [liquidity] = call(url, pool, LIQUIDITY, before)
    plugin = address(call(url, pool, PLUGIN, before)[0])
    beacon = address(int(rpc(url, "eth_getStorageAt", [plugin, BEACON_SLOT, hex(before)]), 16))
    implementation = address(call(url, beacon, IMPLEMENTATION, before)[0])
    timestamp = int(rpc(url, "eth_getBlockByNumber", [hex(block), False])["timestamp"], 16)
    columns = [
        chain,
        tx,
        block,
        timestamp,
        pool,
        last_fee,
        plugin_config,
        plugin,
        implementation,
        str(zero_for_one).lower(),
        amount_in,
        amount_out,
        price,
        signed(tick),
        liquidity,
        price_after,
        signed(tick_after),
        liquidity_after,
        tick_list(url, pool, before),
        module_fields(url, chain, plugin, before),
    ]
    return ",".join(str(column) for column in columns) + "\n"


def main():
    rows = []
    for chain, tx, pool in SWAPS:
        url = os.environ.get(RPC_VARIABLES[chain])
        if not url:
            sys.exit(f"set {RPC_VARIABLES[chain]}")
        rows.append(record(chain, url, tx, pool))
    path = pathlib.Path(__file__).resolve().parent / "live_build_swaps.csv"
    path.write_text("".join(rows))


if __name__ == "__main__":
    main()
