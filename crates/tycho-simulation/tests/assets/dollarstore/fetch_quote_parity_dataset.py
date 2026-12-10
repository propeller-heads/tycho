#!/usr/bin/env python3
"""Record DollarStore pair state and on-chain quotes for the native quote parity test.

For every listed pair, at every case's block, the script reads the store's storage slots straight
from the chain and writes them as the component attributes the `ethereum-dollarstore` package
emits. It then records what `getSwapQuote` returns on chain for both directions at a spread of
amounts: the whole limit (an unbounded input), one unit, the limit, one unit past it and a few
amounts in between. The parity test rebuilds each pair from the attributes and checks the native
quote and limits against those numbers, without RPC access.

The slot derivations here are written from the contract source, independently of the Rust code.

Some cases never happened on mainnet (a paused pool, a stale or off-peg feed, a winding-down spoke).
Those run `getSwapQuote` under a state override: a storage diff on the store, or a feed whose code
is replaced by `MockFeed` (slots 0-4: latestRoundData's words, slot 5: decimals). The same
overrides are applied to the storage the script reads, so state and quotes agree.

Integers are written as decimal strings and attribute values as hex.

It also writes, to the path given as its second argument, the raw storage slots and feed rounds
each case read, with the attributes: the `ethereum-dollarstore` package's tests derive the
attributes from those slots and check they come out the same.

Usage:
    ./fetch_quote_parity_dataset.py <archive-rpc-url> <slots-output> > quote_parity_dataset.json

Requires `cast` (Foundry) on PATH, for keccak only, and an archive RPC with state overrides.
"""

from __future__ import annotations

import json
import subprocess
import sys
import time
import urllib.error
import urllib.request

STORE = "0x825e1e13d804816b8ccda405f1a7b7915461ddc4"
# ERC-7201 namespaces of CoreStorage, RegistryStorage and QueueStorage, and OZ Pausable.
CORE = 0xC72EB56E05CED7E0A40E05CCA6AA6995EE70EA8F0F95A16F21CB4C65AB532D00
REGISTRY = 0xCD62D958BDE512A10A72D01F1689DA2C81A5EE45A5235501C7BC17AA3A0B8C00
QUEUE = 0xFBABD0AA65A6BFF5E4EC944816EB089FF547BF5B8C1C45635A7A10CE2C5CC500
PAUSABLE = 0xCD5ED15C6E187E77E9AEE88184C21F4F2182AB5827CB3B7E07FBEDCD63F03300
IMPLEMENTATION = 0x360894A13BA1A3210667C828492DB98DCA3E2076CC3735A920A3CA505D382BBC
POOL_SLOTS = 38  # RegistryStorage.Pool: 6 fields + uint256[32] __gap
MAX = 2**256 - 1

LATEST_ROUND_DATA = "0xfeaf968c"
DECIMALS = "0x313ce567"
GET_SWAP_QUOTE = "0x42606771"

# MockFeed, compiled with solc 0.8.24 by forge 1.9.0 (`bytecode_hash = "none"`,
# `cbor_metadata = false`), runtime code from `forge inspect MockFeed deployedBytecode`:
#
#     contract MockFeed {
#         uint256 internal s0; uint256 internal s1; uint256 internal s2;
#         uint256 internal s3; uint256 internal s4; uint256 internal s5;
#         function latestRoundData()
#             external view returns (uint256, uint256, uint256, uint256, uint256)
#         {
#             return (s0, s1, s2, s3, s4);
#         }
#         function decimals() external view returns (uint256) {
#             return s5;
#         }
#     }
MOCK_FEED = (
    "0x608060405234801561000f575f80fd5b5060043610610034575f3560e01c8063313ce56714610038578063feaf"
    "968c14610056575b5f80fd5b610040610078565b60405161004d91906100bd565b60405180910390f35b61005e61"
    "0081565b60405161006f9594939291906100d6565b60405180910390f35b5f600554905090565b5f805f805f8054"
    "600154600254600354600454945094509450945094509091929394565b5f819050919050565b6100b7816100a556"
    "5b82525050565b5f6020820190506100d05f8301846100ae565b92915050565b5f60a0820190506100e95f830188"
    "6100ae565b6100f660208301876100ae565b61010360408301866100ae565b61011060608301856100ae565b6101"
    "1d60808301846100ae565b969550505050505056"
)

