"""Records `fee_override_vectors.csv`: the fee a deployed Nami plugin charges for 600
pseudo-random fee configurations, so `fee_matches_the_contract` in `fee_override.rs` compares the
port with the contract's `_swapFee`.

Each row is one `eth_call` of `beforeSwap` on Robinhood plugin
`0xb0918bddea10fcc127bbe816725b2be536cebb8a`, sent from its pool at block `BLOCK`, with:

- the plugin's dynamic fee configuration overridden to a flat base fee (both sigmoid heights
  zero), so the dynamic fee module returns the row's base fee;
- the three words of its fee override module overridden to the row's configuration, its fee
  source set to Robinhood's NYSE or gold source, or disabled;
- the block's timestamp overridden to the row's.

The fee is the `overrideFee` `beforeSwap` returns, or `revert` when the call reverts.

Columns: base, floor, cap, premium_zero_for_one, premium_one_for_zero, decay_window,
fee_zero_for_one, fee_one_for_zero, expires_at, source (0 none, 1 NYSE, 2 gold), max_discount_bps,
segment_fees (the module's third word), zero_for_one, timestamp, fee.

The node must serve `eth_call` with state and block overrides at a past block. Usage, from this
directory:

    ROBINHOOD_RPC_URL=<rpc url> python3 -I record_fee_vectors.py

The RPC URL is read from the environment, not the command line, since it usually carries a key.
"""

import json
import os
import pathlib
import random
import sys
import urllib.request

# Seconds an RPC call may take before the recording fails.
HTTP_TIMEOUT = 120
# Calls per JSON-RPC batch.
BATCH = 100
ROWS = 600
SEED = 1831
BLOCK = 143_915_000
PLUGIN = "0xb0918bddea10fcc127bbe816725b2be536cebb8a"
POOL = "0xd8b0966a7d4b62c96f841a5cf4db2130dba4d16a"
SOURCES = {
    1: "0x622b1971f9792a2d410b14b8108d5481c1d2c362",
    2: "0x55b8ca9b7b6679458c84ee32e7f0741130a28040",
}
# `DynamicFeeStorage.NAMESPACE`: alpha1 and alpha2 in the low four bytes, the base fee at byte 16.
DYNAMIC_FEE_SLOT = "0xfbbf1a562c70d290e080160018965a1e5db682cf55e666eca8f391a4ceef9a00"
# `FeeOverrideStorage.NAMESPACE` and the two words after it.
CONFIG_SLOT = "0x4e6a83909802af262770f859c245d2a01fddbd871c0bec861e01a093143bd600"
SOURCE_SLOT = "0x4e6a83909802af262770f859c245d2a01fddbd871c0bec861e01a093143bd601"
SEGMENT_FEES_SLOT = "0x4e6a83909802af262770f859c245d2a01fddbd871c0bec861e01a093143bd602"
BEFORE_SWAP = "0x029c1cb7"
MIN_SQRT_PRICE_LIMIT = 4295128740
MAX_SQRT_PRICE_LIMIT = 1461446703485210103287273052203988822378723970341
# 1 January 2027 and 1 December 2030: the overrides expire inside the sources' range.
FIRST_EXPIRY = 1_798_761_600
LAST_EXPIRY = 1_922_313_600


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
    return replies


def word(value):
    return "0x" + f"{value:064x}"


def pack(fields):
    """Packs `(value, byte offset from the low end)` pairs into one storage word."""
    packed = 0
    for value, offset in fields:
        packed |= value << (8 * offset)
    return packed


def maybe(rng, upper, zero_share=0.3):
    return 0 if rng.random() < zero_share else rng.randint(1, upper)


