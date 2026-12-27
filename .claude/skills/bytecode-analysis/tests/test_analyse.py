"""Tests of scripts/analyse.py on the bytecode under tests/fixtures.

The tests that decompile need Docker and the image `gigahorse/build_image.sh` builds; they are
skipped when the image is absent. Each fixture is the runtime bytecode of one deployed contract
(`<name>.hex`) with the branch edges that real transactions and synthetic calls executed in it
(`<name>.executed.json`: per entry key the list of `[pc, edge]`; `chain` and `address` say where
the code is deployed). The edges were recorded by stepping an EVM through each call, so they do
not depend on the decompiler or on the analysis. `jump_to_fallback.hex` has no recorded executions.

Run from the skill directory: python3 -I -m unittest discover -s tests -t tests -p 'test_analyse*.py'
"""

import functools
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SKILL = Path(__file__).resolve().parents[1]
FIXTURES = SKILL / "tests" / "fixtures"
sys.path.insert(0, str(SKILL / "scripts"))
import analyse  # noqa: E402

# The swap function of the psm3 fixture, swapExactIn(address,address,uint256,uint256,address,uint256).
SWAP_EXACT_IN = "0x1a019e37"
# setPocket(address) of the same contract.
SET_POCKET = "0x03fa0d0b"


def image_exists() -> bool:
    try:
        return subprocess.run(["docker", "image", "inspect", analyse.IMAGE], capture_output=True).returncode == 0
    except FileNotFoundError:
        return False


needs_image = unittest.skipUnless(
    image_exists(), f"needs Docker and the image {analyse.IMAGE}; build it with gigahorse/build_image.sh")


def executed(name: str) -> dict:
    return json.loads((FIXTURES / f"{name}.executed.json").read_text())


# Where the fixtures without recorded executions are deployed.
DEPLOYED = {"jump_to_fallback": ("base", "0x96386042b06da6886a0d815c56dc52f5500c3f5c")}


@functools.cache
def analysed(name: str, keys: tuple[str, ...]) -> dict:
    """The list file analyse.py writes for a fixture under the given entry keys."""
    if name in DEPLOYED:
        chain, address = DEPLOYED[name]
    else:
        chain, address = executed(name)["chain"], executed(name)["address"]
    with tempfile.TemporaryDirectory() as out:
        run = subprocess.run(
            [sys.executable, "-I", str(SKILL / "scripts" / "analyse.py"), "--chain", chain, "--address", address,
             "--code", str(FIXTURES / f"{name}.hex"), "--out", out, "--entry", *keys],
            capture_output=True, text=True)
        if run.returncode:
            raise AssertionError(f"analyse.py failed on {name}:\n{run.stderr}")
        return json.loads((Path(out) / f"{chain}-{address}.json").read_text())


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
        feasible = {branch["pc"]: branch["feasible"] for branch in listed["branches"]}
        missing = [(key, pc, edge) for key, edges in recorded["executed"].items() for pc, edge in edges
                   if edge not in feasible.get(pc, {}).get(key, [])]
        self.assertEqual(missing, [])

    def test_psm3(self):
        self.check("psm3")

    def test_univ2(self):
        self.check("univ2")

    def test_balv3vault(self):
        self.check("balv3vault")