USDC = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48"
USDG = "0xe343167631d89b6ffc58b88d6b7fb0228795491d"

REVIEWED_IMPLEMENTATION = "0x921b754eed24a38834ee2addc96fdd60f500b2d9"
USDS = "0xdc035d45d973e3ec169d2276ddab16f1e407384f"
PYUSD = "0x6c3ea9036406852006290770bedfcaba0e23a0e8"

RECENT = 26_517_900
# Every hub direction has liquidity here, so pausing the hub or staling the USDC feed shows.
LIQUID = 26_400_200


def keccak(hex_data: str) -> int:
    out = subprocess.run(["cast", "keccak", hex_data], capture_output=True, text=True, check=True)
    return int(out.stdout.strip(), 16)


def word(value: int) -> str:
    return f"{value:064x}"


def address_word(address: str) -> str:
    return address[2:].lower().rjust(64, "0")


def mapping_slot(key_word: str, base: int) -> int:
    """keccak256(abi.encode(key, base)) for a mapping at `base`."""
    return keccak("0x" + key_word + word(base))


class Reverted(RuntimeError):
    """The called contract reverted."""


class Chain:
    def __init__(self, rpc: str, block: int, storage_overrides: dict[int, int], feed_overrides):
        self.rpc = rpc
        self.block = hex(block)
        self.storage_overrides = storage_overrides
        self.feed_overrides = feed_overrides  # feed address -> [six slot values]
        self.cache: dict[int, int] = {}
        self.rounds: dict[str, str] = {}

    def request(self, method: str, params: list):
        body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
        req = urllib.request.Request(
            self.rpc,
            data=body,
            headers={"Content-Type": "application/json", "User-Agent": "curl/8"},
        )
        for attempt in range(5):
            try:
                with urllib.request.urlopen(req, timeout=120) as resp:
                    out = json.load(resp)
                break
            except (ConnectionError, TimeoutError, urllib.error.URLError):
                if attempt == 4:
                    raise
                time.sleep(2**attempt)
        if "error" in out:
            error = out["error"]
            # An EVM revert is an answer of the called contract; anything else (rate limits, a
            # node error) is not and must not be recorded as one. Nodes report a revert as
            # JSON-RPC code 3, except geth, which sends code -32000 with the message "execution
            # reverted", so only a message naming a revert is matched; no structured field
            # separates it from geth's other -32000 errors.
            if error.get("code") == 3 or "revert" in str(error.get("message", "")).lower():
                raise Reverted(f"{method}: {error}")
            raise RuntimeError(f"{method}: {error}")
        return out["result"]

    def slot(self, slot: int) -> int:
        if slot in self.storage_overrides:
            return self.storage_overrides[slot]
        if slot not in self.cache:
            value = self.request("eth_getStorageAt", [STORE, hex(slot), self.block])
            self.cache[slot] = int(value, 16)
        return self.cache[slot]

    def state_override(self) -> dict:
        override: dict = {}
        if self.storage_overrides:
            override[STORE] = {
                "stateDiff": {
                    "0x" + word(s): "0x" + word(v) for s, v in self.storage_overrides.items()
                }
            }
        for feed, values in self.feed_overrides.items():
            override[feed] = {
                "code": MOCK_FEED,
                "stateDiff": {"0x" + word(i): "0x" + word(v) for i, v in enumerate(values)},
            }
        return override

    def call(self, to: str, data: str) -> str | None:
        """The call's return data, or None if the called contract reverts. Any other error of the
        node is raised, so a failed request is never recorded as a contract's answer."""
        try:
            return self.request(
                "eth_call", [{"to": to, "data": data}, self.block, self.state_override()]
            )
        except Reverted:
            return None

    def timestamp(self) -> int:
        return int(self.request("eth_getBlockByNumber", [self.block, False])["timestamp"], 16)


def asset_config(chain: Chain, asset: str) -> dict:
    base = mapping_slot(address_word(asset), REGISTRY + 0)
    s0, s1 = chain.slot(base), chain.slot(base + 1)
    return {
        "pool_id": s0 & 0xFFFF,
        "scaling": (s0 >> 24) & (2**64 - 1),
        "feed": "0x" + f"{(s0 >> 88) & (2**160 - 1):040x}",
        "listed": (s0 >> 248) & 0xFF,
        "deposit_paused": s1 & 0xFF,
    }


