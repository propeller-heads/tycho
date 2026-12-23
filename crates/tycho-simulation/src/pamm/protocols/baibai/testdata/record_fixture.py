#!/usr/bin/env python3
"""Record a BaiBai v2.2 fixture for the simulator's parity tests.

Everything is read at one Base block through the same getters the feed polls:
- Entrypoint (`BaibaiRouterV2`) EIP-1967 implementation, `factory()`, `quoteToken()`,
  `routedBases()`, and `vaultsFor(base)`
- `PropVaultFactory`'s `ROUTER()`, `QUOTE_TOKEN()`, `DEFAULT_PRICER()`, `isFactoryVault(vault)`,
  and `isApprovedVault(vault)`
- Each vault's `getPairState(base)`, `callerSurchargePips(taker, base)`, and `maxIn`

Each case records `Entrypoint.quoteFor(base, tokenIn, amountIn, taker)` across both directions
and sizes spanning dust, inside the kink, across the kink, exact `maxIn`, `maxIn + 1`, and
over-limit inputs. For live single-vault pairs, `quote_at_cases` also records
`PropVault.quoteAt(base, tokenIn, amountIn, taker, blockNumber, tip)` across the age cliff
(`eff_cliff - 1`, `eff_cliff`, `eff_cliff + 3`, `max_age_blocks`, `max_age_blocks + 1`) and
priority tip schedule. A failed quote is recorded as zero output.

Usage:
    BASE_RPC_URL=... ./record_fixture.py [block] > live_<block>.json

Requires `cast` (Foundry) on PATH. The RPC URL reaches `cast` through its environment.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import time

ENTRYPOINT = "0x98c1D9E102Eb2806D902b13186BDc7892aC4fFBa"
FACTORY = "0x2363121350056E9E278E457a543CA3BE65FfDa0C"
QUOTE = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"
# tycho-execution's Base TychoRouter: the caller whose surcharge `quoteFor` charges.
BASE_ROUTER = "0xd374c00614f95492D816b5957E3797ce3f0c445C"
IMPLEMENTATION_SLOT = (
    "0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc"
)
PAIRS_MAPPING_SLOT = "4"
PAIR_STATE_SIG = (
    "getPairState(address)"
    "(((address,uint160,uint8,uint32,uint32,uint96,uint16,uint16,uint16,"
    "address,uint8,uint32,address,uint256,uint8,uint8,bool,bool,uint16,"
    "uint16,uint16,uint16,uint16,uint16,bool,uint40,address,uint16),"
    "(int128,uint128,uint128,uint128,uint64,uint40),"
    "(int128,uint128,uint128,uint128,uint64,uint40),"
    "uint256,int256,uint256,uint256,bool,bytes))"
)

RPC_URL = os.environ.get("BASE_RPC_URL")
if not RPC_URL:
    sys.exit("BASE_RPC_URL is not set: point it at a Base JSON-RPC node")
ENV = {**os.environ, "ETH_RPC_URL": RPC_URL}


def cast(*args: str) -> str:
    last_err = ""
    for attempt in range(8):
        result = subprocess.run(
            ["cast", *args], env=ENV, capture_output=True, text=True
        )
        if result.returncode == 0:
            return result.stdout.strip()
        last_err = result.stderr.strip().replace(RPC_URL, "<rpc url>")
        if "revert" in last_err.lower() or "execution reverted" in last_err.lower():
            raise RuntimeError(last_err)
        time.sleep(1.5 * (attempt + 1))
    raise RuntimeError(last_err)


def call_raw(block: int, *args: str) -> str:
    return cast("call", "--block", str(block), *args)


def call_ints(block: int, *args: str) -> list[int]:
    out = call_raw(block, *args)
    return [int(line.split()[0], 0) for line in out.splitlines()]


def call_addresses(block: int, target: str, sig: str, *args: str) -> list[str]:
    out = call_raw(block, target, sig, *args).strip()
    if out == "[]":
        return []
    inner = out.strip("[]").strip()
    if not inner:
        return []
    return [a.strip() for a in inner.split(",")]


def call_bool(block: int, target: str, sig: str, *args: str) -> bool:
    return call_raw(block, target, sig, *args).strip().lower() == "true"


def decode_float16(f: int) -> int:
    if f == 0:
        return 0
    return ((f & 0x1FF) | 0x200) << (f >> 9)


def parse_pair_state(block: int, vault: str, base: str) -> dict:
    # Call raw ABI return (no return signature) and decode directly from hex words.
    raw_hex = call_raw(block, vault, "getPairState(address)", base)[2:]
    data = bytes.fromhex(raw_hex)

    def word_at(byte_off: int) -> int:
        return int.from_bytes(data[byte_off : byte_off + 32], "big")

    def addr_at(byte_off: int) -> str:
        return "0x" + data[byte_off + 12 : byte_off + 32].hex()

    def i256_at(byte_off: int) -> int:
        v = word_at(byte_off)
        return v - (1 << 256) if v >= (1 << 255) else v

    # PairStateView is dynamic (contains `bytes quoteData`), so word 0 is the offset to the tuple.
    base_off = word_at(0)
    # PairConfig: 28 static fields (words 0..27)
    cfg = {
        "quote_store": addr_at(base_off + 0 * 32),
        "ref_sqrt_x96": str(word_at(base_off + 1 * 32)),
        "ref_epoch": word_at(base_off + 2 * 32),
        "band_ppm": word_at(base_off + 3 * 32),
        "offset_step_ppb": word_at(base_off + 4 * 32),
        "lot": str(word_at(base_off + 5 * 32)),
        "age_step_pips": word_at(base_off + 6 * 32),
        "age_slope_pips_per_block": word_at(base_off + 7 * 32),
        "protocol_fee_pips": word_at(base_off + 8 * 32),
        "oracle": addr_at(base_off + 9 * 32),
        "oracle_kind": word_at(base_off + 10 * 32),
        "oracle_max_age": word_at(base_off + 11 * 32),
        "b20_registry": addr_at(base_off + 12 * 32),
        "cached_multiplier": str(word_at(base_off + 13 * 32)),
        "base_decimals": word_at(base_off + 14 * 32),
        "quote_decimals": word_at(base_off + 15 * 32),
        "listed": word_at(base_off + 16 * 32) != 0,
        "paused": word_at(base_off + 17 * 32) != 0,
        "min_cliff_blocks": word_at(base_off + 18 * 32),
        "max_age_blocks": word_at(base_off + 19 * 32),
        "priority_tip_floor_mwei": word_at(base_off + 20 * 32),
        "priority_pips_per_mwei": word_at(base_off + 21 * 32),
        "priority_cap_pips": word_at(base_off + 22 * 32),
        "pending_protocol_fee_pips": word_at(base_off + 23 * 32),
        "has_pending_protocol_fee": word_at(base_off + 24 * 32) != 0,
        "last_ref_update_ts": word_at(base_off + 25 * 32),
        "pricer": addr_at(base_off + 26 * 32),
        "pricer_version": word_at(base_off + 27 * 32),
    }

    def token_state(start_word: int) -> dict:
        off = base_off + start_word * 32
        return {
            "cum_atoms": str(i256_at(off + 0 * 32)),
            "protocol_fees_owed": str(word_at(off + 1 * 32)),
            "bucket_avail": str(word_at(off + 2 * 32)),
            "bucket_cap": str(word_at(off + 3 * 32)),
            "refill_rate_per_sec": word_at(off + 4 * 32),
            "last_refill_ts": word_at(off + 5 * 32),
        }

    # baseState: words 28..33, quoteState: words 34..39
    base_state = token_state(28)
    quote_state = token_state(34)
    word = word_at(base_off + 40 * 32)
    net_atoms = i256_at(base_off + 41 * 32)
    free_base = word_at(base_off + 42 * 32)
    free_quote = word_at(base_off + 43 * 32)
    b20_paused = word_at(base_off + 44 * 32) != 0
    qd_rel_off = word_at(base_off + 45 * 32)
    qd_off = base_off + qd_rel_off
    qd_len = word_at(qd_off)
    qd_bytes = data[qd_off + 32 : qd_off + 32 + qd_len]

    return {
        "config": cfg,
        "base_state": base_state,
        "quote_state": quote_state,
        "word": f"0x{word:064x}",
        "net_atoms": str(net_atoms),
        "free_base_balance": str(free_base),
        "free_quote_balance": str(free_quote),
        "b20_paused": b20_paused,
        "quote_data": "0x" + qd_bytes.hex(),
    }


def try_max_in(block: int, vault: str, base: str, token_in: str, taker: str) -> int:
    try:
        return call_ints(
            block,
            vault,
            "maxIn(address,address,address)(uint256)",
            base,
            token_in,
            taker,
        )[0]
    except RuntimeError:
        return 0


def try_quote_at(
    block: int,
    vault: str,
    base: str,
    token_in: str,
    amount_in: int,
    taker: str,
    eval_block: int,
    tip_wei: int,
) -> tuple[int, int]:
    try:
        out, fee = call_ints(
            block,
            vault,
            "quoteAt(address,address,uint256,address,uint256,uint256)(uint256,uint256)",
            base,
            token_in,
            str(amount_in),
            taker,
            str(eval_block),
            str(tip_wei),
        )
        return out, fee
    except RuntimeError:
        return 0, 0


def sweep_amounts(
    decimals: int, sell_base: bool, max_in: int, kink: int
) -> list[int]:
    if sell_base:
        base_grid = [
            1,
            10 ** max(decimals - 6, 0),
            10 ** max(decimals - 4, 0),
            10 ** max(decimals - 2, 0),
            10 ** max(decimals - 1, 0),
            10**decimals,
            5 * 10**decimals,
            20 * 10**decimals,
            100 * 10**decimals,
        ]
        if kink > 0:
            base_grid.extend([kink // 2, max(kink - 1, 1), kink, kink + 1, kink * 2])
    else:
        base_grid = [
            1,
            10,
            10**3,
            10**5,
            10**6,
            10**8,
            10**9,
            5 * 10**9,
            10**10,
            2 * 10**10,
            5 * 10**10,
        ]
    if max_in > 0:
        base_grid.extend(
            [
                max(max_in // 4, 1),
                max(max_in // 2, 1),
                max(max_in * 3 // 4, 1),
                max(max_in - 1, 1),
                max_in,
                max_in + 1,
                max_in * 2,
            ]
        )
    return sorted({a for a in base_grid if a > 0})


def main() -> None:
    block = int(sys.argv[1]) if len(sys.argv) > 1 else int(cast("block-number")) - 5
    timestamp = int(cast("block", str(block), "-f", "timestamp"))
    impl_word = cast("storage", "--block", str(block), ENTRYPOINT, IMPLEMENTATION_SLOT)
    impl_addr = "0x" + impl_word[-40:]
    factory_addr = call_raw(block, ENTRYPOINT, "factory()(address)")
    quote_addr = call_raw(block, ENTRYPOINT, "quoteToken()(address)")
    default_pricer = call_raw(block, FACTORY, "DEFAULT_PRICER()(address)")
    bases = call_addresses(block, ENTRYPOINT, "routedBases()(address[])")

    fixture = {
        "block": block,
        "timestamp": timestamp,
        "taker": BASE_ROUTER,
        "entrypoint": ENTRYPOINT,
        "entrypoint_implementation": impl_addr,
        "factory": factory_addr,
        "default_pricer": default_pricer,
        "quote": quote_addr,
        "pairs": [],
    }

    for base in bases:
        symbol = call_raw(block, base, "symbol()(string)").strip('"')
        decimals = call_ints(block, base, "decimals()(uint8)")[0]
        vaults = call_addresses(block, ENTRYPOINT, "vaultsFor(address)(address[])", base)
        vault_entries = []
        best_max_sell = 0
        best_max_buy = 0
        best_kink = 0
        for vault in vaults:
            is_factory = call_bool(block, FACTORY, "isFactoryVault(address)(bool)", vault)
            is_approved = call_bool(block, FACTORY, "isApprovedVault(address)(bool)", vault)
            pair_slot = cast("index", "address", base, PAIRS_MAPPING_SLOT)
            pair_word = int(cast("storage", "--block", str(block), vault, pair_slot), 16)
            pair_status = (pair_word >> 168) & 0xFF
            surcharge = call_ints(
                block,
                vault,
                "callerSurchargePips(address,address)(uint32)",
                BASE_ROUTER,
                base,
            )[0]
            pair_state = parse_pair_state(block, vault, base)
            max_sell = try_max_in(block, vault, base, base, BASE_ROUTER)
            max_buy = try_max_in(block, vault, base, QUOTE, BASE_ROUTER)
            best_max_sell = max(best_max_sell, max_sell)
            best_max_buy = max(best_max_buy, max_buy)
            word_int = int(pair_state["word"], 16)
            kink = decode_float16((word_int >> 128) & 0xFFFF)
            best_kink = max(best_kink, kink)
            vault_entries.append(
                {
                    "vault": vault,
                    "is_factory_vault": is_factory,
                    "is_approved_vault": is_approved,
                    "pair_status": pair_status,
                    "caller_surcharge_pips": surcharge,
                    "max_in_sell": str(max_sell),
                    "max_in_buy": str(max_buy),
                    "state": pair_state,
                }
            )

        cases = []
        for sell_base in (True, False):
            token_in = base if sell_base else QUOTE
            max_in = best_max_sell if sell_base else best_max_buy
            for amount in sweep_amounts(decimals, sell_base, max_in, best_kink):
                out, charged = call_ints(
                    block,
                    ENTRYPOINT,
                    "quoteFor(address,address,uint256,address)(uint256,uint256)",
                    base,
                    token_in,
                    str(amount),
                    BASE_ROUTER,
                )
                cases.append(
                    {
                        "sell_base": sell_base,
                        "amount_in": str(amount),
                        "amount_out": str(out),
                        "fee": str(charged),
                    }
                )

        quote_at_cases = []
        if len(vault_entries) == 1 and (best_max_sell > 0 or best_max_buy > 0):
            ve = vault_entries[0]
            vault = ve["vault"]
            cfg = ve["state"]["config"]
            word_int = int(ve["state"]["word"], 16)
            block_stamp = (word_int >> 224) & 0xFFFFFFFF
            word_cliff = (word_int >> 112) & 0xFFFF
            eff_cliff = max(word_cliff, cfg["min_cliff_blocks"])
            max_age = cfg["max_age_blocks"]
            floor_wei = cfg["priority_tip_floor_mwei"] * 1_000_000

            eval_points = [
                (block_stamp + eff_cliff - 1, 0),
                (block_stamp + eff_cliff, 0),
                (block_stamp + min(eff_cliff + 3, max_age), 0),
                (block_stamp + max_age, 0),
                (block_stamp + max_age + 1, 0),
                (block, floor_wei),
                (block, floor_wei + 5_500_000),
                (block, floor_wei + 100_000_000),
            ]
            # Deduplicate while preserving order
            seen = set()
            unique_points = []
            for pt in eval_points:
                if pt not in seen and pt[0] >= block_stamp:
                    seen.add(pt)
                    unique_points.append(pt)

            for sell_base, amt in (
                (True, min(10**decimals, best_max_sell) if best_max_sell > 0 else 0),
                (False, min(10**9, best_max_buy) if best_max_buy > 0 else 0),
            ):
                if amt == 0:
                    continue
                token_in = base if sell_base else QUOTE
                for eval_block, tip_wei in unique_points:
                    out, charged = try_quote_at(
                        block, vault, base, token_in, amt, BASE_ROUTER, eval_block, tip_wei
                    )
                    quote_at_cases.append(
                        {
                            "sell_base": sell_base,
                            "amount_in": str(amt),
                            "block_number": eval_block,
                            "tip_wei": str(tip_wei),
                            "amount_out": str(out),
                            "fee": str(charged),
                        }
                    )

        fixture["pairs"].append(
            {
                "base": base,
                "symbol": symbol,
                "decimals": decimals,
                "vaults": vault_entries,
                "cases": cases,
                "quote_at_cases": quote_at_cases,
            }
        )

    json.dump(fixture, sys.stdout, indent=1)
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
