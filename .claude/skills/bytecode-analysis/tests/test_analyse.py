"""Tests of scripts/analyse.py on the bytecode under tests/fixtures.

The tests that decompile need Docker and the image `gigahorse/build_image.sh` builds; they are
skipped when the image is absent. Each fixture is the runtime bytecode of one deployed contract
(`<name>.hex`) with the branch edges that real transactions and synthetic calls executed in it
(`<name>.executed.json`: per entry key the list of `[pc, edge]`; `chain` and `address` say where
the code is deployed). The edges were recorded by stepping an EVM through each call, so they do
not depend on the decompiler or on the analysis. `jump_to_fallback.hex` has no recorded executions.

Run from the skill directory: python3 -I -m unittest discover -s tests -t tests -p 'test_analyse*.py'
"""

import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SKILL = Path(__file__).resolve().parents[1]
FIXTURES = SKILL / "tests" / "fixtures"
sys.path.insert(0, str(SKILL / "scripts"))
import analyse  # noqa: E402

# The swap function of the psm3 fixture, swapExactIn(address,address,uint256,uint256,address,uint256).
SWAP_EXACT_IN = "0x1a019e37"
# setPocket(address) of the same contract.
SET_POCKET = "0x03fa0d0b"
# lock() of the Ekubo V3 core.
LOCK = "0xf83d08ba"


def image_exists() -> bool:
    try:
        return subprocess.run(["docker", "image", "inspect", analyse.IMAGE], capture_output=True).returncode == 0
    except FileNotFoundError:
        return False


needs_image = unittest.skipUnless(
    image_exists(), f"needs Docker and the image {analyse.IMAGE}; build it with gigahorse/build_image.sh")


def executed(name: str) -> dict:
    return json.loads((FIXTURES / f"{name}.executed.json").read_text())


def analysis_of(code: str, keys: tuple[str, ...]) -> analyse.Analysis:
    """The analysis of bytecode under the given entry keys."""
    return analyse.analyse("ethereum", "0x" + "11" * 20, 1, analyse.parse_hex(code), keys)


def outputs(name: str, keys: tuple[str, ...]) -> tuple[dict, str]:
    """The list and the decompiled code of a fixture under the given entry keys."""
    analysis = analysis_of((FIXTURES / f"{name}.hex").read_text(), keys)
    return analysis.result, analysis.tac


def analysed(name: str, keys: tuple[str, ...]) -> dict:
    return outputs(name, keys)[0]


def guards_with_reason(listed: dict, key: str) -> dict[str, list[int]]:
    """The pcs of the guards that are feasible under `key`, by revert string."""
    found: dict[str, list[int]] = {}
    for branch in listed["branches"]:
        if "reason" in branch and key in branch["feasible"]:
            found.setdefault(branch["reason"], []).append(branch["pc"])
    return found


@needs_image
class ExecutedEdgesAreFeasible(unittest.TestCase):
    """An edge a real execution took under an entry key has to be in that key's feasible set."""

    def check(self, name: str):
        recorded = executed(name)
        listed = analysed(name, tuple(recorded["executed"]))
        self.assertEqual(listed["contract"]["partial"], [])
        feasible = {int(branch["pc"], 16): branch["feasible"] for branch in listed["branches"]}
        missing = [(key, pc, edge) for key, edges in recorded["executed"].items() for pc, edge in edges
                   if edge not in feasible.get(pc, {}).get(key, [])]
        self.assertEqual(missing, [])

    def test_psm3(self):
        self.check("psm3")

    def test_univ2(self):
        self.check("univ2")

    def test_balv3vault(self):
        self.check("balv3vault")

    def test_ekubo_v3_core(self):
        self.check("ekubo_v3_core")


class CodeInMetadata(unittest.TestCase):
    def test_a_statement_behind_the_code_is_refused(self):
        result = {"branches": [{"pc": "0x10"}], "calls": [], "env": [{"pc": "0x21"}],
                  "reads": [{"sites": [{"pc": "0x20"}]}]}
        with self.assertRaisesRegex(analyse.Unusable, "metadata, at pc 0x20, 0x21"):
            analyse.refuse_code_in_metadata(result, 0x20)
        analyse.refuse_code_in_metadata(result, 0x22)


@needs_image
class WritesOfComputedSlots(unittest.TestCase):
    """The pool of Aerodrome Slipstreams (CLPool.sol) keeps `Oracle.Observation[65535] observations` from slot 20 on.
    `swap` and `increaseObservationCardinalityNext` write elements of it, and `burn` writes the position whose slot
    `positions.get` returns."""

    SWAP = "0x128acb08"
    OBSERVE = "0x883bdbfd"
    INITIALIZE = "0x2071d884"
    INCREASE_CARDINALITY_NEXT = "0x32148f67"

    def reads(self) -> dict[str, dict]:
        return {read["id"]: read for read in analysed("slipstreams_pool", (self.SWAP,))["reads"]}

    def test_an_element_of_a_large_fixed_array_is_named(self):
        # The timestamp of an observation is in its lowest four bytes.
        writers = {w["selector"] for w in self.reads()["read:array(0x14, 65535)[0:3]"]["writers"]}
        self.assertLessEqual({self.SWAP, self.INCREASE_CARDINALITY_NEXT}, writers)

    def test_writes_of_elements_and_positions_do_not_count_for_other_slots(self):
        # `factory`, `token0` and `token1` are set by `initialize` only; `token0` and `token1` are in slots 1 and 2.
        for slot in ("read:slot(0x0)[0:19]", "read:slot(0x1)[0:19]", "read:slot(0x2)[0:19]"):
            self.assertEqual(self.reads()[slot]["writers"], [{"selector": self.INITIALIZE}])

    def test_the_first_element_under_a_constant_index(self):
        # `observe` reads `self[0]` (Oracle.getSurroundingObservations) and `initialize` writes it. `swap` writes
        # `self[indexUpdated]`, which can be element 0 too. `collect` writes no observation.
        listed = analysed("slipstreams_pool", (self.OBSERVE,))
        [read] = [read for read in listed["reads"] if read["id"] == "read:slot(0x14)[0:31]"]
        writers = {w["selector"] for w in read["writers"]}
        self.assertLessEqual({self.SWAP, self.INITIALIZE}, writers)
        self.assertNotIn("0x4f1eb3d8", writers)
        self.assertEqual(listed["contract"]["diagnostics"], [])

    def test_variables_read_from_a_partly_replaced_word(self):
        # `Tick.cross` changes `tickCumulativeOutside` (int56), `secondsPerLiquidityOutsideX128` (uint160) and
        # `secondsOutside` (uint32), which share the slot 5 behind the start of `Tick.Info`, in one write. The bool
        # behind them is only kept.
        self.assertEqual({name for name in self.reads() if name.startswith("read:mapping(0x11)+5")},
                         {"read:mapping(0x11)+5[0:6]", "read:mapping(0x11)+5[7:26]", "read:mapping(0x11)+5[27:30]"})