@needs_image
class Psm3Swap(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.listed = analysed("psm3", (SWAP_EXACT_IN,))

    def test_contract_record(self):
        contract = self.listed["contract"]
        self.assertEqual(contract["gigahorse"], {"commit": "1b06cef82f0a29790e87f576eba6d6d793170d70",
                                                 "mode": "default", "context_depth": 20})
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
        branch = {b["pc"]: b for b in self.listed["branches"]}[2329]
        self.assertEqual(branch["reason"], "PSM3/invalid-amountIn")
        self.assertEqual(branch["reverts_on"], "fallthrough")

    def test_panic_codes_of_the_swap(self):
        # In the bytecode, pc 8044 falls through to a jump to 0x1f08 and pc 8059 to pc 8060. Both
        # places store 0x4e487b71 shifted to the top of word 0 and then a constant at 4, which is
        # `60 11` (overflow) at 0x1f08 and `60 12` (division by zero) at pc 8071.
        panics = {b["pc"]: (b["reverts_on"], b["panic"]) for b in self.listed["branches"] if "panic" in b}
        self.assertEqual(panics, {8044: ("fallthrough", ["0x11"]), 8059: ("fallthrough", ["0x12"])})

    def test_dispatcher_edges_are_decided_by_the_selector(self):
        # The dispatcher branches on the selector alone, so all 20 recorded calls with this
        # selector took the same edge at each of its JUMPIs, and no other edge is feasible. Read
        # off the bytecode: 25 is `calldatasize < 4`, 42 / 206 / 287 split the sorted selectors,
        # 298, 309 and 320 compare with 0x01e1d114, 0x03fa0d0b and 0x051f86b5, 331 with 0x1a019e37.
        feasible = {b["pc"]: b["feasible"][SWAP_EXACT_IN] for b in self.listed["branches"]}
        self.assertEqual({pc: edges for pc, edges in feasible.items() if 11 < pc < 400}, {
            25: ["fallthrough"], 42: ["taken"], 206: ["taken"], 287: ["fallthrough"], 298: ["fallthrough"],
            309: ["fallthrough"], 320: ["fallthrough"], 331: ["taken"]})
        # pc 11 tests the call value, which the selector does not decide.
        self.assertEqual(feasible[11], ["taken", "fallthrough"])

    def test_ruled_out_counts_the_edges_left_out(self):
        # The eight dispatcher JUMPIs of the test above each lose one edge to the selector.
        ruled_out = self.listed["contract"]["ruled_out"]
        self.assertEqual(list(ruled_out), [SWAP_EXACT_IN])
        self.assertGreaterEqual(ruled_out[SWAP_EXACT_IN], 8)
        left_out = sum(2 - len(b["feasible"][SWAP_EXACT_IN]) for b in self.listed["branches"])
        self.assertEqual(ruled_out[SWAP_EXACT_IN], left_out)

    def test_branches_are_those_of_the_swap(self):
        # The bytecode has 105 JUMPI opcodes (linear sweep). The recorded calls with this selector
        # executed 41 of them; the list has those and the two jumps to the invalid-asset revert no
        # recorded call reached (4690 and 4947, among the four counted above).
        pcs = [b["pc"] for b in self.listed["branches"]]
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
        # `pocket` is assigned in setPocket alone, which is `onlyOwner`: Ownable reverts unless
        # the caller is the owner.
        self.assertEqual(read["writers"], [{"selector": SET_POCKET, "guard": "CALLER == slot(0x0)[0:19]"}])

    def test_shares_is_a_mapping_keyed_by_an_address(self):
        # shares(address), selector 0xce7c2ac2, is the getter of the mapping. deposit
        # (0x8340f549) adds to shares[receiver] and withdraw (0xd9caed12) subtracts from
        # shares[msg.sender]; neither checks the caller against a stored or constant address.
        read, = analysed("psm3", ("0xce7c2ac2",))["reads"]
        self.assertEqual(read["id"], "read:mapping(0x3)")
        self.assertEqual(read["kind"], "mapping")
        self.assertEqual(read["keys"], ["address"])
        self.assertEqual(read["writers"], [{"selector": "0x8340f549", "guard": None},
                                           {"selector": "0xd9caed12", "guard": None}])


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
    # The JUMPs into safeTransferFrom from _pullAsset and from _pushAsset, and into safeTransfer.
    PULL, PUSH_FROM_POCKET, PUSH = 5645, 5789, 5809
    # The two immutables as they stand in the fixture's bytecode, each the operand of a PUSH32.
    RATE_PROVIDER = "0x65d946e533748a998b1f0e430803e39a6388f7a1"
    USDC = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913"
    # The selectors the bytecode pushes (PUSH4) before it builds each input.
    GET_CONVERSION_RATE = "0xf36089ec"
    TRANSFER_FROM = "0x23b872dd"
    TRANSFER = "0xa9059cbb"

    @classmethod
    def setUpClass(cls):
        cls.calls = {call["pc"]: call for call in analysed("psm3", (SWAP_EXACT_IN,))["calls"]}

    def test_fixture_holds_what_the_expectations_name(self):
        code = fixture_code("psm3")
        self.assertEqual([code[pc] for pc in self.STATICCALLS], [0xfa, 0xfa])
        self.assertEqual(code[self.CALL], 0xf1)
        self.assertEqual([code[pc] for pc in (self.PULL, self.PUSH_FROM_POCKET, self.PUSH)], [0x56] * 3)
        for address in (self.RATE_PROVIDER, self.USDC):
            self.assertTrue(bytes.fromhex("7f" + "00" * 12 + address[2:]) in code, address)
        for selector in (self.GET_CONVERSION_RATE, self.TRANSFER_FROM, self.TRANSFER):
            self.assertTrue(bytes.fromhex("63" + selector[2:]) in code, selector)

    def test_calls_of_the_swap(self):
        self.assertEqual(sorted(self.calls), [*self.STATICCALLS, self.CALL])

    def test_rate_provider_calls(self):
        for pc in self.STATICCALLS:
            self.assertEqual(self.calls[pc], {
                "id": f"call:{pc}", "pc": pc, "op": "STATICCALL", "entrypoints": [SWAP_EXACT_IN],
                "target": self.RATE_PROVIDER, "selector": self.GET_CONVERSION_RATE,
                "signature": "getConversionRate()", "arguments": []})

    def test_transfer_call_has_a_variant_per_calling_place(self):
        call = self.calls[self.CALL]
        self.assertEqual((call["id"], call["op"], call["entrypoints"]), ("call:7547", "CALL", [SWAP_EXACT_IN]))
        self.assertEqual([variant["site"] for variant in call["variants"]],
                         [self.PULL, self.PUSH_FROM_POCKET, self.PUSH])

    def test_transfer_from_the_pocket(self):
        # usdc.safeTransferFrom(pocket, receiver, amount): the token is the immutable, the first
        # argument the pocket, the receiver and the amount are arguments of the swap.
        variant = self.calls[self.CALL]["variants"][1]
        self.assertEqual(variant, {
            "site": self.PUSH_FROM_POCKET, "entrypoints": [SWAP_EXACT_IN], "target": self.USDC,
            "selector": self.TRANSFER_FROM, "signature": "transferFrom(address,address,uint256)",
            "arguments": ["read:slot(0x1)[0:19]"]})

    def test_transfers_of_the_swapped_asset(self):
        # The token is the asset the caller names. In the pull the sender is the caller and the
        # recipient is the pocket or the contract, so no argument is one storage read.
        pull, _, push = self.calls[self.CALL]["variants"]
        self.assertEqual(pull, {
            "site": self.PULL, "entrypoints": [SWAP_EXACT_IN], "target": None,
            "selector": self.TRANSFER_FROM, "signature": "transferFrom(address,address,uint256)",
            "arguments": []})
        self.assertEqual(push, {
            "site": self.PUSH, "entrypoints": [SWAP_EXACT_IN], "target": None,
            "selector": self.TRANSFER, "signature": "transfer(address,uint256)", "arguments": []})

    def test_call_itself_holds_what_the_variants_share(self):
        call = self.calls[self.CALL]
        self.assertEqual((call["target"], call["selector"], call["signature"], call["arguments"]),
                         (None, None, None, []))

    def test_arguments_name_listed_reads(self):
        listed = analysed("psm3", (SWAP_EXACT_IN,))
        read_ids = {read["id"] for read in listed["reads"]}
        for call in listed["calls"]:
            for record in [call, *call.get("variants", [])]:
                self.assertLessEqual({read for read in record["arguments"] if read}, read_ids)


@needs_image
class Psm3Env(unittest.TestCase):
    """Environment reads of the swap. The pcs are those of the opcodes in the fixture; what each
    value is used for is from the verified source."""

    # msg.sender in _pullAsset: IERC20(asset).safeTransferFrom(msg.sender, custodian, amount).
    PULL_CALLER = 5619
    # address(this) in _pushAsset's `pocket != address(this)`, and the JUMPI that tests it.
    PUSH_ADDRESS, PUSH_BRANCH = 5723, 5731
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
        self.assertEqual(code[self.PUSH_BRANCH], 0x57)
        self.assertEqual([code[pc] for pc in self.FORWARDED_GAS], [0x5a] * 3)

    def test_caller_is_the_sender_of_the_pull(self):
        item = self.env["env:CALLER@5619"]
        self.assertEqual((item["pc"], item["op"], item["entrypoints"]), (5619, "CALLER", [SWAP_EXACT_IN]))
        # `from` is the first argument of transferFrom.
        self.assertEqual(item["flows_to"], ["call:7547 argument 0"])

    def test_own_address_is_compared_with_the_pocket(self):
        self.assertEqual(self.env["env:ADDRESS@5723"]["flows_to"], ["branch:5731 condition"])

    def test_own_address_is_the_recipient_of_the_pull(self):
        # `to` is the second argument of transferFrom.
        self.assertEqual(self.env["env:ADDRESS@6410"]["flows_to"], ["call:7547 argument 1"])

    def test_gas_forwarded_to_a_call_is_left_out(self):
        self.assertEqual([item for item in self.env.values() if item["op"] == "GAS"], [])


@needs_image
class Univ2Flows(unittest.TestCase):
    """What the environment reads of sync() and transfer(address,uint256) reach in the univ2
    fixture. From the verified source of the pair:

        sync()      _update(IERC20(token0).balanceOf(address(this)),
                            IERC20(token1).balanceOf(address(this)), reserve0, reserve1)
        _update     blockTimestamp = uint32(block.timestamp % 2**32);
                    timeElapsed = blockTimestamp - blockTimestampLast;
                    if (timeElapsed > 0 && ...) {
                        price0CumulativeLast += ... * timeElapsed;
                        price1CumulativeLast += ... * timeElapsed;
                    }
                    ...; blockTimestampLast = blockTimestamp;
        transfer    _transfer(msg.sender, to, value), which starts with
                    balanceOf[from] = balanceOf[from].sub(value)

    Storage layout: `balanceOf` is the mapping at slot 1, `token0` is in slot 6, the reserves and
    `blockTimestampLast` share slot 8, the cumulative prices are slots 9 and 10."""

    SYNC = "0xfff6cae9"
    TRANSFER = "0xa9059cbb"
    # The TIMESTAMP of _update and its three SSTOREs, each after the PUSH1 of its slot.
    TIMESTAMP = 9088
    STORES = {9297: (9254, 0x09), 9361: (9318, 0x0a), 9554: (9363, 0x08)}
    # The CALLER of transfer and the first SSTORE of _transfer, behind a hash with slot 1.
    TRANSFER_CALLER, BALANCE_STORE = 6353, 9836
    # The ADDRESS stored 4 bytes into the input of the first balanceOf STATICCALL of sync.
    OWN_ADDRESS, BALANCE_OF_CALL = 7830, 7904

    @classmethod
    def setUpClass(cls):
        cls.listed = analysed("univ2", (cls.SYNC, cls.TRANSFER))
        cls.env = {item["id"]: item for item in cls.listed["env"]}

    def test_fixture_holds_what_the_expectations_name(self):
        code = fixture_code("univ2")
        self.assertEqual(code[self.TIMESTAMP], 0x42)
        for store, (push, slot) in self.STORES.items():
            self.assertEqual((code[store], code[push], code[push + 1]), (0x55, 0x60, slot))
        self.assertEqual((code[self.TRANSFER_CALLER], code[self.BALANCE_STORE]), (0x33, 0x55))
        # PUSH1 1, PUSH1 0x20, MSTORE: the mapping's slot goes into the hashed key.
        self.assertEqual(code[9823:9828], bytes.fromhex("6001602052"))
        self.assertEqual((code[self.OWN_ADDRESS], code[self.BALANCE_OF_CALL]), (0x30, 0xfa))
        # ADDRESS, PUSH1 4, DUP3, ADD, MSTORE.
        self.assertEqual(code[7830:7836], bytes.fromhex("306004820152"))
        self.assertEqual(code[7865:7870], bytes.fromhex("6370a08231"))

    def test_timestamp_reaches_the_three_stores_of_update(self):
        item = self.env["env:TIMESTAMP@9088"]
        self.assertEqual(item["entrypoints"], [self.SYNC])
        self.assertEqual([flow for flow in item["flows_to"] if flow.startswith("write:")],
                         ["write:9297 value", "write:9361 value", "write:9554 value"])

    def test_caller_is_the_key_of_the_balance_written(self):
        item = self.env["env:CALLER@6353"]
        self.assertEqual((item["entrypoints"], item["flows_to"]), ([self.TRANSFER], ["write:9836 key"]))

    def test_own_address_is_the_argument_of_the_balance_query(self):
        self.assertEqual(self.env["env:ADDRESS@7830"]["flows_to"], ["call:7904 argument 0"])
        call, = (call for call in self.listed["calls"] if call["pc"] == self.BALANCE_OF_CALL)
        # The token is a storage variable, so the code fixes the selector and not the target.
        self.assertEqual(call, {
            "id": "call:7904", "pc": 7904, "op": "STATICCALL", "entrypoints": [self.SYNC],
            "target": None, "selector": "0x70a08231", "signature": "balanceOf(address)", "arguments": []})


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
        self.assertIn("edge missing in the decompiler's graph 110 -> 483", listed["contract"]["diagnostics"])
        self.assertEqual([p for p in listed["contract"]["partial"] if p.startswith("lost edge")], [])
        self.assertIn(540, [b["pc"] for b in listed["branches"]])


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
        "List_Key": "0xaaaaaaaa\nempty\n",
        "List_KeySignature": "0xaaaaaaaa\tfoo(uint256)\n",
        "List_BranchEdge": "30\t0xaaaaaaaa\ttaken\n30\t0xaaaaaaaa\tfallthrough\n30\tempty\ttaken\n"
                           "10\t0xaaaaaaaa\tfallthrough\n20\tempty\ttaken\n",
        "List_Guard": "30\ttaken\n20\tfallthrough\n",
        "List_PanicGuard": "20\t0x11\n20\t0x12\n",
        # Guard 30 has two copies. Both revert with "no" (0x6e 0x6f).
        "List_GuardRevertTarget": "30\t0x1f\n30\t0x1fB0x9\n20\t0x15\n",
        "List_GuardReasonWord": "30\t0x1f\t36\t0x2\n30\t0x1f\t68\t0x6e6f" + "00" * 30 + "\n"
                                "30\t0x1fB0x9\t36\t0x2\n30\t0x1fB0x9\t68\t0x6e6f" + "00" * 30 + "\n",
        "Partial_NoPublicFunctions": "",
        "Partial_ReferencedUnreachableBlock": "700\n",
        "Partial_LostEdge": "block 0x2144b8\n1200\n34\n",
        "List_RuledOut": "empty\t1\n0xaaaaaaaa\t1\n",
        # slot(0x1) is read at two pcs. 0xbbbbbbbb writes it with two statements, both behind
        # check 40 and one also behind check 50; 0xcccccccc writes it with one unchecked statement.
        "List_ReadSite": "read:slot(0x1)\tslot\t60\tSLOAD\t0xaaaaaaaa\n"
                         "read:slot(0x1)\tslot\t60\tSLOAD\tempty\n"
                         "read:slot(0x1)\tslot\t61\tSLOAD\t0xaaaaaaaa\n"
                         "read:mapping(mapping(0x2))\tmapping\t62\tSLOAD\tempty\n"
                         "read:unmodelled@63\tunmodelled\t63\tTLOAD\tempty\n",
        "List_ReadKeyKind": "read:mapping(mapping(0x2))\t0\taddress\n"
                            "read:mapping(mapping(0x2))\t1\taddress\n"
                            "read:mapping(mapping(0x2))\t1\tunknown\n",
        "List_WriterStore": "read:slot(0x1)\t0xbbbbbbbb\t70\nread:slot(0x1)\t0xbbbbbbbb\t71\n"
                            "read:slot(0x1)\t0xcccccccc\t72\nread:unmodelled@63\tother\t73\n",
        "List_WriterStoreCheck": "read:slot(0x1)\t0xbbbbbbbb\t70\t40\nread:slot(0x1)\t0xbbbbbbbb\t71\t40\n"
                                 "read:slot(0x1)\t0xbbbbbbbb\t71\t50\n",
        "List_CallerCheck": "40\tCALLER == slot(0x0)[0:19]\n50\tCALLER == ADDRESS\n",
        # Call 80 is fixed. Call 81 sits in a function entered from 90 and 91 and in another way;
        # the three agree on the selector only, and 90 passes two reads as words 0 and 2.
        "List_Call": "80\tSTATICCALL\t0xaaaaaaaa\n80\tSTATICCALL\tempty\n81\tCALL\t0xaaaaaaaa\n",
        "List_CallValue": "80\ttarget\t0\t0x" + "11" * 20 + "\n80\tselector\t0\t0x70a08231\n"
                          "81\tselector\t0\t0xa9059cbb\n",
        "List_CallVariant": "81\tnone\t0xaaaaaaaa\n81\t91\t0xaaaaaaaa\n81\t90\t0xaaaaaaaa\n",
        "List_CallVariantValue": "81\t90\ttarget\t0\t0x" + "22" * 20 + "\n"
                                 "81\t90\tselector\t0\t0xa9059cbb\n"
                                 "81\t90\targument\t0\tread:slot(0x1)\n"
                                 "81\t90\targument\t2\tread:mapping(mapping(0x2))\n"
                                 "81\t91\tselector\t0\t0xa9059cbb\n"
                                 "81\tnone\tselector\t0\t0xa9059cbb\n",
        "List_SelectorSignature": "0x70a08231\tbalanceOf(address)\n"
                                  "0xa9059cbb\ttransfer(address,uint256)\n"
                                  "0xa9059cbb\tmany_msg_babbage(bytes1)\n",
        "List_Env": "85\tCALLER\t0xaaaaaaaa\n85\tCALLER\tempty\n86\tTIMESTAMP\tempty\n",
        "List_EnvFlow": "85\tCALLER\twrite:70 key\n85\tCALLER\tcall:81 argument 10\n"
                        "85\tCALLER\tcall:81 argument 2\n85\tCALLER\tbranch:30 condition\n"
                        "85\tCALLER\tcall:81 target\n85\tCALLER\tbranch:100 condition\n",
        "List_UnreferencedUnreachableBlock": "900\n800\n",
        "List_Diagnostic": "dynamic internal call\t55\nno selector variable\t\n",
    }

    def join(self, **changed: str) -> dict:
        with tempfile.TemporaryDirectory() as directory:
            for relation, rows in (self.RELATIONS | changed).items():
                (Path(directory) / f"{relation}.csv").write_text(rows)
            return analyse.list_file(analyse.Relations(Path(directory)), {"partial": ["fallback mode"]})

    def test_list_file(self):
        self.assertEqual(self.join(), {
            "contract": {
                "partial": ["fallback mode", "referenced unreachable block 700", "lost edge at 34",
                            "lost edge at 1200", "lost edge at block 0x2144b8"],
                "ruled_out": {"0xaaaaaaaa": 1, "empty": 1},
                "unreferenced_unreachable_blocks": [800, 900],
                "diagnostics": ["dynamic internal call 55", "no selector variable"],
            },
            "entrypoints": {"0xaaaaaaaa": "foo(uint256)", "empty": None},
            "branches": [
                {"pc": 10, "kind": "fork", "feasible": {"0xaaaaaaaa": ["fallthrough"]}},
                {"pc": 20, "kind": "guard", "reverts_on": "fallthrough", "panic": ["0x11", "0x12"],
                 "feasible": {"empty": ["taken"]}},
                {"pc": 30, "kind": "guard", "reverts_on": "taken", "reason": "no",
                 "feasible": {"0xaaaaaaaa": ["taken", "fallthrough"], "empty": ["taken"]}},
            ],
            "reads": [
                {"id": "read:mapping(mapping(0x2))", "kind": "mapping", "keys": ["address", None],
                 "sites": [{"pc": 62, "op": "SLOAD", "entrypoints": ["empty"]}], "writers": []},
                {"id": "read:slot(0x1)", "kind": "slot",
                 "sites": [{"pc": 60, "op": "SLOAD", "entrypoints": ["0xaaaaaaaa", "empty"]},
                           {"pc": 61, "op": "SLOAD", "entrypoints": ["0xaaaaaaaa"]}],
                 "writers": [{"selector": "0xbbbbbbbb", "guard": "CALLER == slot(0x0)[0:19]"},
                             {"selector": "0xcccccccc", "guard": None}]},
                {"id": "read:unmodelled@63", "kind": "unmodelled",
                 "sites": [{"pc": 63, "op": "TLOAD", "entrypoints": ["empty"]}],
                 "writers": [{"selector": "other", "guard": None}]},
            ],
            "calls": [
                {"id": "call:80", "pc": 80, "op": "STATICCALL", "entrypoints": ["0xaaaaaaaa", "empty"],
                 "target": "0x" + "11" * 20, "selector": "0x70a08231", "signature": "balanceOf(address)",
                 "arguments": []},
                {"id": "call:81", "pc": 81, "op": "CALL", "entrypoints": ["0xaaaaaaaa"],
                 "target": None, "selector": "0xa9059cbb", "signature": None, "arguments": [],
                 "variants": [
                     {"site": 90, "entrypoints": ["0xaaaaaaaa"], "target": "0x" + "22" * 20,
                      "selector": "0xa9059cbb", "signature": None,
                      "arguments": ["read:slot(0x1)", None, "read:mapping(mapping(0x2))"]},
                     {"site": 91, "entrypoints": ["0xaaaaaaaa"], "target": None,
                      "selector": "0xa9059cbb", "signature": None, "arguments": []},
                     {"site": None, "entrypoints": ["0xaaaaaaaa"], "target": None,
                      "selector": "0xa9059cbb", "signature": None, "arguments": []},
                 ]},
            ],
            "env": [
                {"id": "env:CALLER@85", "pc": 85, "op": "CALLER", "entrypoints": ["0xaaaaaaaa", "empty"],
                 "flows_to": ["branch:30 condition", "branch:100 condition", "call:81 argument 2",
                              "call:81 argument 10", "call:81 target", "write:70 key"]},
                {"id": "env:TIMESTAMP@86", "pc": 86, "op": "TIMESTAMP", "entrypoints": ["empty"],
                 "flows_to": []},
            ],
        })

    def test_writer_guarded_by_two_checks(self):
        both = self.RELATIONS["List_WriterStoreCheck"] + "read:slot(0x1)\t0xbbbbbbbb\t70\t50\n"
        writers = self.join(List_WriterStoreCheck=both)["reads"][1]["writers"]
        self.assertEqual(writers[0], {"selector": "0xbbbbbbbb",
                                      "guard": "CALLER == slot(0x0)[0:19] and CALLER == ADDRESS"})

    def test_reason_needs_every_copy_of_the_guard(self):
        one_copy = "30\t0x1f\t36\t0x2\n30\t0x1f\t68\t0x6e6f" + "00" * 30 + "\n"
        branches = self.join(List_GuardReasonWord=one_copy)["branches"]
        self.assertNotIn("reason", branches[2])

    def test_reason_needs_the_copies_to_agree(self):
        differing = (self.RELATIONS["List_GuardReasonWord"]
                     .replace("0x1fB0x9\t68\t0x6e6f", "0x1fB0x9\t68\t0x6e6e"))
        branches = self.join(List_GuardReasonWord=differing)["branches"]
        self.assertNotIn("reason", branches[2])

    def test_ambiguous_signature_is_not_named(self):
        both = "0xaaaaaaaa\tfoo(uint256)\n0xaaaaaaaa\tbar(address)\n"
        self.assertIsNone(self.join(List_KeySignature=both)["entrypoints"]["0xaaaaaaaa"])

    def test_no_public_functions_is_partial(self):
        self.assertIn("no public functions", self.join(Partial_NoPublicFunctions="()\n")["contract"]["partial"])

    def test_fatal_finding_writes_nothing(self):
        with self.assertRaises(SystemExit) as raised:
            self.join(Fatal="reached JUMPI with no feasible edge\t0xaaaaaaaa 0x40c5\n")
        self.assertIn("reached JUMPI with no feasible edge: 0xaaaaaaaa 0x40c5", str(raised.exception))

    def test_missing_relation_is_an_error(self):
        with tempfile.TemporaryDirectory() as directory, self.assertRaises(SystemExit) as raised:
            analyse.list_file(analyse.Relations(Path(directory)), {"partial": []})
        self.assertIn("did not write the relation Fatal", str(raised.exception))