def pool_base(index: int) -> int:
    return keccak("0x" + word(REGISTRY + 1)) + POOL_SLOTS * index


def pool_assets(chain: Chain, index: int) -> list[str]:
    array_slot = pool_base(index) + 1
    length = chain.slot(array_slot)
    data = keccak("0x" + word(array_slot))
    return ["0x" + f"{chain.slot(data + i) & (2**160 - 1):040x}" for i in range(length)]


def reserve(chain: Chain, pool: int, asset: str) -> int:
    inner = mapping_slot(word(pool), REGISTRY + 2)
    return chain.slot(mapping_slot(address_word(asset), inner))


def queue(chain: Chain, offer: str, want: str, pool: int) -> tuple[dict, dict]:
    key = keccak("0x" + address_word(offer) + address_word(want) + word(pool))
    base = mapping_slot(word(key), QUEUE + 1)
    head, count, depth = chain.slot(base), chain.slot(base + 2), chain.slot(base + 3)
    positions = {}
    current = head
    while current:
        pos = mapping_slot(word(current), QUEUE + 2)
        positions[current] = {"amount": chain.slot(pos + 3), "next": chain.slot(pos + 5)}
        current = positions[current]["next"]
    return {"head": head, "count": count, "depth": depth}, positions


def feed_round(chain: Chain, feed: str) -> dict | None:
    if int(feed, 16) == 0:
        return None
    rd, dec = chain.call(feed, LATEST_ROUND_DATA), chain.call(feed, DECIMALS)
    if rd is None or dec is None or len(rd) < 2 + 64 * 5:
        return None
    words = [int(rd[2 + 64 * i : 2 + 64 * (i + 1)], 16) for i in range(5)]
    chain.rounds[feed] = rd[2 : 2 + 64 * 5] + dec[2 : 2 + 64]
    return {
        "round_id": words[0],
        "answer": words[1],
        "updated_at": words[3],
        "answered_in_round": words[4],
        "decimals": int(dec, 16),
    }


def quote(chain: Chain, offer: str, want: str, amount: int) -> int:
    data = GET_SWAP_QUOTE + address_word(offer) + address_word(want) + word(amount)
    out = chain.call(STORE, data)
    if out is None:
        raise RuntimeError(f"getSwapQuote reverted at {chain.block}")
    return int(out, 16)


def refused(attrs: dict, i: int) -> bool:
    """Whether the store's own state refuses offering token `i` of a pair: `classifyRoute` (a
    token unlisted, both tokens spokes, the spoke paused, a spoke offered while it winds down)
    or `canInflow`'s storage gates (the offered token's deposits or pool paused). It leaves out
    the feed gates, which depend on time. Tycho's pause model marks a pair `paused` only while
    both of its directions are refused."""
    spoke_paused = attrs.get("spoke_paused", 0)
    pool = attrs[f"t{i}_pool_id"]
    return bool(
        not (attrs["t0_listed"] and attrs["t1_listed"])
        or (attrs["t0_pool_id"] and attrs["t1_pool_id"])
        or spoke_paused
        or (pool and attrs.get("spoke_status") == 1)
        or attrs[f"t{i}_deposit_paused"]
        or (spoke_paused if pool else attrs["hub_paused"])
    )