class Overlap(unittest.TestCase):
    """Constructs that can and cannot be the same storage."""

    def check(self, expected: bool, *pairs: tuple[str, str], keys: frozenset[int] = frozenset()):
        for one, other in pairs:
            with self.subTest(one=one, other=other):
                self.assertEqual(analyse.overlap(one, other, keys), expected)
                self.assertEqual(analyse.overlap(other, one, keys), expected)

    def test_a_fixed_array_and_its_elements(self):
        self.check(True, ("array(0x5, 9)[0:31]", "slot(0x5)[0:3]"), ("array(0x5, 9)[0:31]", "slot(0xd)[0:31]"),
                   ("array(mapping(0x18)+1, 5)[0:31]", "mapping(0x18)+5[0:31]"),
                   ("mapping(array(0x5, 9))[0:31]", "mapping(0x6)[0:31]"),
                   ("transient.array(0x5, 9)[0:31]", "transient.slot(0x6)[0:31]"))
        self.check(False, ("array(0x5, 9)[0:31]", "slot(0x4)[0:31]"), ("array(0x5, 9)[0:31]", "slot(0xe)[0:31]"),
                   ("array(0x5, 9)[4:31]", "slot(0x6)[0:3]"), ("array(mapping(0x18), 5)[0:31]", "mapping(0x18)+5[0:31]"),
                   ("mapping(array(0x5, 9))[0:31]", "mapping(0xe)[0:31]"),
                   ("transient.array(0x5, 9)[0:31]", "slot(0x6)[0:31]"))

    def test_a_dynamic_array_and_an_element_whose_slot_the_compiler_calculated(self):
        # `cast keccak $(cast to-uint256 2)` ends in 5ace: element 3 of the array at slot 2 is 3 behind it.
        element = "slot(0x405787fa12a823e0f2b7631cc41b3ba8828b3321ca811111fa75cd3aa3bb5ad1)[0:31]"
        self.check(True, ("array(0x2)[0:31]", element))
        self.check(False, ("array(0x3)[0:31]", element), ("mapping(0x2)[0:31]", element))

    # `cast index uint256 7 0`: the value of the mapping at slot 0 under the key 7.
    VALUE_OF_7 = 0x870253054e3d98b71abec8fff9ebf8a15d167f15909091a800d4acaab9266d2b
    # `cast index uint256 7 $(cast index address 0x0000000000000000000000000000000000000005 1)`: under the keys 5 and 7
    # of the mapping of mappings at slot 1.
    NESTED_VALUE = 0xffb808d55d6e0ba06e6408cb5e7c649f2292d70f470f81d9d5354194920201e1

    def test_the_value_of_a_mapping_under_a_constant_key(self):
        value, second_member = f"slot({self.VALUE_OF_7:#x})[0:31]", f"slot({self.VALUE_OF_7 + 1:#x})[0:31]"
        nested = f"slot({self.NESTED_VALUE:#x})[0:31]"
        self.check(True, ("mapping(0x0)[0:31]", value), ("mapping(0x0)+1[0:31]", second_member),
                   ("mapping(mapping(0x1))[0:31]", nested), keys=frozenset({5, 7}))
        self.check(False, ("mapping(0x0)+1[0:31]", value), ("mapping(0x1)[0:31]", value), ("array(0x0)[0:31]", value),
                   ("mapping(mapping(0x0))[0:31]", value), keys=frozenset({5, 7}))
        self.check(False, ("mapping(0x0)[0:31]", value), keys=frozenset({5}))

    def test_keys_tried_are_small_numbers_and_constants_of_the_code(self):
        # PUSH2 3000, PUSH1 7, PUSH2 0x0101, and at 0x0101 a JUMPDEST: 0x0101 is a jump target.
        code = bytes.fromhex("610bb8" "6007" "610101") + bytes(249) + b"\x5b"
        keys = analyse.mapping_keys(code)
        self.assertIn(3000, keys)
        self.assertIn(255, keys)
        self.assertNotIn(0x0101, keys)
        self.assertNotIn(256, keys)

    def test_a_hashed_slot_of_unknown_origin(self):
        value, unknown = f"slot({self.VALUE_OF_7:#x})[0:31]", [f"slot of unknown origin {self.VALUE_OF_7:#x}"]
        for expected, read, written, key in (
                ([], [value], ["mapping(0x0)[0:31]"], 7),
                (unknown, [value], ["mapping(0x0)[0:31]"], 5),
                (unknown, ["mapping(0x0)[0:31]"], [value], 5),
                (unknown, [f"mapping({self.VALUE_OF_7:#x})[0:31]"], ["mapping(mapping(0x0))[0:31]"], 5),
                ([], [f"mapping({self.VALUE_OF_7:#x})[0:31]"], ["mapping(mapping(0x0))[0:31]"], 7),
                ([], [value], ["slot(0x1)[0:31]", "unmodelled"], 5),
                ([], ["transient." + value], ["mapping(0x0)[0:31]"], 5),
                # The implementation slot of EIP-1967.
                ([], ["slot(0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc)[0:19]"],
                 ["mapping(0x0)[0:31]"], 5)):
            with self.subTest(read=read, written=written, key=key):
                self.assertEqual(sorted(analyse.unknown_slots(read, written, frozenset({key}))), expected)

    def test_the_length_of_a_dynamic_array(self):
        self.check(True, ("array(0x2).length", "slot(0x2)[0:31]"))
        self.check(False, ("array(0x2).length", "array(0x2)[0:31]"))

    def test_an_access_without_a_name(self):
        self.check(True, ("unmodelled@0x14", "slot(0x1)[0:3]"), ("unmodelled@0x14", "unmodelled"),
                   ("transient.unmodelled@0x14", "transient.slot(0x1)[0:31]"))
        self.check(False, ("unmodelled@0x14", "transient.slot(0x1)[0:31]"), ("unmodelled@0x14", "transient.unmodelled"),
                   ("transient.unmodelled@0x14", "slot(0x1)[0:31]"))

    def test_members_of_a_struct(self):
        self.check(True, ("mapping(0x3)+1[0:31]", "mapping(0x3)+1[0:3]"))
        self.check(False, ("mapping(0x3)+1[0:31]", "mapping(0x3)[0:31]"), ("mapping(0x3)[0:31]", "mapping(0x4)[0:31]"),
                   ("array(0x3)+1[0:31]", "array(0x3)[0:31]"), ("mapping(0x3)[0:31]", "mapping(mapping(0x3))[0:31]"))


@needs_image
class ZeroSelector(unittest.TestCase):
    """The swap of the Ekubo V3 core is `swap_6269342730()`, whose selector is 0x00000000 (`cast sig`).
    The recorded transactions are swaps that call it."""

    def test_it_is_found_as_a_writer(self):
        writers = {w["selector"] for r in analysed("ekubo_v3_core", (LOCK,))["reads"] for w in r["writers"]}
        self.assertIn("0x00000000", writers)

    def test_a_function_that_writes_only_transient_storage(self):
        # `lock()` stores the locker with TSTORE.
        reads = analysed("ekubo_v3_core", ("0x00000000",))["reads"]
        self.assertEqual({r["id"].startswith("read:transient.") for r in reads if LOCK in
                          {w["selector"] for w in r["writers"]}}, {True})

    def test_it_is_not_named_like_the_fallback_function(self):
        self.assertEqual(analysed("ekubo_v3_core", ("0x00000000",))["entrypoints"], {"0x00000000": None})


@needs_image
class UnknownSelector(unittest.TestCase):
    """What a call reaches whose selector the contract does not know."""

    def test_last_comparison_of_the_dispatcher_is_a_subtraction(self):
        # The Ekubo V3 core compares the selector of startPayments() with SUB. It has a receive function
        # and no fallback, so a call with an unknown selector reverts and writes nothing.
        writers = {w["selector"] for r in analysed("ekubo_v3_core", (LOCK,))["reads"] for w in r["writers"]}
        self.assertIn("0xf9b6a796", writers)
        self.assertNotIn("other", writers)

    def test_write_behind_a_range_of_selectors(self):
        # if (selector > 0x80000000) slot 5 = 1. The SSTORE is the byte at 0x14.
        code = "5f3560e01c" "6380000000" "10" "600f57" "00" "5b" "60016005" "55" "00"
        analysis = analysis_of(code, ("0x07a2d13a",))
        with tempfile.TemporaryDirectory() as directory:
            analyse.write_code(Path(directory), "base", "0x22", analysis)
            bytecode = (Path(directory) / "base-0x22.hex").read_text()
            decompiled = (Path(directory) / "base-0x22.tac").read_text()
        self.assertEqual(bytecode, "0x5f3560e01c638000000010600f57005b600160055500\n")
        self.assertRegex(decompiled, r"(?m)^ *0x14: SSTORE .*  // 0x14$")
        self.assertEqual(analysis.result["contract"]["partial"], ["no public functions"])

    def test_writer_behind_a_range_and_a_known_selector(self):
        # A hand-written contract. 0x11111111 and every selector above 0x80000000 write slot 5, the others read it.
        # 0x00 the selector, by CALLDATALOAD(0) SHR 0xe0
        # 0x05 DUP1 PUSH4 0x11111111 EQ PUSH1 0x1d JUMPI
        # 0x0f PUSH4 0x80000000 LT PUSH1 0x1d JUMPI
        # 0x18 SLOAD(5) POP STOP
        # 0x1d JUMPDEST SSTORE(5, 1) STOP
        code = "5f3560e01c" + "80631111111114601d57" + "638000000010601d57" + "6005545000" + "5b6001600555" + "00"
        listed = analysis_of(code, ("0x07a2d13a",)).result
        self.assertEqual({read["id"]: read["writers"] for read in listed["reads"]}, {
            "read:slot(0x5)[0:31]": [{"selector": "0x11111111"}, {"selector": "other"}]})