@needs_image
class ContainerFiles(unittest.TestCase):
    def test_files_of_another_user_are_returned(self):
        with tempfile.TemporaryDirectory() as directory:
            subprocess.run(["docker", "run", "--rm", "-u", "0:0", "-v", f"{directory}:/analysis", "--entrypoint", "sh",
                            analyse.IMAGE, "-c", "mkdir -m 700 /analysis/d && touch /analysis/d/f && "
                            "ln -s /missing /analysis/d/link && chown -hR 1234:1234 /analysis/d"], check=True)
            written = Path(directory) / "d"
            self.assertNotEqual(written.stat().st_uid, os.getuid())
            analyse.CACHE_DIR.mkdir(parents=True, exist_ok=True)
            analyse.return_files(Path(directory))
            self.assertEqual({p.lstat().st_uid for p in (written, written / "f", written / "link")}, {os.getuid()})


class CommandLine(unittest.TestCase):
    def run_analyse(self, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run([sys.executable, "-I", str(SKILL / "scripts" / "analyse.py"), *args],
                              capture_output=True, text=True)

    def test_empty_code_is_an_error(self):
        with tempfile.TemporaryDirectory() as directory:
            code = Path(directory) / "empty.hex"
            code.write_text("0x\n")
            run = self.run_analyse("--chain", "base", "--address", "0x" + "11" * 20, "--code", str(code),
                                   "--entry", "empty", "--out", directory)
            self.assertEqual(run.returncode, 1)
            self.assertIn("0x1111111111111111111111111111111111111111 has no code on base", run.stderr)
            self.assertEqual([p.name for p in Path(directory).iterdir()], ["empty.hex"])

    def test_entry_key_is_checked(self):
        run = self.run_analyse("--chain", "base", "--address", "0x" + "11" * 20, "--code", "unused",
                               "--entry", "swap", "--out", "unused")
        self.assertEqual(run.returncode, 2)
        self.assertIn("expected a selector (0x and 8 hex digits) or `empty`, found swap", run.stderr)


if __name__ == "__main__":
    unittest.main()