def random_row(rng):
    expires_at = rng.randint(FIRST_EXPIRY, LAST_EXPIRY)
    decay_window = maybe(rng, 100_000)
    # Mostly around the override's expiry and decay, where the fee moves.
    timestamp = expires_at + rng.randint(-20_000, decay_window + 20_000)
    max_discount_bps = maybe(rng, 3_000)
    if rng.random() < 0.05:
        # Above 100%: the contract reverts whenever an override is set.
        max_discount_bps = rng.randint(10_001, 65_535)
    return {
        "base": rng.randint(0, 50_000),
        "floor": maybe(rng, 3_000),
        "cap": maybe(rng, 65_535, zero_share=0.25),
        "premium_zero_for_one": maybe(rng, 5_000),
        "premium_one_for_zero": maybe(rng, 5_000),
        "decay_window": decay_window,
        "fee_zero_for_one": maybe(rng, 65_535),
        "fee_one_for_zero": maybe(rng, 65_535),
        "expires_at": expires_at,
        "source": rng.randint(0, 2),
        "max_discount_bps": max_discount_bps,
        "segment_fees": pack((maybe(rng, 60_000), 2 * i) for i in range(16)),
        "zero_for_one": rng.randint(0, 1),
        "timestamp": timestamp,
    }


def overrides(row, dynamic_fee_word):
    # Keep the configuration's other fields; zero both alphas and set the base fee.
    flat = dynamic_fee_word & ~0xFFFF_FFFF & ~(0xFFFF << 128) | (row["base"] << 128)
    config = pack(
        [
            (row["floor"], 0),
            (row["cap"], 2),
            (row["premium_zero_for_one"], 4),
            (row["premium_one_for_zero"], 6),
            (row["decay_window"], 8),
            (row["fee_zero_for_one"], 12),
            (row["fee_one_for_zero"], 14),
            (row["expires_at"], 16),
            (int(row["source"] != 0), 21),
            (row["max_discount_bps"], 22),
        ]
    )
    source = int(SOURCES.get(row["source"], "0x0"), 16)
    return {
        PLUGIN: {
            "stateDiff": {
                DYNAMIC_FEE_SLOT: word(flat),
                CONFIG_SLOT: word(config),
                SOURCE_SLOT: word(source),
                SEGMENT_FEES_SLOT: word(row["segment_fees"]),
            }
        }
    }


def before_swap(zero_for_one):
    pool = int(POOL, 16)
    limit = MIN_SQRT_PRICE_LIMIT if zero_for_one else MAX_SQRT_PRICE_LIMIT
    # sender, recipient, zeroToOne, amountRequired, limitSqrtPrice, withPaymentInAdvance, data
    arguments = [pool, pool, zero_for_one, 1_000, limit, 0, 0xE0, 0]
    return BEFORE_SWAP + "".join(f"{argument:064x}" for argument in arguments)


def fee_of(reply):
    if "error" in reply:
        if "revert" not in reply["error"].get("message", ""):
            sys.exit(f"call {reply['id']} failed: {reply['error']}")
        return "revert"
    # (bytes4 selector, uint24 overrideFee, uint24 pluginFee)
    return str(int(reply["result"][2 + 64 : 2 + 128], 16))


def main():
    url = os.environ.get("ROBINHOOD_RPC_URL")
    if not url:
        sys.exit("set ROBINHOOD_RPC_URL")
    block = hex(BLOCK)
    [reply] = rpc_batch(url, [("eth_getStorageAt", [PLUGIN, DYNAMIC_FEE_SLOT, block])])
    dynamic_fee_word = int(reply["result"], 16)

    rng = random.Random(SEED)
    rows = [random_row(rng) for _ in range(ROWS)]
    lines = []
    for first in range(0, ROWS, BATCH):
        chunk = rows[first : first + BATCH]
        calls = [
            (
                "eth_call",
                [
                    {"from": POOL, "to": PLUGIN, "data": before_swap(row["zero_for_one"])},
                    block,
                    overrides(row, dynamic_fee_word),
                    {"time": hex(row["timestamp"])},
                ],
            )
            for row in chunk
        ]
        for row, reply in zip(chunk, rpc_batch(url, calls)):
            columns = [
                row["base"],
                row["floor"],
                row["cap"],
                row["premium_zero_for_one"],
                row["premium_one_for_zero"],
                row["decay_window"],
                row["fee_zero_for_one"],
                row["fee_one_for_zero"],
                row["expires_at"],
                row["source"],
                row["max_discount_bps"],
                word(row["segment_fees"]),
                row["zero_for_one"],
                row["timestamp"],
                fee_of(reply),
            ]
            lines.append(",".join(str(column) for column in columns) + "\n")

    here = pathlib.Path(__file__).resolve().parent
    (here / "fee_override_vectors.csv").write_text("".join(lines))


if __name__ == "__main__":
    main()