@needs_image
class Psm3Swap(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.listed = analysed("psm3", (SWAP_EXACT_IN,))

    def test_contract_record(self):
        contract = self.listed["contract"]
        self.assertEqual(contract["gigahorse"], {"commit": "e5a3a26a13bb6684bf66dad68a78546bbd623473",
                                                 "patch": "42b86be", "mode": "default", "context_depth": 20})
        self.assertEqual(contract["partial"], [])
        self.assertEqual(contract["diagnostics"], [])
        self.assertEqual(list(self.listed["entrypoints"]), [SWAP_EXACT_IN])

    def test_revert_strings_of_the_swap(self):
        # From the verified source: swapExactIn has one `require(amountIn != 0,
        # "PSM3/invalid-amountIn")`, one `require(receiver != address(0), "PSM3/invalid-receiver")`
        # and one `require(amountOut >= minAmountOut, "PSM3/amountOut-too-low")`. Its quote
        # function ends in `revert("PSM3/invalid-asset")`, reached when the asset is none of the
        # three tokens and when, for each of the three, the quote asset is neither of the other
        # two: four jumps to one revert.
        reasons = guards_with_reason(self.listed, SWAP_EXACT_IN)
        self.assertEqual(len(reasons["PSM3/invalid-amountIn"]), 1)
        self.assertEqual(len(reasons["PSM3/invalid-receiver"]), 1)
        self.assertEqual(len(reasons["PSM3/amountOut-too-low"]), 1)
        self.assertEqual(len(reasons["PSM3/invalid-asset"]), 4)
        # The transfers go through SafeERC20, whose two failure strings are the only other ones.
        self.assertEqual(sorted(reasons), [
            "PSM3/amountOut-too-low", "PSM3/invalid-amountIn", "PSM3/invalid-asset", "PSM3/invalid-receiver",
            "SafeERC20/transfer-failed", "SafeERC20/transfer-from-failed"])

    def test_guard_reverts_on_the_edge_no_successful_swap_took(self):
        # 11 of the recorded transactions are successful calls of swapExactIn. Each passed the
        # amountIn check, and each took the taken edge at pc 2329, so the check reverts on the
        # other edge.
        branch = {b["pc"]: b for b in self.listed["branches"]}["0x919"]
        self.assertEqual(branch["reason"], "PSM3/invalid-amountIn")
        self.assertEqual(branch["reverts_on"], "fallthrough")

    def test_panic_codes_of_the_swap(self):
        # In the bytecode, pc 8044 falls through to a jump to 0x1f08 and pc 8059 to pc 8060. Both
        # places store 0x4e487b71 shifted to the top of word 0 and then a constant at 4, which is
        # `60 11` (overflow) at 0x1f08 and `60 12` (division by zero) at pc 8071.
        panics = {int(b["pc"], 16): (b["reverts_on"], b["panic"]) for b in self.listed["branches"] if "panic" in b}
        self.assertEqual(panics, {8044: ("fallthrough", ["0x11"]), 8059: ("fallthrough", ["0x12"])})

    def test_dispatcher_edges_are_decided_by_the_selector(self):
        # The dispatcher branches on the selector alone, so all 20 recorded calls with this
        # selector took the same edge at each of its JUMPIs, and no other edge is feasible. Read
        # off the bytecode: 25 is `calldatasize < 4`, 42 / 206 / 287 split the sorted selectors,
        # 298, 309 and 320 compare with 0x01e1d114, 0x03fa0d0b and 0x051f86b5, 331 with 0x1a019e37.
        feasible = {int(b["pc"], 16): b["feasible"][SWAP_EXACT_IN] for b in self.listed["branches"]}
        self.assertEqual({pc: edges for pc, edges in feasible.items() if 11 < pc < 400}, {
            25: ["fallthrough"], 42: ["taken"], 206: ["taken"], 287: ["fallthrough"], 298: ["fallthrough"],
            309: ["fallthrough"], 320: ["fallthrough"], 331: ["taken"]})
        # pc 11 tests the call value, which the selector does not decide.
        self.assertEqual(feasible[11], ["taken", "fallthrough"])

    def test_branches_are_those_of_the_swap(self):
        # The bytecode has 105 JUMPI opcodes (linear sweep). The recorded calls with this selector
        # executed 41 of them; the list has those and the two jumps to the invalid-asset revert no
        # recorded call reached (4690 and 4947, among the four counted above).
        pcs = [int(b["pc"], 16) for b in self.listed["branches"]]
        recorded = {pc for pc, _ in executed("psm3")["executed"][SWAP_EXACT_IN]}
        self.assertEqual(len(recorded), 41)
        self.assertEqual(sorted(set(pcs) - recorded), [4690, 4947])
        self.assertEqual(len(pcs), 43)


@needs_image
class Psm3OtherFunctions(unittest.TestCase):
    def test_reasons_follow_the_entry_key(self):
        # From the verified source: `PSM3/invalid-pocket` and `PSM3/same-pocket` are the two
        # requires of setPocket, which the swap never calls.
        listed = analysed("psm3", (SET_POCKET, SWAP_EXACT_IN))
        pocket = guards_with_reason(listed, SET_POCKET)
        swap = guards_with_reason(listed, SWAP_EXACT_IN)
        self.assertIn("PSM3/invalid-pocket", pocket)
        self.assertIn("PSM3/same-pocket", pocket)
        self.assertNotIn("PSM3/invalid-pocket", swap)
        self.assertNotIn("PSM3/same-pocket", swap)
        self.assertNotIn("PSM3/invalid-amountIn", pocket)


@needs_image
class Psm3Storage(unittest.TestCase):
    """From the verified source, the storage layout is: slot 0 the owner (Ownable), slot 1
    `address pocket`, slot 2 `uint256 totalShares`, slot 3 `mapping(address => uint256) shares`.
    An address fills bytes 0 to 19 of its slot."""

    def test_swap_reads_only_the_pocket(self):
        # swapExactIn reads storage in two helpers: _getAssetCustodian returns `pocket`, and
        # _pushAsset compares `pocket` with the contract's address and passes it to
        # safeTransferFrom. Its quote uses immutables and the rate provider only.
        read, = analysed("psm3", (SWAP_EXACT_IN,))["reads"]
        self.assertEqual(read["id"], "read:slot(0x1)[0:19]")
        self.assertEqual(read["kind"], "slot")
        self.assertEqual(len(read["sites"]), 3)
        for site in read["sites"]:
            self.assertEqual((site["op"], site["entrypoints"]), ("SLOAD", [SWAP_EXACT_IN]))
        # `pocket` is assigned in setPocket alone.
        self.assertEqual(read["writers"], [{"selector": SET_POCKET}])

    def test_shares_is_a_mapping(self):
        # shares(address), selector 0xce7c2ac2, is the getter of the mapping. deposit
        # (0x8340f549) adds to shares[receiver] and withdraw (0xd9caed12) subtracts from
        # shares[msg.sender].
        read, = analysed("psm3", ("0xce7c2ac2",))["reads"]
        self.assertEqual(read["id"], "read:mapping(0x3)[0:31]")
        self.assertEqual(read["kind"], "mapping")
        self.assertEqual(read["writers"], [{"selector": "0x8340f549"},
                                           {"selector": "0xd9caed12"}])


def fixture_code(name: str) -> bytes:
    return bytes.fromhex((FIXTURES / f"{name}.hex").read_text().strip().removeprefix("0x"))


@needs_image
class Psm3Calls(unittest.TestCase):
    """The external calls of the swap, from the verified source:

        _getConversionRate()   IRateProviderLike(rateProvider).getConversionRate()
        _pullAsset(asset, amount)
                               IERC20(asset).safeTransferFrom(msg.sender, _getAssetCustodian(asset), amount)
        _pushAsset(asset, receiver, amount)
                               if (asset == address(usdc) && pocket != address(this))
                                   usdc.safeTransferFrom(pocket, receiver, amount);
                               else IERC20(asset).safeTransfer(receiver, amount);

    `rateProvider` and `usdc` are immutables, `pocket` is the address in slot 1, and `asset` is an
    argument of the swap. The safe-transfer helpers share one CALL."""

    # The opcodes at these pcs of the fixture.
    STATICCALLS = (6610, 6922)
    CALL = 7547
    # The two immutables as they stand in the fixture's bytecode, each the operand of a PUSH32.
    RATE_PROVIDER = "0x65d946e533748a998b1f0e430803e39a6388f7a1"
    USDC = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913"
    # The selectors the bytecode pushes (PUSH4) before it builds each input.
    GET_CONVERSION_RATE = "0xf36089ec"
    TRANSFER_FROM = "0x23b872dd"
    TRANSFER = "0xa9059cbb"

    @classmethod
    def setUpClass(cls):
        cls.calls = {int(call["pc"], 16): call for call in analysed("psm3", (SWAP_EXACT_IN,))["calls"]}

    def test_fixture_holds_what_the_expectations_name(self):
        code = fixture_code("psm3")
        self.assertEqual([code[pc] for pc in self.STATICCALLS], [0xfa, 0xfa])
        self.assertEqual(code[self.CALL], 0xf1)
        for address in (self.RATE_PROVIDER, self.USDC):
            self.assertTrue(bytes.fromhex("7f" + "00" * 12 + address[2:]) in code, address)
        for selector in (self.GET_CONVERSION_RATE, self.TRANSFER_FROM, self.TRANSFER):
            self.assertTrue(bytes.fromhex("63" + selector[2:]) in code, selector)

    def test_calls_of_the_swap(self):
        self.assertEqual(sorted(self.calls), [*self.STATICCALLS, self.CALL])

    def test_rate_provider_calls(self):
        for pc in self.STATICCALLS:
            self.assertEqual(self.calls[pc], {
                "id": f"call:{pc:#x}", "pc": hex(pc), "op": "STATICCALL", "entrypoints": [SWAP_EXACT_IN],
                "targets": [self.RATE_PROVIDER], "unknown_from": [], "selector": self.GET_CONVERSION_RATE,
                "signature": "getConversionRate()", "forwards_input": False})

    def test_shared_transfer_call(self):
        # The token is the immutable when the pocket pays, and otherwise the asset the caller
        # names. The input is a transfer or a transferFrom, so no one selector is fixed.
        self.assertEqual(self.calls[self.CALL], {
            "id": "call:0x1d7b", "pc": "0x1d7b", "op": "CALL", "entrypoints": [SWAP_EXACT_IN],
            "targets": [self.USDC, "unknown"], "unknown_from": ["CALLDATALOAD"],
            "selector": None, "signature": None, "forwards_input": False})


@needs_image
class DecompiledCode(unittest.TestCase):
    """The .tac file names the pc of each statement, also where the decompiler renumbered it."""

    def test_every_listed_position_is_found(self):
        listed, tac = outputs("univ2", tuple(executed("univ2")["executed"]))
        found = {(line.rpartition("  // ")[2], opcode) for line in tac.splitlines() if "  // " in line
                 for opcode in ("JUMPI", "CALL", "STATICCALL", "DELEGATECALL", "SLOAD", "TLOAD") if f" {opcode} " in line}
        # The JUMPI of the dispatcher at 0x19 is moved, the SLOAD at 0x2496 is in a copied block.
        self.assertLessEqual({("0x19", "JUMPI"), ("0x2496", "SLOAD")}, found)
        self.assertLessEqual({(branch["pc"], "JUMPI") for branch in listed["branches"]}
                             | {(call["pc"], call["op"]) for call in listed["calls"]}
                             | {(site["pc"], site["op"]) for read in listed["reads"] for site in read["sites"]}, found)


@needs_image
class MixedUpStackValues(unittest.TestCase):
    """erc4626BufferWrapOrUnwrap of the Balancer V3 vault calls the wrapped token its caller names, so
    no constant is a target. The code that decodes the results of its calls is shared and jumps back to each
    of them. A decompiler that mixes up their stacks, as Gigahorse does without shared_code.patch, gives the
    token of the deposit the value 0x111b, a jump target of the vault's own code."""

    WRAP_OR_UNWRAP = "0x43583be5"
    DEPOSIT_CALL = 0x37e8

    def test_fixture_holds_what_the_expectations_name(self):
        code = fixture_code("balv3vault")
        self.assertEqual((code[self.DEPOSIT_CALL], code[0x111b]), (0xf1, 0x5b))

    def test_values_of_other_stack_positions_are_no_targets(self):
        calls = analysed("balv3vault", (self.WRAP_OR_UNWRAP,))["calls"]
        self.assertIn((hex(self.DEPOSIT_CALL), "deposit(uint256,address)"), [(c["pc"], c["signature"]) for c in calls])
        self.assertEqual({target for call in calls for target in call["targets"]}, {"unknown"})


@needs_image
class InputLength(unittest.TestCase):
    def test_writers_by_the_length_of_the_input(self):
        # A hand-written contract that tells calls apart by the length of the input alone.
        # 0x00 CALLDATASIZE ISZERO PUSH1 0x1a JUMPI
        # 0x05 PUSH1 4 CALLDATASIZE LT PUSH1 0x14 JUMPI
        # 0x0c SLOAD(0) POP SLOAD(1) POP STOP    4 bytes and more
        # 0x14 JUMPDEST SSTORE(0, 1) STOP        1 to 3 bytes
        # 0x1a JUMPDEST SSTORE(1, 1) STOP        no input
        code = "3615601a57" + "60043610601457" + "5f5450" "60015450" "00" + "5b60015f5500" + "5b600160015500"
        listed = analysis_of(code, ("0x11111111",)).result
        self.assertEqual({read["id"]: read["writers"] for read in listed["reads"]}, {
            "read:slot(0x0)[0:31]": [{"selector": "other"}], "read:slot(0x1)[0:31]": [{"selector": "empty"}]})


@needs_image
class CopiedWrite(unittest.TestCase):
    def test_one_reached_copy_is_enough(self):
        # A hand-written contract with an internal function that writes slot 0 and has two callers. The decompiler
        # makes a copy of the function for each. The second test of the input's length keeps the caller at 0x09
        # from being reached.
        # 0x00 CALLDATASIZE PUSH1 0x10 JUMPI
        # 0x04 CALLDATASIZE ISZERO PUSH1 0x0e JUMPI
        # 0x09 PUSH1 0x0e PUSH1 0x1b JUMP              calls the function, which returns to 0x0e
        # 0x0e JUMPDEST STOP
        # 0x10 JUMPDEST PUSH1 0x16 PUSH1 0x1b JUMP     calls the function, which returns to 0x16
        # 0x16 JUMPDEST SLOAD(0) POP STOP
        # 0x1b JUMPDEST SSTORE(0, 1) JUMP              the function; the SSTORE is at 0x1f
        code = "36601057" + "3615600e57" + "600e601b56" + "5b00" + "5b6016601b56" + "5b5f545000" + "5b60015f5556"
        analysis = analysis_of(code, ("0x11111111",))
        listed, decompiled = analysis.result, analysis.tac
        self.assertEqual(len(re.findall(r"(?m) SSTORE .*  // 0x1f$", decompiled)), 2)
        self.assertEqual([read["writers"] for read in listed["reads"]],
                         [[{"selector": "0x11111111"}, {"selector": "other"}]])
        self.assertEqual(listed["contract"]["partial"], ["no public functions"])

    def test_no_reached_copy(self):
        # 0x00 CALLDATASIZE PUSH1 0x09 JUMPI    with input: stops
        # 0x04 CALLDATASIZE PUSH1 0x0b JUMPI    without input: does not jump
        # 0x08 STOP   0x09 JUMPDEST STOP   0x0b JUMPDEST SSTORE(0, 1) STOP
        listed = analysis_of("36600957" + "36600b57" + "00" + "5b00" + "5b60015f5500", ("empty",)).result
        self.assertEqual(listed["contract"]["partial"],
                         ["no public functions", "SSTORE at 0xf reached under no entry key"])


@needs_image
class UnreachableBlock(unittest.TestCase):
    """Hand-written contracts that push the address of a block no jump leads to."""

    def contract(self, code: str) -> dict:
        return analysis_of(code, ("empty",)).result["contract"]

    def test_code_that_ends_the_call(self):
        # 0x00 PUSH1 5 PUSH0 PUSH0 REVERT   0x05 JUMPDEST SLOAD(0) POP STOP
        contract = self.contract("60055f5ffd" + "5b5f545000")
        self.assertEqual(contract["partial"], ["no public functions"])
        self.assertEqual(contract["unreferenced_unreachable_blocks"], ["0x5"])

    def test_lost_jump(self):
        # 0x00 PUSH1 6 CALLDATALOAD(0) JUMP STOP   0x06 JUMPDEST STOP
        contract = self.contract("60065f3556" + "00" + "5b00")
        self.assertEqual(contract["partial"],
                         ["no public functions", "referenced unreachable block 0x6", "lost edge at 0x4"])

    def test_function_that_returns(self):
        # 0x00 PUSH1 0x05 PUSH1 0x0d JUMP            calls the function
        # 0x05 JUMPDEST PUSH1 0x0b PUSH1 0x0d JUMP   calls it again
        # 0x0b JUMPDEST STOP
        # 0x0d JUMPDEST                              the function, too long for the decompiler to copy it:
        #      6 times GAS GAS GT PUSH1 <skip> JUMPI SSTORE(0, GAS) <skip> JUMPDEST
        #      PUSH1 0x4e POP JUMP                   returns
        # 0x4e JUMPDEST STOP
        steps = "".join(f"5a5a1160{skip:02x}57" + "5a5f55" + "5b" for skip in (0x17, 0x21, 0x2b, 0x35, 0x3f, 0x49))
        contract = self.contract("6005600d56" + "5b600b600d56" + "5b00" + "5b" + steps + "604e5056" + "5b00")
        self.assertEqual(contract["partial"], ["no public functions", "referenced unreachable block 0x4e"])


@needs_image
class RepeatedTest(unittest.TestCase):
    """Two hand-written contracts that call the address in the call data, test the success of the call and
    test it again."""

    # CALLDATALOAD(4), the target, and STATICCALL(gas, target, 0, 0, 0, 0).
    CALL = "5f5f5f5f" "600435" "5a" "fa"

    def feasible(self, code: str) -> dict[str, list[str]]:
        listed = analysis_of(code, ("empty",)).result
        return {branch["pc"]: branch["feasible"]["empty"] for branch in listed["branches"]}

    def test_second_test_has_the_outcome_of_the_first(self):
        # 0x09 DUP1 ISZERO PUSH1 0x15 JUMPI   reverts when the call failed
        # 0x0e PUSH1 0x13 JUMPI               jumps when it succeeded
        # 0x11 STOP STOP   0x13 JUMPDEST STOP   0x15 JUMPDEST PUSH0 PUSH0 REVERT
        code = self.CALL + "8015601557" + "601357" + "0000" + "5b00" + "5b5f5ffd"
        self.assertEqual(self.feasible(code), {"0xd": ["taken", "fallthrough"], "0x10": ["taken"]})

    def test_second_test_behind_both_outcomes_is_open(self):
        # 0x09 DUP1 ISZERO PUSH1 0x10 JUMPI   goes on at 0x10 in both cases
        # 0x0e GAS POP
        # 0x10 JUMPDEST PUSH1 0x16 JUMPI
        # 0x14 STOP STOP   0x16 JUMPDEST STOP
        code = self.CALL + "8015601057" + "5a50" + "5b601657" + "0000" + "5b00"
        self.assertEqual(self.feasible(code), {"0xd": ["taken", "fallthrough"], "0x13": ["taken", "fallthrough"]})


@needs_image
class ProxyCall(unittest.TestCase):
    """The one call of an ERC-1967 proxy: it passes the call data on to the implementation, whose address
    is in the slot the standard defines."""

    IMPLEMENTATION_SLOT = "0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc"

    def test_target_is_read_from_the_implementation_slot(self):
        listed = analysed("erc1967_proxy", ("0x07a2d13a",))
        self.assertEqual([(c["op"], c["targets"], c["unknown_from"], c["selector"], c["forwards_input"])
                          for c in listed["calls"]],
                         [("DELEGATECALL", ["unknown"], [f"read:slot({self.IMPLEMENTATION_SLOT})[0:19]"], None, True)])
        self.assertNotIn("no public functions", listed["contract"]["partial"])

    # CALLDATACOPY(0, 0, CALLDATASIZE), then the arguments of a call to 0x11…11 with an input of
    # CALLDATASIZE bytes from the given place, and STOP after it.
    COPY = "366000600037"
    TARGET = "73" + "11" * 20

    def forwards(self, code: str) -> tuple[list[bool], bool]:
        """`forwards_input` of the calls, and whether the list says that it found no public functions."""
        listed = analysis_of(code, ("0x07a2d13a",)).result
        return [c["forwards_input"] for c in listed["calls"]], "no public functions" in listed["contract"]["partial"]

    def test_delegatecall_with_the_copied_call_data(self):
        self.assertEqual(self.forwards(self.COPY + "60006000" "36" "6000" + self.TARGET + "5af4" "00"), ([True], False))

    def test_input_from_another_place_is_not_the_call_data(self):
        self.assertEqual(self.forwards(self.COPY + "60006000" "36" "6020" + self.TARGET + "5af4" "00"), ([False], True))

    def test_minimal_proxy(self):
        # The runtime code of ERC-1167, with 0x11…11 for the implementation.
        self.assertEqual(self.forwards("363d3d373d3d3d363d" + self.TARGET + "5af43d82803e903d91602b57fd5bf3"),
                         ([True], False))

    def test_overwritten_selector(self):
        # MSTORE(0, GAS) after the copy
        self.assertEqual(self.forwards(self.COPY + "5a600052" + "60006000" "36" "6000" + self.TARGET + "5af4" "00"),
                         ([False], True))

    def test_call_that_forwards_is_not_a_proxy(self):
        self.assertEqual(self.forwards(self.COPY + "60006000" "36" "6000" "6000" + self.TARGET + "5af1" "00"),
                         ([True], True))


@needs_image
class Psm3Env(unittest.TestCase):
    """Environment reads of the swap. The pcs are those of the opcodes in the fixture; what each
    value is used for is from the verified source."""

    # msg.sender in _pullAsset: IERC20(asset).safeTransferFrom(msg.sender, custodian, amount).
    PULL_CALLER = 5619
    # address(this) in _pushAsset's `pocket != address(this)`.
    PUSH_ADDRESS = 5723
    # address(this) in _getAssetCustodian, the recipient of the pull for an asset other than usdc.
    CUSTODIAN_ADDRESS = 6410
    # The GAS before each of the three calls of the swap, used as the call's gas only.
    FORWARDED_GAS = (6609, 6921, 7546)

    @classmethod
    def setUpClass(cls):
        cls.env = {item["id"]: item for item in analysed("psm3", (SWAP_EXACT_IN,))["env"]}

    def test_fixture_holds_what_the_expectations_name(self):
        code = fixture_code("psm3")
        self.assertEqual(code[self.PULL_CALLER], 0x33)
        self.assertEqual([code[self.PUSH_ADDRESS], code[self.CUSTODIAN_ADDRESS]], [0x30, 0x30])
        self.assertEqual([code[pc] for pc in self.FORWARDED_GAS], [0x5a] * 3)

    def test_caller_is_read_for_the_pull(self):
        item = self.env["env:CALLER@0x15f3"]
        self.assertEqual((item["pc"], item["op"], item["entrypoints"]), ("0x15f3", "CALLER", [SWAP_EXACT_IN]))

    def test_own_address_is_read_for_the_comparison_with_the_pocket(self):
        self.assertIn("env:ADDRESS@0x165b", self.env)

    def test_own_address_is_read_for_the_custodian(self):
        self.assertIn("env:ADDRESS@0x190a", self.env)

    def test_gas_forwarded_to_a_call_is_left_out(self):
        self.assertEqual([item for item in self.env.values() if item["op"] == "GAS"], [])


@needs_image
class Univ2Sync(unittest.TestCase):
    """What sync() of the univ2 fixture reads and calls. From the verified source of the pair:

        sync()      _update(IERC20(token0).balanceOf(address(this)),
                            IERC20(token1).balanceOf(address(this)), reserve0, reserve1)
        _update     blockTimestamp = uint32(block.timestamp % 2**32); ...

    Storage layout: `token0` is in slot 6."""

    SYNC = "0xfff6cae9"
    # The TIMESTAMP of _update and the first balanceOf STATICCALL of sync.
    TIMESTAMP, BALANCE_OF_CALL = 9088, 7904

    @classmethod
    def setUpClass(cls):
        cls.listed = analysed("univ2", (cls.SYNC,))

    def test_fixture_holds_what_the_expectations_name(self):
        code = fixture_code("univ2")
        self.assertEqual((code[self.TIMESTAMP], code[self.BALANCE_OF_CALL]), (0x42, 0xfa))
        self.assertEqual(code[7865:7870], bytes.fromhex("6370a08231"))

    def test_timestamp_is_read(self):
        item, = (item for item in self.listed["env"] if item["op"] == "TIMESTAMP")
        self.assertEqual(item, {"id": "env:TIMESTAMP@0x2380", "pc": "0x2380", "op": "TIMESTAMP",
                                "entrypoints": [self.SYNC]})

    def test_balance_query(self):
        call, = (call for call in self.listed["calls"] if int(call["pc"], 16) == self.BALANCE_OF_CALL)
        # The token is a storage variable, so the code fixes the selector and not the target.
        self.assertEqual(call, {
            "id": "call:0x1ee0", "pc": "0x1ee0", "op": "STATICCALL", "entrypoints": [self.SYNC],
            # token0, the seventh storage variable of the pair (UniswapV2ERC20 has five, then factory).
            "targets": ["unknown"], "unknown_from": ["read:slot(0x6)[0:19]"], "selector": "0x70a08231",
            "signature": "balanceOf(address)", "forwards_input": False})


@needs_image
class JumpWithConstantTarget(unittest.TestCase):
    """The decompiler's output has no successor for a jump into the first block of a public
    function that does not come from that function's selector comparison. In the
    `jump_to_fallback` fixture the dispatcher is a binary search over the selectors, and each leaf
    that matched nothing ends in `PUSH2 0x01e3; JUMP` to the fallback at pc 483, which the
    decompiler makes a public function. Read off the bytecode: 0xdeadbeef is greater than every
    selector of the contract, so its search ends in the leaf whose PUSH2 is at pc 107 and whose
    JUMP is at pc 110; the first JUMPI of the fallback is at pc 540."""

    def test_unmatched_selector_reaches_the_fallback(self):
        listed = analysed("jump_to_fallback", ("0xdeadbeef",))
        self.assertIn("edge missing in the decompiler's graph 0x6e -> 0x1e3", listed["contract"]["diagnostics"])
        self.assertEqual([p for p in listed["contract"]["partial"] if p.startswith("lost edge")], [])
        self.assertIn("0x21c", [b["pc"] for b in listed["branches"]])


class ErrorString(unittest.TestCase):
    """Revert data of Error(string): selector, offset 0x20 at byte 4, length at 0x24, text at 0x44."""

    # "PSM3/invalid-asset" is 18 bytes: 50 53 4d 33 2f 69 6e 76 61 6c 69 64 2d 61 73 73 65 74.
    TEXT_WORD = "0x50534d332f696e76616c69642d61737365740000000000000000000000000000"

    def test_decodes_the_string(self):
        words = {0x04: {"0x20"}, 0x24: {"0x12"}, 0x44: {self.TEXT_WORD}}
        self.assertEqual(analyse.error_string(words), "PSM3/invalid-asset")

    def test_string_over_two_words(self):
        # 33 characters: 32 in the first word, "!" (0x21) leading the second.
        words = {0x24: {"0x21"}, 0x44: {"0x" + "41" * 32}, 0x64: {"0x21" + "00" * 31}}
        self.assertEqual(analyse.error_string(words), "A" * 32 + "!")

    def test_missing_length_or_text(self):
        self.assertIsNone(analyse.error_string({0x44: {self.TEXT_WORD}}))
        self.assertIsNone(analyse.error_string({0x24: {"0x12"}}))
        self.assertIsNone(analyse.error_string({0x24: {"0x21"}, 0x44: {"0x" + "41" * 32}}))

    def test_two_values_at_one_offset(self):
        words = {0x24: {"0x12"}, 0x44: {self.TEXT_WORD, "0x" + "41" * 32}}
        self.assertIsNone(analyse.error_string(words))

    def test_unprintable_text(self):
        self.assertIsNone(analyse.error_string({0x24: {"0x2"}, 0x44: {"0x0001" + "00" * 30}}))


class Join(unittest.TestCase):
    """The joining of the client's relations, on hand-written relation files."""

    RELATIONS = {
        "Fatal": "",
        "Listed": "0xaaaaaaaa\nempty\n",
        "KeySignature": "0xaaaaaaaa\tfoo(uint256)\n",
        "BranchEdge": "0x1e\t0xaaaaaaaa\ttaken\n0x1e\t0xaaaaaaaa\tfallthrough\n0x1e\tempty\ttaken\n"
                           "0xa\t0xaaaaaaaa\tfallthrough\n0x14\tempty\ttaken\n",
        "Guard": "0x1e\ttaken\n0x14\tfallthrough\n",
        "PanicGuardCode": "0x14\t0x11\n0x14\t0x12\n",
        # Guard 30 has two copies. Both revert with "no" (0x6e 0x6f).
        "RevertTarget": "0x1e\t0x1f\n0x1e\t0x1fB0x9\n0x14\t0x15\n",
        "GuardReasonWord": "0x1e\t0x1f\t36\t0x2\n0x1e\t0x1f\t68\t0x6e6f" + "00" * 30 + "\n"
                                "0x1e\t0x1fB0x9\t36\t0x2\n0x1e\t0x1fB0x9\t68\t0x6e6f" + "00" * 30 + "\n",
        "Partial_NoPublicFunctions": "",
        "Partial_ReferencedUnreachableBlock": "0x2bc\n",
        "Partial_LostEdge": "block 0x2144b8\n0x4b0\n0x22\n",
        "Partial_UnreachedWrite": "SSTORE\t0x514\nDELEGATECALL\t0x3b6\n",
        # slot(0x1) is read at two pcs. 0xbbbbbbbb writes it and 0xcccccccc bytes of it.
        # `other` writes slot 9, which only the unmodelled read can be a read of.
        "ReadSite": "read:slot(0x1)[0:31]\tslot\t0x3c\tSLOAD\t0xaaaaaaaa\n"
                         "read:slot(0x1)[0:31]\tslot\t0x3c\tSLOAD\tempty\n"
                         "read:slot(0x1)[0:31]\tslot\t0x3d\tSLOAD\t0xaaaaaaaa\n"
                         "read:mapping(mapping(0x2))[0:31]\tmapping\t0x3e\tSLOAD\tempty\n"
                         "read:unmodelled@0x3f\tunmodelled\t0x3f\tSLOAD\tempty\n",
        "Write": "slot(0x1)[0:31]\t0xbbbbbbbb\nslot(0x1)[0:19]\t0xcccccccc\nslot(0x9)[0:31]\tother\n",
        # Call 80 has one target. Call 81 has two and others the code does not fix.
        "CallSite": "0x50\tSTATICCALL\t0xaaaaaaaa\n0x50\tSTATICCALL\tempty\n0x51\tCALL\t0xaaaaaaaa\n",
        "CallTarget": "0x50\t0x" + "11" * 20 + "\n0x51\tunknown\n"
                           "0x51\t0x" + "33" * 20 + "\n0x51\t0x" + "22" * 20 + "\n",
        "TargetSource": "0x51\tread:slot(0x1)[0:31]\n0x51\tCALLDATALOAD\n",
        "ForwardsInput": "",
        "CallSelector": "0x50\t0x70a08231\n0x51\t0xa9059cbb\n",
        "SelectorSignature": "0x70a08231\tbalanceOf(address)\n"
                                  "0xa9059cbb\ttransfer(address,uint256)\n"
                                  "0xa9059cbb\tmany_msg_babbage(bytes1)\n",
        "EnvKey": "0x55\tCALLER\t0xaaaaaaaa\n0x55\tCALLER\tempty\n0x56\tTIMESTAMP\tempty\n",
        "UnreferencedUnreachableBlock": "0x384\n0x320\n",
        "Diagnostic": "dynamic internal call\t0x37\nno selector variable\t\n",
    }

    def join(self, **changed: str) -> dict:
        with tempfile.TemporaryDirectory() as directory:
            for relation, rows in (self.RELATIONS | changed).items():
                (Path(directory) / f"{relation}.csv").write_text(rows)
            return analyse.list_file(analyse.Relations(Path(directory)), {"partial": ["fallback mode"]}, b"")

    def test_list_file(self):
        self.assertEqual(self.join(), {
            "contract": {
                "partial": ["fallback mode", "referenced unreachable block 0x2bc", "lost edge at 0x22",
                            "lost edge at 0x4b0", "lost edge at block 0x2144b8",
                            "DELEGATECALL at 0x3b6 reached under no entry key",
                            "SSTORE at 0x514 reached under no entry key"],
                "unreferenced_unreachable_blocks": ["0x320", "0x384"],
                "diagnostics": ["dynamic internal call 0x37", "no selector variable"],
            },
            "entrypoints": {"0xaaaaaaaa": "foo(uint256)", "empty": None},
            "branches": [
                {"pc": "0xa", "kind": "fork", "feasible": {"0xaaaaaaaa": ["fallthrough"]}},
                {"pc": "0x14", "kind": "guard", "reverts_on": "fallthrough", "panic": ["0x11", "0x12"],
                 "feasible": {"empty": ["taken"]}},
                {"pc": "0x1e", "kind": "guard", "reverts_on": "taken", "reason": "no",
                 "feasible": {"0xaaaaaaaa": ["taken", "fallthrough"], "empty": ["taken"]}},
            ],
            "reads": [
                {"id": "read:mapping(mapping(0x2))[0:31]", "kind": "mapping",
                 "sites": [{"pc": "0x3e", "op": "SLOAD", "entrypoints": ["empty"]}], "writers": []},
                {"id": "read:slot(0x1)[0:31]", "kind": "slot",
                 "sites": [{"pc": "0x3c", "op": "SLOAD", "entrypoints": ["0xaaaaaaaa", "empty"]},
                           {"pc": "0x3d", "op": "SLOAD", "entrypoints": ["0xaaaaaaaa"]}],
                 "writers": [{"selector": "0xbbbbbbbb"},
                             {"selector": "0xcccccccc"}]},
                {"id": "read:unmodelled@0x3f", "kind": "unmodelled",
                 "sites": [{"pc": "0x3f", "op": "SLOAD", "entrypoints": ["empty"]}],
                 "writers": [{"selector": "0xbbbbbbbb"},
                             {"selector": "0xcccccccc"}, {"selector": "other"}]},
            ],
            "calls": [
                {"id": "call:0x50", "pc": "0x50", "op": "STATICCALL", "entrypoints": ["0xaaaaaaaa", "empty"],
                 "targets": ["0x" + "11" * 20], "unknown_from": [], "selector": "0x70a08231",
                 "signature": "balanceOf(address)", "forwards_input": False},
                {"id": "call:0x51", "pc": "0x51", "op": "CALL", "entrypoints": ["0xaaaaaaaa"],
                 "targets": ["0x" + "22" * 20, "0x" + "33" * 20, "unknown"],
                 "unknown_from": ["CALLDATALOAD", "read:slot(0x1)[0:31]"],
                 "selector": "0xa9059cbb", "signature": None, "forwards_input": False},
            ],
            "env": [
                {"id": "env:CALLER@0x55", "pc": "0x55", "op": "CALLER", "entrypoints": ["0xaaaaaaaa", "empty"]},
                {"id": "env:TIMESTAMP@0x56", "pc": "0x56", "op": "TIMESTAMP", "entrypoints": ["empty"]},
            ],
        })

    def test_reason_needs_every_copy_of_the_guard(self):
        one_copy = "0x1e\t0x1f\t36\t0x2\n0x1e\t0x1f\t68\t0x6e6f" + "00" * 30 + "\n"
        branches = self.join(GuardReasonWord=one_copy)["branches"]
        self.assertNotIn("reason", branches[2])

    def test_reason_needs_the_copies_to_agree(self):
        differing = (self.RELATIONS["GuardReasonWord"]
                     .replace("0x1fB0x9\t68\t0x6e6f", "0x1fB0x9\t68\t0x6e6e"))
        branches = self.join(GuardReasonWord=differing)["branches"]
        self.assertNotIn("reason", branches[2])

    def test_ambiguous_signature_is_not_named(self):
        both = "0xaaaaaaaa\tfoo(uint256)\n0xaaaaaaaa\tbar(address)\n"
        self.assertIsNone(self.join(KeySignature=both)["entrypoints"]["0xaaaaaaaa"])

    def test_no_public_functions_is_partial(self):
        self.assertIn("no public functions", self.join(Partial_NoPublicFunctions="()\n")["contract"]["partial"])

    def test_fatal_finding_writes_nothing(self):
        with self.assertRaises(analyse.Unusable) as raised:
            self.join(Fatal="reached JUMPI with no feasible edge\t0xaaaaaaaa 0x40c5\n")
        self.assertIn("reached JUMPI with no feasible edge: 0xaaaaaaaa 0x40c5", str(raised.exception))

    def test_missing_relation_is_an_error(self):
        with tempfile.TemporaryDirectory() as directory, self.assertRaises(SystemExit) as raised:
            analyse.list_file(analyse.Relations(Path(directory)), {"partial": []}, b"")
        self.assertIn("did not write the relation Fatal", str(raised.exception))


class FollowedCalls(unittest.TestCase):
    """The call tree over contracts whose analyses are written by hand.

    The root calls a pool from its input. The pool is a proxy: slot 0x5 holds the implementation. The
    implementation reads slot 0x1, which only the admin code writes, and the implementation reaches
    the admin code from its fallback, at a constant address."""

    ROOT, POOL, IMPLEMENTATION, ADMIN, ROUTER = ("0x" + digit * 40 for digit in "abcde")
    SWAP, SET_FEE = "0x6df0e4a8", "0x22222222"  # the first is the executor's swap(uint256,bytes,address)
    GET_TRANSFER_DATA, FUNDS_EXPECTED_ADDRESS, GET_CALLBACK_TRANSFER_DATA, HANDLE_CALLBACK = (
        "0xa5a38e98", "0xa44abc53", "0xee3dbf9b", "0x7003fdf4")

    def setUp(self):
        self.calls = {
            self.ROOT: [self.call(10, "CALL", ["CALLDATALOAD"], selector=self.SWAP)],
            self.POOL: [self.call(20, "DELEGATECALL", ["read:slot(0x5)[0:19]"], forwards=True)],
            self.IMPLEMENTATION: [], self.ADMIN: []}
        self.delegates = {
            self.ROOT: [], self.POOL: [self.call(20, "DELEGATECALL", ["read:slot(0x5)[0:19]"], forwards=True,
                                                 keys=[self.SWAP, "other"])],
            self.IMPLEMENTATION: [self.call(30, "DELEGATECALL", [], [self.ADMIN], forwards=True, keys=["other"])],
            self.ADMIN: []}
        self.reads = {self.IMPLEMENTATION: ["read:slot(0x1)[0:31]"]}
        self.writes = {self.ADMIN: [analyse.Write("slot(0x1)[0:3]", self.SET_FEE),
                                    analyse.Write("slot(0x2)[0:31]", "0x33333333")]}
        # The implementation's address, above it 12 bytes of another variable.
        self.slots = {(self.POOL, 5): int("0xff" + "00" * 11 + self.IMPLEMENTATION[2:], 16)}
        self.excluded, self.unusable, self.partial = set(), set(), {}
        for name, value in (("analyse", self.fake_analysis), ("fetch_code", lambda chain, address, block:
                             b"\x01" if address in self.calls else b""),
                            ("fetch_slot", lambda chain, address, slot, block: self.slots.get((address, slot), 0))):
            patch = mock.patch.object(analyse, name, value)
            patch.start()
            self.addCleanup(patch.stop)

    def call(self, pc: int, op: str, sources: list[str], constant: list[str] = [], selector: str | None = None,
             forwards: bool = False, keys: list[str] | None = None) -> dict:
        return {"pc": hex(pc), "op": op, "entrypoints": keys or [self.SWAP], "unknown_from": sources,
                "selector": selector, "forwards_input": forwards,
                "targets": constant + (["unknown"] if sources else [])}

    def fake_analysis(self, chain, address, block, code, keys) -> analyse.Analysis:
        if address in self.unusable:
            raise analyse.Unusable("no Gigahorse run completed")
        return analyse.Analysis(
            {"contract": {"partial": list(self.partial.get(address, [])), "diagnostics": []}, "calls": self.calls[address],
             "reads": [{"id": read, "kind": "slot", "writers": []} for read in self.reads.get(address, [])]},
            self.writes.get(address, []), self.delegates[address], b"\x01", "")

    def tree(self, *examples: analyse.Example) -> analyse.CallTree:
        tree = analyse.CallTree("ethereum", 1, self.ROOT, {self.ROOT: b"\x01"}, self.ROUTER,
                                {(self.ROOT, "0xa"): set(examples)} if examples else {}, self.excluded)
        tree.build()
        return tree

    def pool(self) -> analyse.Example:
        return analyse.Example(self.POOL, None, "example")

    def test_target_from_the_input_needs_an_example(self):
        tree = self.tree()
        self.assertEqual(list(tree.contracts), [self.ROOT])
        self.assertEqual(tree.missing, {f"{self.ROOT} call 0xa: CALL with a target from CALLDATALOAD"})

    def test_example_and_storage_slot_are_followed(self):
        tree = self.tree(self.pool())
        self.assertEqual(tree.missing, set())
        self.assertEqual({a: (c.keys, c.storages) for a, c in tree.contracts.items()}, {
            self.ROOT: ({self.SWAP, self.GET_TRANSFER_DATA, self.FUNDS_EXPECTED_ADDRESS}, {self.ROOT, self.ROUTER}),
            self.POOL: ({self.SWAP}, {self.POOL}),
            self.IMPLEMENTATION: ({self.SWAP}, {self.POOL})})

    def test_writer_in_code_no_swap_executes(self):
        listed = self.tree(self.pool()).list_of(self.IMPLEMENTATION)
        self.assertEqual(listed["reads"][0]["writers"], [
            {"selector": self.SET_FEE, "code": self.ADMIN}])
        self.assertEqual(listed["contract"]["partial"], [])

    def test_partial_analysis_of_code_without_a_list(self):
        self.partial = {self.ADMIN: ["lost edge at 9"], self.POOL: ["lost edge at 8"]}
        tree = self.tree(self.pool())
        self.assertEqual(tree.list_of(self.IMPLEMENTATION)["contract"]["partial"], [f"lost edge at 9 in {self.ADMIN}"])
        self.assertEqual(tree.list_of(self.POOL)["contract"]["partial"],
                         ["lost edge at 8", f"lost edge at 9 in {self.ADMIN}"])

    def test_hashed_slot_of_unknown_origin_makes_the_list_partial(self):
        # The implementation reads the hash, and the code behind it writes a mapping.
        self.reads = {self.IMPLEMENTATION: [f"read:slot(0x{'ab' * 32})[0:31]"]}
        self.writes = {self.ADMIN: [analyse.Write("mapping(0x3)[0:31]", self.SET_FEE)]}
        self.assertEqual(self.tree(self.pool()).list_of(self.IMPLEMENTATION)["contract"]["partial"],
                         [f"slot of unknown origin 0x{'ab' * 32}"])

    def test_excluded_delegate_makes_the_lists_partial(self):
        self.excluded = {self.ADMIN}
        tree = self.tree(self.pool())
        self.assertEqual(tree.list_of(self.IMPLEMENTATION)["contract"]["partial"],
                         ["writers behind DELEGATECALL at 0x1e not listed"])
        self.assertEqual(tree.list_of(self.POOL)["contract"]["partial"],
                         [f"writers behind DELEGATECALL at 0x1e of {self.IMPLEMENTATION} not listed"])
        self.assertEqual(tree.list_of(self.ROOT)["contract"]["partial"], [])

    def test_empty_slot_needs_an_example(self):
        self.slots = {}
        self.assertEqual(self.tree(self.pool()).missing,
                         {f"{self.POOL} call 0x14: DELEGATECALL with a target from read:slot(0x5)[0:19]"})

    def test_callback_enters_the_executor_through_the_router(self):
        # The implementation calls its caller, which is the caller of the pool: the router, on whose storage
        # the executor runs. The router queries the executor and runs it for the pool's call.
        self.calls[self.IMPLEMENTATION] = [self.call(40, "CALL", ["CALLER"], selector="0x44444444")]
        tree = self.tree(self.pool())
        self.assertEqual(tree.missing, set())
        self.assertEqual(tree.contracts[self.ROOT].entered, {
            self.ROUTER: {self.SWAP: {"unknown"}, self.HANDLE_CALLBACK: {self.POOL}},
            self.ROOT: {key: {self.ROUTER} for key in (
                self.GET_TRANSFER_DATA, self.FUNDS_EXPECTED_ADDRESS, self.GET_CALLBACK_TRANSFER_DATA)}})
        self.assertNotIn(self.ROUTER, tree.contracts)
        self.assertIn(f"    0x28 CALL         {self.ROUTER} 0x44444444 (caller, router)", tree.text().splitlines())

    def test_callback_with_a_selector_from_the_input(self):
        self.calls[self.IMPLEMENTATION] = [self.call(40, "CALL", ["CALLER"])]
        tree = self.tree(self.pool())
        self.assertEqual(tree.missing, set())
        self.assertIn(self.HANDLE_CALLBACK, tree.contracts[self.ROOT].keys)

    def test_callback_of_a_transaction_through_another_router(self):
        self.calls[self.POOL] = [self.call(40, "CALL", ["CALLER"], selector="0x44444444")]
        tree = analyse.CallTree("ethereum", 1, self.ROOT, {self.ROOT: b"\x01"}, self.ROUTER, {
            (self.ROOT, "0xa"): {self.pool()},
            (self.POOL, "0x28"): {analyse.Example(self.ADMIN, "0x44444444", "transaction")}}, set())
        tree.build()
        self.assertEqual(set(tree.contracts), {self.ROOT, self.POOL})

    def test_call_of_the_executor_to_the_router_is_no_callback(self):
        self.calls[self.ROOT] = [self.call(10, "STATICCALL", [], [self.ROUTER], selector="0x44444444")]
        self.assertNotIn(self.HANDLE_CALLBACK, self.tree().contracts[self.ROOT].keys)

    def test_storage_of_the_router_makes_the_list_partial(self):
        self.reads[self.ROOT] = ["read:slot(0x1)[0:31]"]
        self.assertEqual(self.tree(self.pool()).list_of(self.ROOT)["contract"]["partial"],
                         ["writers in the router not listed"])

    def test_code_entered_with_other_keys_on_its_own_storage(self):
        # The root runs the admin code on the router's storage for a swap, which calls the pool, and queries
        # the admin contract with a function that calls nothing. So the router is the pool's only caller.
        self.calls[self.ROOT] = [self.call(10, "DELEGATECALL", [], [self.ADMIN], selector=self.SWAP),
                                 self.call(11, "STATICCALL", [], [self.ADMIN], selector=self.SET_FEE)]
        self.calls[self.ADMIN] = [self.call(12, "CALL", [], [self.POOL], selector=self.SWAP, keys=[self.SWAP])]
        tree = self.tree()
        self.assertEqual(tree.contracts[self.ADMIN].entered, {
            self.ROUTER: {self.SWAP: {"unknown"}}, self.ADMIN: {self.SET_FEE: {self.ROUTER}}})
        self.assertEqual(tree.contracts[self.POOL].entered, {self.POOL: {self.SWAP: {self.ROUTER}}})

    def test_callback_goes_to_the_callers_of_its_function(self):
        # The root swaps with the pool, which calls back. The admin contract only queries the pool.
        query = "0x55555555"
        self.calls[self.ROOT].append(self.call(11, "CALL", [], [self.ADMIN], selector=self.SET_FEE))
        self.calls[self.ADMIN] = [self.call(12, "STATICCALL", [], [self.POOL], selector=query, keys=[self.SET_FEE])]
        self.calls[self.POOL][0]["entrypoints"] = [self.SWAP, query]
        self.calls[self.IMPLEMENTATION] = [self.call(40, "CALL", ["CALLER"], selector="0x44444444")]
        tree = self.tree(self.pool())
        self.assertEqual(tree.contracts[self.IMPLEMENTATION].entered,
                         {self.POOL: {self.SWAP: {self.ROUTER}, query: {self.ADMIN}}})
        self.assertEqual(tree.contracts[self.ADMIN].keys, {self.SET_FEE})
        self.assertIn(self.HANDLE_CALLBACK, tree.contracts[self.ROOT].keys)

    def test_delegatecall_with_another_selector_keeps_the_caller(self):
        # The pool runs the admin code with another function, which calls the caller of the pool.
        self.calls[self.POOL] = [self.call(20, "DELEGATECALL", [], [self.ADMIN], selector=self.SET_FEE)]
        self.calls[self.ADMIN] = [self.call(40, "CALL", ["CALLER"], selector="0x44444444", keys=[self.SET_FEE])]
        tree = self.tree(self.pool())
        self.assertEqual(tree.contracts[self.ADMIN].entered, {self.POOL: {self.SET_FEE: {self.ROUTER}}})
        self.assertEqual(tree.contracts[self.ROOT].entered[self.ROUTER][self.HANDLE_CALLBACK], {self.POOL})

    def test_caller_of_the_router_needs_an_example(self):
        self.calls[self.ROOT] = [self.call(50, "CALL", ["CALLER"], selector="0x44444444")]
        self.assertEqual(self.tree().missing, {f"{self.ROOT} call 0x32: CALL with a target from CALLER"})

    def test_code_run_on_the_storage_for_the_caller_is_open(self):
        # The pool runs its caller's code: another caller than the root can bring code that writes the storage.
        self.delegates[self.POOL] = [self.call(20, "DELEGATECALL", ["CALLER"], keys=[self.SWAP])]
        self.assertIn("writers behind DELEGATECALL at 0x14 not listed",
                      self.tree(self.pool()).list_of(self.POOL)["contract"]["partial"])

    def test_executed_call_adds_a_contract_to_the_ones_found_without_it(self):
        # The storage slot holds the implementation. A test also ran the admin code from there.
        tree = analyse.CallTree("ethereum", 1, self.ROOT, {self.ROOT: b"\x01"}, self.ROUTER, {
            (self.ROOT, "0xa"): {analyse.Example(self.POOL, self.SWAP, "coverage")},
            (self.POOL, "0x14"): {analyse.Example(self.ADMIN, self.SWAP, "coverage")}}, set())
        tree.build()
        self.assertEqual(set(tree.contracts), {self.ROOT, self.POOL, self.IMPLEMENTATION, self.ADMIN})
        self.assertEqual(tree.missing, set())

    def test_given_code_is_not_read_from_the_chain(self):
        analysed_codes = {}
        def analysis(chain, address, block, code, keys):
            analysed_codes[address] = code
            return self.fake_analysis(chain, address, block, code, keys)
        with mock.patch.object(analyse, "analyse", analysis):
            analyse.CallTree("ethereum", 1, self.ROOT, {self.ROOT: b"\x02", self.POOL: b"\x03"}, self.ROUTER,
                             {(self.ROOT, "0xa"): {self.pool()}}, set()).build()
        # fetch_code gives 0x01 for the rest.
        self.assertEqual(analysed_codes, {self.ROOT: b"\x02", self.POOL: b"\x03", self.IMPLEMENTATION: b"\x01",
                                          self.ADMIN: b"\x01"})

    def test_call_that_is_not_made(self):
        tree = self.tree(analyse.Example("none", None, "example"))
        self.assertEqual((list(tree.contracts), tree.missing), ([self.ROOT], set()))

    def test_unknown_selector_needs_an_example(self):
        self.calls[self.ROOT][0]["selector"] = None
        self.assertEqual(self.tree(self.pool()).missing,
                         {f"{self.ROOT} call 0xa: CALL with an unknown selector to {self.POOL}"})
        self.assertEqual(self.tree(analyse.Example(self.POOL, self.SWAP, "transaction")).missing, set())

    def test_input_shorter_than_a_selector_is_missing(self):
        self.calls[self.ROOT][0]["selector"] = None
        tree = self.tree(analyse.Example(self.POOL, "0x12ab", "transaction"))
        self.assertEqual(tree.missing, {
            f"{self.ROOT} call 0xa: CALL with the input 0x12ab to {self.POOL}, too short for an entry key"})
        self.assertEqual(list(tree.contracts), [self.ROOT])

    def test_failed_analysis_is_kept_apart(self):
        self.unusable = {self.ADMIN}
        tree = self.tree(self.pool())
        self.assertEqual(tree.failed, {self.ADMIN: "no Gigahorse run completed"})
        self.assertEqual(tree.list_of(self.IMPLEMENTATION)["contract"]["partial"],
                         [f"writers in {self.ADMIN} not listed"])


class Examples(unittest.TestCase):
    A, B = "0x" + "a" * 40, "0x" + "b" * 40

    def load(self, text: str):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "examples.yaml"
            path.write_text(text)
            return analyse.read_declaration(path, "base")

    def test_only_the_chain_is_read(self):
        swap, other_swap = "0x" + "1" * 64, "0x" + "2" * 64
        examples, transactions, excluded = self.load(
            f'examples:\n  base:\n    transactions: ["{swap}"]\n    calls:\n'
            f'      - {{ code: "{self.A}", call: 0x211, target: "{self.B}", key: "0x022c0d9f" }}\n'
            f'      - {{ code: "{self.A}", call: 0x212, target: none }}\n'
            f'  ethereum:\n    transactions: ["{other_swap}"]\n    calls:\n'
            f'      - {{ code: "{self.A}", call: 14, target: "{self.B}" }}\n'
            f'excluded:\n  base:\n    "{self.B}": token\n  ethereum:\n    "{self.A}": token\n')
        self.assertEqual(examples, {(self.A, "0x211"): {analyse.Example(self.B, "0x022c0d9f", "example")},
                                    (self.A, "0x212"): {analyse.Example("none", None, "example")}})
        self.assertEqual(transactions, [swap])
        self.assertEqual(excluded, {self.B})

    def test_malformed_example_is_an_error(self):
        for entry in ('{ code: "0x12", call: 1, target: none }', '{ call: 1, target: none }',
                      f'{{ code: "{self.A}", call: 1, target: none, selector: "0x022c0d9f" }}'):
            with self.subTest(entry), self.assertRaises(SystemExit):
                self.load(f"examples:\n  base:\n    calls:\n      - {entry}\n")

    def test_malformed_transaction_is_an_error(self):
        # Without quotes, YAML reads the hash as a number.
        for transaction in ('"0x12"', "0x" + "1" * 64):
            with self.subTest(transaction), self.assertRaisesRegex(SystemExit, "hash of a transaction in quotes"):
                self.load(f"examples:\n  base:\n    transactions: [{transaction}]\n")

    def test_unknown_kind_of_example_is_an_error(self):
        with self.assertRaisesRegex(SystemExit, "unknown field call in the examples of base"):
            self.load("examples:\n  base:\n    call: []\n")

    def coverage(self, chain: str):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "base.coverage.json"
            path.write_text(json.dumps({
                "chain": "base", "code": {self.A: "0x6001", self.B: "0x6002"},
                "calls": [{"code": self.A, "key": "0x1a019e37", "pc": "0x19d2", "op": "STATICCALL", "target": self.B,
                           "selector": "0xf36089ec", "count": 20},
                          {"code": self.A, "key": "empty", "pc": "0x19d2", "op": "STATICCALL", "target": self.B,
                           "selector": "empty", "count": 1}]}))
            return analyse.read_coverage(path, chain)

    def test_calls_and_code_of_a_range_run(self):
        calls, codes = self.coverage("base")
        self.assertEqual(calls, {(self.A, "0x19d2"): {analyse.Example(self.B, "0xf36089ec", "coverage"),
                                                      analyse.Example(self.B, "empty", "coverage")}})
        self.assertEqual(codes, {self.A: b"\x60\x01", self.B: b"\x60\x02"})

    def test_range_run_on_another_chain_is_an_error(self):
        with self.assertRaises(SystemExit) as raised:
            self.coverage("ethereum")
        self.assertIn("it is of base, not of ethereum", str(raised.exception))

    def test_calls_of_a_transaction(self):
        # A calls B, B delegates to C, and after both returned A calls B again without input and with 2 bytes.
        c = "0x" + "c" * 40
        root = {"to": self.A, "calls": [
            {"to": self.B, "input": "0x022c0d9f" + "00" * 32, "calls": [{"to": c, "input": "0x11111111"}]},
            {"to": self.B, "input": "0x"}, {"to": self.B, "input": "0x12ab"}]}
        def step(depth, pc, op, to="0x0"):
            return {"depth": depth, "pc": pc, "op": op, "stack": [to, "0x5208"]}
        steps = [step(1, 5, "CALL", self.B), step(2, 6, "DELEGATECALL", c), step(3, 0, "STOP"), step(2, 7, "STOP"),
                 step(1, 8, "CALL", self.B), step(2, 0, "STOP"), step(1, 9, "CALL", self.B), step(2, 0, "STOP"),
                 step(1, 10, "STOP")]
        with mock.patch.object(analyse, "rpc_url", lambda chain: "unused"), \
                mock.patch.object(analyse, "rpc", side_effect=[root, {"structLogs": steps}]):
            found = analyse.traced_calls("base", "0x01")
        self.assertEqual(found, {(self.A, "0x5"): {analyse.Example(self.B, "0x022c0d9f", "transaction")},
                                 (self.B, "0x6"): {analyse.Example(c, "0x11111111", "transaction")},
                                 (self.A, "0x8"): {analyse.Example(self.B, "empty", "transaction")},
                                 (self.A, "0x9"): {analyse.Example(self.B, "0x12ab", "transaction")}})


class CompiledClient(unittest.TestCase):
    """When the client is compiled; the compiler is replaced by one that writes a file."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.rules, self.cache = Path(directory.name) / "rules", Path(directory.name) / "cache"
        self.rules.mkdir()
        (self.rules / "a.dl").write_text("A(1).")
        self.compiled = 0
        for name, value in (("CLIENT_DIR", self.rules), ("CACHE_DIR", self.cache), ("compile_client", self.compile)):
            patch = mock.patch.object(analyse, name, value)
            patch.start()
            self.addCleanup(patch.stop)

    def compile(self):
        self.compiled += 1
        (self.cache / analyse.COMPILED_CLIENT).write_text(f"client {self.compiled}")

    def client(self) -> str:
        with analyse.compiled_client():
            return (self.cache / analyse.COMPILED_CLIENT).read_text()

    def test_compiled_once_for_the_same_rules(self):
        self.assertEqual([self.client(), self.client()], ["client 1", "client 1"])

    def test_changed_rules_replace_the_client(self):
        self.client()
        (self.rules / "a.dl").write_text("A(2).")
        self.assertEqual(self.client(), "client 2")

    def test_failed_compile_is_repeated(self):
        with mock.patch.object(analyse, "compile_client", side_effect=SystemExit), self.assertRaises(SystemExit):
            self.client()
        self.assertEqual(self.client(), "client 1")

    def test_two_analyses_hold_the_client_at_once(self):
        with analyse.compiled_client(), analyse.compiled_client():
            self.assertEqual(self.compiled, 1)


class CommandLine(unittest.TestCase):
    def run_analyse(self, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run([sys.executable, "-I", str(SKILL / "scripts" / "analyse.py"), *args],
                              capture_output=True, text=True)

    def test_empty_code_is_an_error(self):
        with tempfile.TemporaryDirectory() as directory:
            code = Path(directory) / "empty.hex"
            code.write_text("0x\n")
            run = self.run_analyse("--chain", "base", "--address", "0x" + "11" * 20, "--code", str(code),
                                   "--block", "1", "--out", directory)
            self.assertEqual(run.returncode, 1)
            self.assertIn("0x1111111111111111111111111111111111111111 has no code on base", run.stderr)
            self.assertEqual([p.name for p in Path(directory).iterdir()], ["empty.hex"])


if __name__ == "__main__":
    unittest.main()