def pair_entry(chain: Chain, tokens: list[str], configs: dict, globals_: dict) -> dict:
    t = sorted(tokens)
    spoke_pool = max(configs[a]["pool_id"] for a in t)
    attrs: dict[str, int] = dict(globals_)
    for i, a in enumerate(t):
        c = configs[a]
        p = f"t{i}_"
        attrs |= {
            p + "pool_id": c["pool_id"],
            p + "scaling": c["scaling"],
            p + "listed": c["listed"],
            p + "deposit_paused": c["deposit_paused"],
            p + "reserve": reserve(chain, c["pool_id"], a),
            p + "feed": int(c["feed"], 16),
        }
        rnd = feed_round(chain, c["feed"])
        if rnd is not None:
            attrs |= {p + "feed_" + k: v for k, v in rnd.items()}
    if spoke_pool:
        base = pool_base(spoke_pool)
        attrs |= {
            "spoke_paused": (chain.slot(base) >> 8) & 0xFF,
            "spoke_status": (chain.slot(base + 5) >> 160) & 0xFF,
            "spoke_dlrs_reserve": chain.slot(base + 2),
            "spoke_min_dlrs_reserve": chain.slot(base + 3),
        }
    for name, (offer, want) in (("q01", (t[0], t[1])), ("q10", (t[1], t[0]))):
        q, positions = queue(chain, offer, want, spoke_pool)
        attrs |= {f"{name}_{k}": v for k, v in q.items()}
        for pid, pos in positions.items():
            attrs |= {f"pos_{pid}_amount": pos["amount"], f"pos_{pid}_next": pos["next"]}
    if (
        attrs["store_paused"]
        or not attrs["impl_reviewed"]
        or (refused(attrs, 0) and refused(attrs, 1))
    ):
        attrs["paused"] = 1

    quotes = []
    for offer, want in ((t[0], t[1]), (t[1], t[0])):
        unit = configs[offer]["scaling"]
        limit = quote(chain, offer, want, MAX)
        limit_units = limit // configs[want]["scaling"]
        amounts = {unit, unit - 1, (limit_units + 1) * unit, 7 * unit + unit // 2}
        if limit_units:
            amounts |= {
                limit_units * unit,
                (limit_units // 2) * unit,
                limit_units * unit + unit - 1,
            }
        quotes.append({"sell": offer, "buy": want, "amount": str(MAX), "quote": str(limit)})
        quotes += [
            {
                "sell": offer,
                "buy": want,
                "amount": str(a),
                "quote": str(quote(chain, offer, want, a)),
            }
            for a in sorted(amounts)
            if a > 0
        ]
    return {
        "tokens": t,
        "attributes": {k: hex(v) for k, v in sorted(attrs.items())},
        "quotes": quotes,
    }


def record(rpc: str, name: str, block: int, storage_overrides=None, feed_overrides=None) -> dict:
    chain = Chain(rpc, block, storage_overrides or {}, {})
    # A feed override starts from the feed's real round and changes some of its words.
    resolved = {}
    for feed, change in (feed_overrides or {}).items():
        rnd = feed_round(chain, feed)
        values = [rnd["round_id"], rnd["answer"], 0, rnd["updated_at"], rnd["answered_in_round"],
                  rnd["decimals"]]
        resolved[feed] = change(values, chain.timestamp())
    chain.feed_overrides = resolved
    chain.cache.clear()

    store_paused = chain.slot(PAUSABLE) & 0xFF
    reviewed = int(chain.slot(IMPLEMENTATION) == int(REVIEWED_IMPLEMENTATION, 16))
    globals_ = {
        "store_paused": store_paused,
        "hub_paused": (chain.slot(pool_base(0)) >> 8) & 0xFF,
        "peg_tolerance": chain.slot(CORE + 5),
        "max_staleness": chain.slot(CORE + 6),
        "impl_reviewed": reviewed,
    }
    pool_count = chain.slot(REGISTRY + 1)
    hub = pool_assets(chain, 0)
    spokes = []
    for p in range(1, pool_count):
        for a in pool_assets(chain, p):
            c = asset_config(chain, a)
            if c["listed"] and c["pool_id"] == p:
                spokes.append(a)
    configs = {a: asset_config(chain, a) for a in hub + spokes}
    pairs = [[hub[i], hub[j]] for i in range(len(hub)) for j in range(i + 1, len(hub))]
    pairs += [[s, h] for s in spokes for h in hub]
    entries = [pair_entry(chain, pair, configs, globals_) for pair in pairs]
    read = {s: v for s, v in chain.cache.items()} | dict(chain.storage_overrides)
    read[IMPLEMENTATION] = chain.slot(IMPLEMENTATION)
    return {
        "name": name,
        "block": block,
        "timestamp": chain.timestamp(),
        "pairs": entries,
        "slots": {word(s): word(v) for s, v in sorted(read.items())},
        "rounds": dict(sorted(chain.rounds.items())),
    }


def queued(offer: str, want: str, pool: int, amounts: list[int], first_id: int = 1001) -> dict:
    """Storage overrides that put positions `first_id`, `first_id + 1`, ... holding `amounts`
    (units) in the (offer -> want, pool) line, linked in order."""
    key = keccak("0x" + address_word(offer) + address_word(want) + word(pool))
    base = mapping_slot(word(key), QUEUE + 1)
    ids = list(range(first_id, first_id + len(amounts)))
    out = {base: ids[0], base + 1: ids[-1], base + 2: len(ids), base + 3: sum(amounts)}
    for i, (pid, amount) in enumerate(zip(ids, amounts)):
        pos = mapping_slot(word(pid), QUEUE + 2)
        # owner (a placeholder) with poolId in bytes 21-22
        out[pos] = (pool << 168) | 0xA11CE
        out[pos + 1] = int(offer, 16)
        out[pos + 2] = int(want, 16)
        out[pos + 3] = amount
        out[pos + 5] = ids[i + 1] if i + 1 < len(ids) else 0
        out[pos + 6] = ids[i - 1] if i > 0 else 0
    return out


def reserve_slot(pool: int, asset: str) -> int:
    return mapping_slot(address_word(asset), mapping_slot(word(pool), REGISTRY + 2))


def feed_of(rpc: str, block: int, asset: str) -> str:
    return asset_config(Chain(rpc, block, {}, {}), asset)["feed"]


def main() -> None:
    rpc = sys.argv[1]
    hub_pool = pool_base(0)
    spoke_pool = pool_base(1)
    usdc_feed = feed_of(rpc, LIQUID, USDC)
    usdg_feed = feed_of(rpc, RECENT, USDG)

    def stale(values, now):
        values[3] = now - 90_001
        return values

    def off_peg(values, _now):
        values[1] = 99_400_000  # 0.994, outside the 0.5% band
        return values

    cases = [
        # The end of the range test: the USDG -> USDC line holds a position larger than reserves.
        record(rpc, "launch_queue_blocks_reserves", 26_299_700),
        record(rpc, "queued_position_open", 26_300_000),
        record(rpc, "pyusd_listed", 26_310_000),
        record(rpc, "early_november", 26_350_000),
        record(rpc, "after_queue_fills", LIQUID),
        record(rpc, "usds_deposit_paused", 26_451_930),
        record(rpc, "recent", RECENT),
        record(rpc, "store_paused", RECENT, {PAUSABLE: 1}),
        record(rpc, "hub_pool_paused", LIQUID, {hub_pool: 1 << 8}),
        record(rpc, "spoke_pool_paused", RECENT, {spoke_pool: (1 << 8) | 1}),
        record(rpc, "spoke_winding_down", RECENT, {spoke_pool + 5: 1 << 160}),
        record(rpc, "usdc_feed_stale", LIQUID, feed_overrides={usdc_feed: stale}),
        record(rpc, "usdc_feed_off_peg", LIQUID, feed_overrides={usdc_feed: off_peg}),
        record(rpc, "usdg_feed_off_peg", RECENT, feed_overrides={usdg_feed: off_peg}),
        # The USDS -> USDC line holds positions ahead of a swapper; reserves pay them first.
        record(
            rpc,
            "two_positions_settle",
            LIQUID,
            queued(USDS, USDC, 0, [100_000 * 10**6, 200_000 * 10**6]),
        ),
        record(rpc, "second_position_blocks", LIQUID, queued(USDS, USDC, 0, [10**12, 2 * 10**12])),
        record(rpc, "nine_positions_block", LIQUID, queued(USDS, USDC, 0, [1_000 * 10**6] * 9)),
        # The PYUSD spoke (pool 2) never held liquidity on mainnet: fund its PYUSD reserve and its
        # DLRS reserve with amounts no other pool holds, so a slot read from the wrong pool shows.
        record(
            rpc,
            "pyusd_funded",
            RECENT,
            {reserve_slot(2, PYUSD): 500_000 * 10**6, pool_base(2) + 2: 300_000 * 10**6},
        ),
    ]
    slots = [
        {k: case.pop(k) for k in ("name", "block", "slots", "rounds")}
        | {"pairs": [{"tokens": p["tokens"], "attributes": p["attributes"]} for p in case["pairs"]]}
        for case in cases
    ]
    with open(sys.argv[2], "w") as out:
        json.dump({"store": STORE, "cases": slots}, out, indent=1)
        out.write("\n")
    for case, raw in zip(cases, slots):
        case["name"], case["block"] = raw["name"], raw["block"]
    json.dump({"store": STORE, "cases": cases}, sys.stdout, indent=1)
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
