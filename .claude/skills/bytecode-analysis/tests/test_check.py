"""Tests of check.py over the hand-written files in check_fixtures/.

The fixtures describe one made-up protocol system, `example_system`, on base:

- `lists/` has the list files of three contracts: an executor (0xe1…) with one fork, one transient
  read and two calls, and two versions of a pool (0xa1…, 0xa2…) that differ in one constant, each
  with four branches, three reads, two calls and one environment read. Their program counters are invented; check.py never disassembles code.
- `coverage.json` is a passed run in which the router (0xf1…) entered the executor, the executor
  called two deployments of the pool (0xa1…, 0xa2…), and the pools called two tokens (0xc1…,
  0xc2…) and an oracle (0xd1…).
- `closed/`, `open/` and `unmeasured/` each hold a declaration and the summary check.py is
  expected to print for it: every item closed, a mix of open items and failing decisions, and
  every item closed without a run.

Each test copies the lists, the coverage file and the closed declaration to a temporary directory
and changes what it needs there.
"""

import contextlib
import io
import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts"))

import check  # noqa: E402
from skeleton import parse_hex, skeleton  # noqa: E402

FIXTURES = Path(__file__).resolve().parent / "check_fixtures"

ROUTER = "0xf1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1"
EXECUTOR = "0xe1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1"
POOL_A = "0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1"
POOL_B = "0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2"
TOKEN_X = "0xc1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1"
TOKEN_Y = "0xc2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2"
ORACLE = "0xd1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1"
STRANGER = "0x9999999999999999999999999999999999999999"

# Each skeleton is the output of `printf <hex> | xxd -r -p | sha256sum`, where <hex> is the
# fixture's bytecode with the PUSH32 operands zeroed by hand:
#   executor  6112345600, which has no PUSH32
#   pool      7f aa…aa 015b00 and 7f cc…cc 015b00 -> 7f 00…00 015b00
#   stranger  600100, which has no PUSH32
#   one zero byte (a STOP) -> 00
EXECUTOR_SKELETON = "0xa53324f05bb72c36c43c6c3af7951c703ce0a576df8a073b7ad431edabd659da"
POOL_SKELETON = "0x1bcacc8e11afbf0ce76e1326b4fa40b7ad941917b652defe7bda194f95518e8f"
STRANGER_SKELETON = "0xd9d2b45da1df86fca9ccdb7418e534296757b3c26b8f52a10c9d3a5da4812949"
STOP_SKELETON = "0x6e340b9cffb37a989ca544e6bb780a2c78901d3fb33738768511a30617afa01d"

HARNESS_TEST = "protocols/substreams/base-example/integration_test.tycho.yaml"
CLOSED = "- result: closed"


class CheckCase(unittest.TestCase):
    maxDiff = None

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        shutil.copytree(FIXTURES / "lists", self.dir / "lists")
        shutil.copy(FIXTURES / "coverage.json", self.dir / "coverage.json")
        self.use_declaration("closed")
        self.repo = self.make_repo("with-test", "example_system")

    def use_declaration(self, fixture: str):
        shutil.copy(FIXTURES / fixture / "example_system.yaml", self.dir / "example_system.yaml")

    def make_repo(self, name: str, protocol_system: str) -> Path:
        """A repository root whose only harness test file is of `protocol_system`."""
        repo = self.dir / name
        test_file = repo / HARNESS_TEST
        test_file.parent.mkdir(parents=True)
        test_file.write_text(f'substreams_yaml_path: ./base-example.yaml\nprotocol_system: "{protocol_system}"\ntests: []\n')
        return repo

    def check(self, coverage: bool | list[str] = True, repo: Path | None = None) -> tuple[int, str, str]:
        argv = ["--declaration", str(self.dir / "example_system.yaml"), "--lists", str(self.dir / "lists"),
                "--repo", str(repo or self.repo)]
        for file in ["coverage.json"] if coverage is True else coverage or []:
            argv += ["--coverage", str(self.dir / file)]
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = check.main(argv)
        return code, out.getvalue(), err.getvalue()

    def declare(self, passage: str, replacement: str):
        """Replace the one occurrence of `passage` in the declaration."""
        path = self.dir / "example_system.yaml"
        text = path.read_text()
        self.assertEqual(text.count(passage), 1, passage)
        path.write_text(text.replace(passage, replacement))

    def edit(self, file: str, change):
        """Apply `change` to the parsed JSON of a list or coverage file."""
        path = self.dir / file
        data = json.loads(path.read_text())
        change(data)
        path.write_text(json.dumps(data))

    def edit_pools(self, change):
        """Apply `change` to the lists of both versions of the pool."""
        self.edit(POOL_LIST, change)
        self.edit(POOL_B_LIST, change)

    def assert_open_item(self, line: str, result: str = "- result: open (0 alarms, 1 open item, 0 decision problems)"):
        code, out, _ = self.check()
        self.assertEqual(code, 1)
        self.assertIn(result, out.splitlines())
        self.assertIn(line, out.splitlines())

    def assert_input_error(self, message: str, coverage: bool = True):
        code, out, err = self.check(coverage)
        self.assertEqual(code, 2)
        self.assertEqual(out, "")
        self.assertEqual(err, f"check.py: error: {message}\n")


POOL_LIST = f"lists/base-{POOL_A}.json"
POOL_B_LIST = f"lists/base-{POOL_B}.json"
EXECUTOR_LIST = f"lists/base-{EXECUTOR}.json"


class FixtureTest(unittest.TestCase):
    def test_coverage_code_has_the_declared_skeletons(self):
        declaration = yaml.safe_load((FIXTURES / "closed/example_system.yaml").read_text())
        declared = {entry["name"]: entry["skeleton"] for entry in declaration["code"]}
        self.assertEqual(declared, {"executor": EXECUTOR_SKELETON, "pool": POOL_SKELETON})
        code = json.loads((FIXTURES / "coverage.json").read_text())["code"]
        self.assertEqual(skeleton(parse_hex(code[EXECUTOR])), EXECUTOR_SKELETON)
        self.assertEqual(skeleton(parse_hex(code[POOL_A])), POOL_SKELETON)
        self.assertEqual(skeleton(parse_hex(code[POOL_B])), POOL_SKELETON)
        for address in (ROUTER, TOKEN_X, TOKEN_Y, ORACLE):
            self.assertNotIn(skeleton(parse_hex(code[address])), (EXECUTOR_SKELETON, POOL_SKELETON))
        self.assertEqual(skeleton(parse_hex("0x600100")), STRANGER_SKELETON)
        self.assertEqual(skeleton(parse_hex("0x00")), STOP_SKELETON)


class SummaryTest(CheckCase):
    def test_every_item_closed(self):
        code, out, err = self.check()
        self.assertEqual(out, (FIXTURES / "closed/summary.md").read_text())
        self.assertEqual(err, "")
        self.assertEqual(code, 0)

    def test_open_items_failing_decisions_and_decision_problems(self):
        self.use_declaration("open")
        code, out, _ = self.check()
        self.assertEqual(out, (FIXTURES / "open/summary.md").read_text())
        self.assertEqual(code, 1)

    def test_closed_without_a_run(self):
        self.use_declaration("unmeasured")
        code, out, _ = self.check(coverage=False, repo=self.make_repo("without-test", "other_system"))
        self.assertEqual(out, (FIXTURES / "unmeasured/summary.md").read_text())
        self.assertEqual(code, 0)

    def test_coverage_file_is_used_when_no_harness_test_requires_it(self):
        code, out, _ = self.check(repo=self.make_repo("without-test", "other_system"))
        self.assertEqual(out, (FIXTURES / "closed/summary.md").read_text())
        self.assertEqual(code, 0)

    def test_diagnostics_and_unreachable_blocks_are_shown_and_open_nothing(self):
        def qualify(data):
            data["contract"]["diagnostics"] = ["dynamic internal call 1234", "no selector variable"]
            data["contract"]["unreferenced_unreachable_blocks"] = [10, 20, 30]

        self.edit_pools(qualify)
        code, out, _ = self.check()
        self.assertEqual(code, 0)
        lines = out.splitlines()
        after_counts = lines.index("- writers: 4 decided, 0 open") + 1
        self.assertEqual(lines[after_counts:after_counts + 3], [
            "- diagnostics: dynamic internal call 1234, no selector variable",
            "- unreferenced unreachable blocks: 3, for information",
            "",
        ])

    def make_partial(self, *reasons: str):
        self.edit_pools(lambda data: data["contract"].update(partial=list(reasons)))

    def test_every_reason_of_a_partial_list_is_open_until_accepted(self):
        read = "      - item: read:slot(0x7)\n        accepted: set once in the constructor\n"
        fallback = "      - item: partial:fallback mode\n        accepted: compared with the verified source\n"
        self.make_partial("fallback mode", "lost edge at 77")
        self.declare("      - item: read:slot(0x7)\n        constant: true\n", read + fallback)
        self.assert_open_item("- `partial:lost edge at 77` (code may be missing from the list): "
                              "closes with `accepted: <reason>`")
        self.declare(fallback, fallback + "      - item: partial:lost edge at 77\n        accepted: leads to view functions\n")
        code, out, _ = self.check()
        self.assertEqual(code, 0)
        self.assertIn("- partial list: 2 reasons accepted, 0 open", out.splitlines())
        self.assertIn("- `partial:fallback mode` (code may be missing from the list): "
                      "compared with the verified source", out.splitlines())

    def test_constant_is_refused_on_a_partial_list(self):
        self.make_partial("fallback mode")
        constant = "      - item: read:slot(0x7)\n        constant: true\n"
        self.declare(constant, constant + "      - item: partial:fallback mode\n        accepted: compared with the verified source\n")
        self.assert_open_item("- `read:slot(0x7)` (slot, read at pc 170, no writers): `constant: true` fails: "
                              "the list is partial, a writer may be missing from it")

    def test_unknown_fields_of_a_list_are_ignored(self):
        def extend(data):
            data["contract"]["analysed_by"] = "someone"
            data["calls"][0]["gas"] = "all"
            data["future"] = [1, 2]

        self.edit_pools(extend)
        code, out, _ = self.check()
        self.assertEqual(out, (FIXTURES / "closed/summary.md").read_text())
        self.assertEqual(code, 0)


class ExcludedTest(CheckCase):
    # The selectors are the output of `cast sig` for transfer(address,uint256),
    # transferFrom(address,address,uint256), approve(address,uint256), balanceOf(address),
    # allowance(address,address), totalSupply(), decimals(), symbol() and name().
    ERC20 = ["0xa9059cbb", "0x23b872dd", "0x095ea7b3", "0x70a08231", "0xdd62ed3e", "0x18160ddd", "0x313ce567",
             "0x95d89b41", "0x06fdde03"]

    def enter_token_y(self, keys: list[str]):
        def change(data):
            data["frames"] = [f for f in data["frames"] if f["code"] != TOKEN_Y]
            data["frames"] += [{"code": TOKEN_Y, "key": key, "count": 1} for key in keys]

        self.edit("coverage.json", change)

    def test_all_nine_erc20_selectors_are_standard(self):
        self.enter_token_y(self.ERC20)
        code, out, _ = self.check()
        self.assertEqual(code, 0)
        self.assertIn(
            f"- `{TOKEN_Y}` (traded token): entered with `0x06fdde03`, `0x095ea7b3`, `0x18160ddd`, "
            "`0x23b872dd`, `0x313ce567`, `0x70a08231`, `0x95d89b41`, `0xa9059cbb`, `0xdd62ed3e`; "
            "standard ERC-20 selectors only",
            out.splitlines(),
        )

    def test_another_selector_drops_the_note(self):
        # 0x40c10f19 is `cast sig "mint(address,uint256)"`.
        self.enter_token_y(["0xa9059cbb", "0x40c10f19"])
        code, out, _ = self.check()
        self.assertEqual(code, 0)
        self.assertIn(f"- `{TOKEN_Y}` (traded token): entered with `0x40c10f19`, `0xa9059cbb`", out.splitlines())

    def test_a_call_without_input_drops_the_note(self):
        self.enter_token_y(["empty"])
        _, out, _ = self.check()
        self.assertIn(f"- `{TOKEN_Y}` (traded token): entered with `empty`", out.splitlines())


class AlarmTest(CheckCase):
    def assert_alarms(self, alarms: list[str], result: str):
        code, out, _ = self.check()
        self.assertEqual(code, 1)
        lines = out.splitlines()
        self.assertEqual(lines[2], result)
        start = lines.index("## Alarms on base")
        self.assertLess(start, lines.index("## executor on base"))
        self.assertEqual(lines[start + 2:start + 2 + len(alarms) + 1], [*(f"- {a}" for a in alarms), ""])

    def test_executed_code_that_is_neither_declared_nor_excluded(self):
        def change(data):
            data["code"][STRANGER] = "0x600100"
            data["frames"].append({"code": STRANGER, "key": "0x12345678", "count": 1})
            data["edges"].append({"code": STRANGER, "key": "0x12345678", "pc": 3, "edge": "taken", "count": 1})

        self.edit("coverage.json", change)
        self.assert_alarms(
            [f"`{STRANGER}`: executed code with skeleton `{STRANGER_SKELETON}` is neither a declared code entry "
             "nor excluded on base, entered with `0x12345678`"],
            "- result: open (1 alarm, 0 open items, 0 decision problems)",
        )

    def test_exclusion_on_another_chain_does_not_cover_the_run(self):
        self.declare(f'{{ chain: base, address: "{ORACLE}"', f'{{ chain: ethereum, address: "{ORACLE}"')
        self.assert_alarms(
            ["`0xd1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1`: executed code with skeleton "
             "`0xfb416d7a09b37fd4338f71a6947a30f4465cd25cb917fe74a58aa9240257d668` is neither a declared code entry "
             "nor excluded on base, entered with `0xf36089ec`"],
            "- result: open (1 alarm, 1 open item, 0 decision problems)",
        )

    def test_executor_code_that_is_not_declared(self):
        def change(data):
            data["code"][EXECUTOR] = "0x00"

        self.edit("coverage.json", change)
        # The executor entry did not execute: its two branch edges and its `target` decision are open.
        self.assert_alarms(
            [f"`{EXECUTOR}`: the executor's code has skeleton `{STOP_SKELETON}`, which is not a declared code entry"],
            "- result: open (1 alarm, 3 open items, 0 decision problems)",
        )

    def test_excluding_the_executor_does_not_silence_the_alarm(self):
        def change(data):
            data["code"][EXECUTOR] = "0x00"

        self.edit("coverage.json", change)
        self.declare("excluded:\n", f'excluded:\n  - {{ chain: base, address: "{EXECUTOR}", reason: harness }}\n')
        code, out, _ = self.check()
        self.assertEqual(code, 1)
        self.assertIn(
            f"- `{EXECUTOR}`: the executor's code has skeleton `{STOP_SKELETON}`, which is not a declared code entry",
            out.splitlines(),
        )

    def test_other_harness_contracts_are_out_of_scope(self):
        def change(data):
            data["harness_contracts"][STRANGER] = "permit2"
            data["code"][STRANGER] = "0x600100"
            data["frames"].append({"code": STRANGER, "key": "0x12345678", "count": 1})

        self.edit("coverage.json", change)
        code, out, _ = self.check()
        self.assertEqual(code, 0)
        self.assertIn(CLOSED, out.splitlines())

    def test_frame_with_a_key_that_is_not_an_entrypoint(self):
        def change(data):
            data["frames"].append({"code": POOL_A, "key": "0xdeadbeef", "count": 2})
            data["edges"].append({"code": POOL_A, "key": "0xdeadbeef", "pc": 100, "edge": "taken", "count": 2})
            data["reads"].append({"code": POOL_A, "storage": POOL_A, "key": "0xdeadbeef", "pc": 150, "op": "SLOAD",
                                  "slot": "0x" + "00" * 32, "count": 2})
            data["calls"].append({"code": POOL_A, "key": "0xdeadbeef", "pc": 600, "op": "CALL", "target": TOKEN_X,
                                  "selector": "0xa9059cbb", "count": 2})

        self.edit("coverage.json", change)
        self.assert_alarms(
            [f"`pool` at `{POOL_A}`, key `0xdeadbeef`: not among the entry's entrypoints "
             "(2 frames, 1 edge, 1 read and 1 call executed under it)"],
            "- result: open (1 alarm, 0 open items, 0 decision problems)",
        )

    def test_frame_entered_with_fewer_than_four_bytes_of_input(self):
        def change(data):
            data["frames"].append({"code": POOL_B, "key": "0x12ab", "count": 1})

        self.edit("coverage.json", change)
        self.assert_alarms(
            [f"`pool` at `{POOL_B}`, key `0x12ab`: not among the entry's entrypoints "
             "(1 frame, 0 edges, 0 reads and 0 calls executed under it)"],
            "- result: open (1 alarm, 0 open items, 0 decision problems)",
        )

    def test_executed_call_that_is_not_a_listed_site(self):
        def change(data):
            # The list has the site at pc 500 for 0x1a019e37 only, and no site at pc 999.
            data["calls"].append({"code": POOL_B, "key": "0x2e1a7d4d", "pc": 500, "op": "STATICCALL",
                                  "target": ORACLE, "selector": "0xf36089ec", "count": 1})
            data["calls"].append({"code": POOL_A, "key": "0x1a019e37", "pc": 999, "op": "DELEGATECALL",
                                  "target": TOKEN_X, "selector": "empty", "count": 1})

        self.edit("coverage.json", change)
        self.assert_alarms(
            [f"`pool` at `{POOL_A}`, key `0x1a019e37`, pc 999: executed DELEGATECALL is not a listed call site for "
             "this key",
             f"`pool` at `{POOL_B}`, key `0x2e1a7d4d`, pc 500: executed STATICCALL is not a listed call site for "
             "this key"],
            "- result: open (2 alarms, 0 open items, 0 decision problems)",
        )

    def test_executed_edge_that_the_list_does_not_allow(self):
        def change(data):
            # The list has `taken` at pc 400 for 0x1a019e37 only, and no branch at pc 999.
            data["edges"].append({"code": POOL_B, "key": "0x2e1a7d4d", "pc": 400, "edge": "taken", "count": 1})
            data["edges"].append({"code": POOL_A, "key": "0x1a019e37", "pc": 999, "edge": "fallthrough", "count": 1})

        self.edit("coverage.json", change)
        self.assert_alarms(
            [f"`pool` at `{POOL_A}`, key `0x1a019e37`, pc 999: executed edge `fallthrough` of a JUMPI that is not a "
             "listed branch",
             f"`pool` at `{POOL_B}`, key `0x2e1a7d4d`, pc 400: executed edge `taken` is not feasible for this key"],
            "- result: open (2 alarms, 0 open items, 0 decision problems)",
        )

    def test_executed_read_that_is_not_a_listed_site(self):
        def change(data):
            # The list has the site at pc 150 for 0x1a019e37 only, and no site at pc 999.
            data["reads"].append({"code": POOL_B, "storage": POOL_B, "key": "0x2e1a7d4d", "pc": 150, "op": "SLOAD",
                                  "slot": "0x" + "00" * 32, "count": 1})
            data["reads"].append({"code": POOL_A, "storage": POOL_A, "key": "0x1a019e37", "pc": 999, "op": "TLOAD",
                                  "slot": "0x" + "00" * 32, "count": 1})

        self.edit("coverage.json", change)
        self.assert_alarms(
            [f"`pool` at `{POOL_A}`, key `0x1a019e37`, pc 999: executed TLOAD is not a site of any listed read for "
             "this key",
             f"`pool` at `{POOL_B}`, key `0x2e1a7d4d`, pc 150: executed SLOAD is not a site of any listed read for "
             "this key"],
            "- result: open (2 alarms, 0 open items, 0 decision problems)",
        )


class BranchDecisionTest(CheckCase):
    def test_edge_executed_only_at_a_second_deployment_is_closed(self):
        # `branch:400/fallthrough` and the read at pc 160 under 0x2e1a7d4d executed at 0xa2… only.
        def change(data):
            data["edges"] = [e for e in data["edges"] if e["code"] != POOL_B]

        self.edit("coverage.json", change)
        self.assert_open_item("- `branch:400/fallthrough` (fork): closes with a traced call that executes it or "
                              "`accepted: <reason>`")

    def test_accepted_without_text(self):
        self.declare("accepted: the simulation rejects a zero amount before a swap is encoded", 'accepted: " "')
        self.assert_open_item("- `branch:100/fallthrough` (guard, reverts on fallthrough with `Pool/zero-amount`): "
                              "`accepted` needs the reason as non-empty text")

    def test_decision_on_the_reverting_edge_of_a_panic_guard(self):
        self.declare("      - item: branch:300/fallthrough\n",
                     "      - item: branch:200/taken\n        accepted: cannot overflow\n"
                     "      - item: branch:300/fallthrough\n")
        code, out, _ = self.check()
        self.assertEqual(code, 1)
        lines = out.splitlines()
        self.assertIn("- result: open (0 alarms, 0 open items, 1 decision problem)", lines)
        self.assertEqual(lines[lines.index("### Decision problems") + 2],
                         "- `branch:200/taken`: the decision is not needed, the edge is the reverting edge of an "
                         "exempt panic guard")

    def panic_with(self, *codes: str):
        self.edit_pools(lambda data: data["branches"][1].update(panic=list(codes)))

    def test_panics_that_can_be_a_limit_are_open(self):
        for code, name in (("0x1", "assertion"), ("0x11", "overflow"), ("0x12", "division by zero"),
                           ("0x32", "array index")):
            with self.subTest(code):
                self.panic_with(code)
                self.assert_open_item(f"- `branch:200/taken` (guard, reverts on taken with `Panic({code})` ({name})): "
                                      "closes with a traced call that executes it or `accepted: <reason>`")

    def test_other_panics_are_exempt(self):
        for code in ("0x0", "0x21", "0x22", "0x31", "0x41", "0x51"):
            with self.subTest(code):
                self.panic_with(code)
                code, out, _ = self.check()
                self.assertEqual((code, out.splitlines()[2]), (0, CLOSED))

    def test_one_limit_among_several_panics_is_open(self):
        self.panic_with("0x41", "0x11")
        self.assert_open_item("- `branch:200/taken` (guard, reverts on taken with `Panic(0x41)` (memory allocation) or "
                              "`Panic(0x11)` (overflow)): closes with a traced call that executes it or "
                              "`accepted: <reason>`")

    def test_panic_the_analysis_could_not_read_is_open(self):
        self.panic_with("unknown")
        self.assert_open_item("- `branch:200/taken` (guard, reverts on taken with `Panic(unknown)` (not named)): "
                              "closes with a traced call that executes it or `accepted: <reason>`")

    def test_decision_on_an_executed_edge(self):
        self.declare("      - item: branch:300/fallthrough\n",
                     "      - item: branch:300/taken\n        accepted: never taken\n"
                     "      - item: branch:300/fallthrough\n")
        code, out, _ = self.check()
        self.assertEqual(code, 1)
        self.assertIn("- `branch:300/taken`: the decision is not needed, a traced call executed the edge",
                      out.splitlines())

    def test_decision_for_an_edge_that_is_not_feasible(self):
        # pc 10 is a branch of the executor, not of the pool.
        self.declare("      - item: branch:300/fallthrough\n",
                     "      - item: branch:10/taken\n        accepted: never taken\n"
                     "      - item: branch:300/fallthrough\n")
        code, out, _ = self.check()
        self.assertEqual(code, 1)
        self.assertIn("- `branch:10/taken`: the decision names an item that does not exist", out.splitlines())

    def test_second_decision_for_an_item(self):
        self.declare("      - item: branch:300/fallthrough\n        accepted: the executor passes a minimum of zero\n",
                     "      - item: branch:300/fallthrough\n        accepted: the executor passes a minimum of zero\n"
                     "      - item: branch:300/fallthrough\n        accepted: twice\n")
        code, out, _ = self.check()
        self.assertEqual(code, 1)
        lines = out.splitlines()
        self.assertIn("- `branch:300/fallthrough`: a second decision for the same item", lines)
        self.assertIn("- branch edges: 8 feasible, 5 executed, 1 panic-exempt, 2 accepted, 0 open, 2 ruled out by a constant", lines)


class ReadDecisionTest(CheckCase):
    def test_tracked_attribute_that_the_run_does_not_have(self):
        self.declare("tracked: attribute:pocket", "tracked: attribute:owner")
        self.assert_open_item("- `read:slot(0x1)[0:19]` (slot, read at pc 150, written by `0x03fa0d0b`): "
                              "`tracked: attribute:owner` fails: the run's `attributes` have no `owner`")

    def test_tracked_storage_of_an_account_that_is_not_indexed(self):
        def change(data):
            data["indexed_contracts"] = [POOL_A]

        self.edit("coverage.json", change)
        self.assert_open_item(f"- `read:mapping(0x2)` (mapping keyed by address, read at pc 160, written by `0x1a019e37`): "
                              f"`tracked: storage` fails: the read used the storage of `{POOL_B}`, which the run's "
                              "`indexed_contracts` lacks")

    def test_tracked_storage_without_a_traced_read(self):
        def change(data):
            data["reads"] = [r for r in data["reads"] if r["pc"] != 160]

        self.edit("coverage.json", change)
        self.assert_open_item("- `read:mapping(0x2)` (mapping keyed by address, read at pc 160, written by `0x1a019e37`): "
                              "`tracked: storage` fails: no traced call executed the read at pc 160")

    def test_tracked_with_another_value(self):
        self.declare("tracked: storage", "tracked: balances")
        self.assert_open_item("- `read:mapping(0x2)` (mapping keyed by address, read at pc 160, written by `0x1a019e37`): "
                              "`tracked: balances` fails: the value must be `storage` or `attribute:<name>`")

    def test_constant_on_a_read_with_a_writer(self):
        self.declare("tracked: attribute:pocket", "constant: true")
        self.assert_open_item("- `read:slot(0x1)[0:19]` (slot, read at pc 150, written by `0x03fa0d0b`): "
                              "`constant: true` fails: the read is written by `0x03fa0d0b`")

    def test_constant_false(self):
        self.declare("        constant: true\n      - item: call:500", "        constant: false\n      - item: call:500")
        self.assert_open_item("- `read:slot(0x7)` (slot, read at pc 170, no writers): `constant: false` fails: "
                              "the value must be `true`")

    def test_undecided_read(self):
        self.declare("      - item: read:slot(0x7)\n        constant: true\n", "")
        self.assert_open_item("- `read:slot(0x7)` (slot, read at pc 170, no writers): closes with "
                              "`tracked: attribute:<name>`, `tracked: storage`, `constant: true` or "
                              "`accepted: <reason>`")


class MappingKeyTest(CheckCase):
    """The hashes are the output of `cast keccak` for the 64 bytes named in each test."""

    ACCEPTED = "- `read:mapping(0x2)` (mapping keyed by address, read at pc 160, written by `0x1a019e37`): indexed"

    def test_more_than_three_keys_are_counted(self):
        # keccak(key . 2) for the keys 0x11, 0x22 and 0x33, each key and the slot padded to 32 bytes.
        hashes = {
            "11": "0xa4e0f4432e44d027a7b3f953940f096bca7a9bd910297cad2ba7c703c2b799d3",
            "22": "0x20b9f448bd756afc257978f9292eb690e01b69b27011d24a9e480dc936eddce6",
            "33": "0x00b80c4ff21059bea8fc1d75692dc11a282117d4df95e89684ca76663735d95b",
        }

        def change(data):
            for key, slot in hashes.items():
                data["hashes"].append({"hash": slot, "input": "0x" + key.rjust(64, "0") + "2".rjust(64, "0")})
                data["reads"].append({"code": POOL_A, "storage": POOL_A, "key": "0x1a019e37", "pc": 160,
                                      "op": "SLOAD", "slot": slot, "count": 1})

        self.edit("coverage.json", change)
        self.declare("tracked: storage", "accepted: indexed")
        code, out, _ = self.check()
        self.assertEqual(code, 0)
        lines = out.splitlines()
        self.assertEqual(lines[lines.index(self.ACCEPTED) + 1],
                         "  - traced mapping keys, as slot[key]: `0x2[0x0000000000000000000000000000000000000011]`, "
                         "`0x2[0x0000000000000000000000000000000000000022]`, "
                         "`0x2[0x0000000000000000000000000000000000000033]` and 2 more")

    def test_keys_of_a_nested_mapping(self):
        # The fixture records keccak(0xc1… . 3) and the hash of 7 with that hash, 0xcb37…614f.
        def change(data):
            for read in data["reads"]:
                if read["pc"] == 180:
                    read["slot"] = "0xcb37e4152537dacb785f96475d335c430bcf23e24d74c60f818d699e5c54614f"

        self.edit("coverage.json", change)
        code, out, _ = self.check()
        self.assertEqual(code, 0)
        lines = out.splitlines()
        accepted = ("- `read:mapping(mapping(0x3))+1` (mapping keyed by address then unknown, read at pc 180, written "
                    "by `empty`, `other`): an allowance that only a withdrawal spends")
        self.assertEqual(lines[lines.index(accepted) + 1],
                         f"  - traced mapping keys, as slot[key]: `0x3[{TOKEN_X}][0x7]`")

    def test_hash_of_32_bytes_is_not_a_mapping_slot(self):
        # The fixture records keccak(5), the hash of a single 32-byte word, as 0x036b…3db0.
        def change(data):
            data["reads"].append({"code": POOL_A, "storage": POOL_A, "key": "0x1a019e37", "pc": 160, "op": "SLOAD",
                                  "slot": "0x036b6384b5eca791c62761152d0c79bb0604c104a5fb6f4eb0703f3154bb3db0",
                                  "count": 1})

        self.edit("coverage.json", change)
        self.declare("tracked: storage", "accepted: indexed")
        code, out, _ = self.check()
        self.assertEqual(code, 0)
        lines = out.splitlines()
        self.assertEqual(lines[lines.index(self.ACCEPTED) + 1],
                         f"  - traced mapping keys, as slot[key]: `0x2[{TOKEN_X}]`, `0x2[{TOKEN_Y}]`")

    def test_slot_that_is_no_recorded_hash_shows_no_keys(self):
        def change(data):
            data["hashes"] = []

        self.edit("coverage.json", change)
        self.declare("tracked: storage", "accepted: indexed")
        code, out, _ = self.check()
        self.assertEqual(code, 0)
        lines = out.splitlines()
        self.assertTrue(lines[lines.index(self.ACCEPTED) + 1].startswith("- `read:mapping(mapping(0x3))+1`"))

    def test_decided_read_shows_no_keys(self):
        code, out, _ = self.check()
        self.assertEqual(code, 0)
        self.assertNotIn("traced mapping keys", out)


class CallDecisionTest(CheckCase):
    def test_target_entry_with_another_skeleton(self):
        self.declare("target: pool", "target: executor")
        self.assert_open_item(f"- `call:50` (CALL at pc 50, `swap(uint256)`, argument 0 from `read:transient.array(0x5, 4)`, traced to `{POOL_A}`, `{POOL_B}`): "
                              f"`target: executor` fails: the traced target `{POOL_A}` has the skeleton of the code "
                              "entry `pool`")

    def test_target_entry_that_is_not_declared(self):
        self.declare("target: pool", "target: vault")
        self.assert_open_item(f"- `call:50` (CALL at pc 50, `swap(uint256)`, argument 0 from `read:transient.array(0x5, 4)`, traced to `{POOL_A}`, `{POOL_B}`): "
                              "`target: vault` fails: no code entry is named `vault`")

    def test_target_excluded_reaching_a_contract_that_is_not_excluded(self):
        self.declare("target: pool", "target: excluded")
        self.assert_open_item(f"- `call:50` (CALL at pc 50, `swap(uint256)`, argument 0 from `read:transient.array(0x5, 4)`, traced to `{POOL_A}`, `{POOL_B}`): "
                              f"`target: excluded` fails: the traced target `{POOL_A}` is not an excluded contract "
                              "on base")

    def test_one_traced_target_outside_the_entry(self):
        def change(data):
            data["calls"].append({"code": EXECUTOR, "key": "0x01020304", "pc": 50, "op": "CALL", "target": TOKEN_X,
                                  "selector": "0xa9059cbb", "count": 1})

        self.edit("coverage.json", change)
        self.assert_open_item(f"- `call:50` (CALL at pc 50, `swap(uint256)`, argument 0 from `read:transient.array(0x5, 4)`, traced to `{POOL_A}`, `{POOL_B}`, "
                              f"`{TOKEN_X}`): `target: pool` fails: the traced target `{TOKEN_X}` has the skeleton "
                              "of no code entry")

    def test_target_on_a_site_with_no_traced_and_no_constant_target(self):
        self.declare("accepted: callback path that the encoder never selects", "target: pool")
        self.assert_open_item("- `call:60` (CALL at pc 60, not traced): `target: pool` fails: the site has neither a "
                              "traced target nor a constant target")

    def test_constant_target_closes_a_site_that_was_not_traced(self):
        def change(data):
            data["calls"] = [c for c in data["calls"] if c["pc"] != 500]

        self.edit("coverage.json", change)
        code, out, _ = self.check()
        self.assertEqual(code, 0)
        self.assertIn(CLOSED, out.splitlines())

    def test_constant_target_is_checked_next_to_the_traced_ones(self):
        def change(data):
            data["calls"][0]["target"] = "0xd2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2"

        self.edit_pools(change)
        self.assert_open_item(
            "- `call:500` (STATICCALL at pc 500, constant target `0xd2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2`, "
            f"`getConversionRate()`, traced to `{ORACLE}`): `target: excluded` fails: the constant target "
            "`0xd2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2` is not an excluded contract on base")

    def test_constant_target_of_a_variant_is_checked(self):
        def change(data):
            data["calls"][1]["variants"][1]["target"] = "0xd2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2"

        self.edit_pools(change)
        self.assert_open_item(
            f"- `call:600` (CALL at pc 600, `transfer(address,uint256)`, traced to `{TOKEN_X}`, `{TOKEN_Y}`): "
            "`target: excluded` fails: the constant target `0xd2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2` is not an "
            "excluded contract on base")

    def test_constant_target_of_a_variant_closes_a_site_that_was_not_traced(self):
        def change(data):
            data["calls"] = [c for c in data["calls"] if c["pc"] != 600]

        self.edit("coverage.json", change)
        code, out, _ = self.check()
        self.assertEqual(code, 0)
        self.assertIn(CLOSED, out.splitlines())

    def test_variant_with_a_selector_the_database_does_not_name(self):
        def change(data):
            data["calls"][1]["variants"][0]["signature"] = None

        self.edit_pools(change)
        self.use_declaration("open")
        _, out, _ = self.check()
        self.assertIn("  - entered at pc 520: no constant target, selector `0xa9059cbb`, argument 1 from "
                      "`read:mapping(0x2)`", out.splitlines())

    def test_key_listed_by_a_variant_only_is_a_key_of_the_site(self):
        # 0xa2… executed the call at pc 600 under 0x2e1a7d4d, which the variant entered at pc 540 lists.
        def change(data):
            data["calls"][1]["entrypoints"] = ["0x1a019e37"]

        self.edit_pools(change)
        code, out, _ = self.check()
        self.assertEqual(code, 0)
        self.assertIn(CLOSED, out.splitlines())

    def test_constant_target_whose_code_did_not_execute(self):
        def change(data):
            data["calls"][0]["target"] = "0xa3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3"

        self.edit(EXECUTOR_LIST, change)
        self.assert_open_item(
            "- `call:50` (CALL at pc 50, constant target `0xa3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3`, "
            f"`swap(uint256)`, argument 0 from `read:transient.array(0x5, 4)`, traced to `{POOL_A}`, `{POOL_B}`): `target: pool` fails: no code of the constant "
            "target `0xa3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3` executed in the run")


class DecisionShapeTest(CheckCase):
    ENV = "- `env:CALLER@140` (CALLER at pc 140, flows to call:600 argument 1): "
    ACCEPTED = "        accepted: the caller is the router, which holds the input tokens\n"

    def test_decision_without_a_decision_key(self):
        self.declare(self.ACCEPTED, "")
        self.assert_open_item(self.ENV + "the decision has no decision key; an item of kind `env` takes `accepted`")

    def test_decision_with_several_decision_keys(self):
        self.declare(self.ACCEPTED, self.ACCEPTED + "        constant: true\n")
        self.assert_open_item(self.ENV + "the decision has several decision keys (`accepted`, `constant`); exactly "
                              "one is needed")

    def test_decision_with_an_unknown_key(self):
        self.declare(self.ACCEPTED, "        acepted: the caller is the router\n")
        self.assert_open_item(self.ENV + "the decision has the unknown key `acepted`")

    def test_decision_key_of_another_kind_of_item(self):
        self.declare(self.ACCEPTED, "        constant: true\n")
        self.assert_open_item(self.ENV + "`constant` does not apply; an item of kind `env` takes `accepted`")

    def test_target_on_a_read(self):
        self.declare("tracked: storage", "target: excluded")
        self.assert_open_item("- `read:mapping(0x2)` (mapping keyed by address, read at pc 160, written by `0x1a019e37`): `target` "
                              "does not apply; an item of kind `read` takes `tracked`, `constant` or `accepted`")

    def test_undecided_writer(self):
        self.declare("      - item: writer:slot(0x1)[0:19]/0x03fa0d0b\n        accepted: indexed from the event the "
                     "setter emits\n", "")
        self.assert_open_item("- `writer:slot(0x1)[0:19]/0x03fa0d0b` (guarded by `CALLER == slot(0x0)[0:19]`): "
                              "closes with `accepted: <reason>`")

    def test_decision_for_a_writer_the_list_does_not_have(self):
        self.declare("writer:slot(0x1)[0:19]/0x03fa0d0b", "writer:slot(0x1)[0:19]/0x11111111")
        code, out, _ = self.check()
        self.assertEqual(code, 1)
        lines = out.splitlines()
        self.assertIn("- result: open (0 alarms, 1 open item, 1 decision problem)", lines)
        self.assertIn("- `writer:slot(0x1)[0:19]/0x11111111`: the decision names an item that does not exist", lines)


class CoverageRequirementTest(CheckCase):
    def test_required_coverage_file_is_missing(self):
        code, out, _ = self.check(coverage=False)
        self.assertEqual(code, 1)
        self.assertEqual(out, (
            "# Bytecode check: example_system\n"
            "\n"
            "- result: open (1 input problem, nothing else was checked)\n"
            "\n"
            "## Input problems\n"
            "\n"
            "- coverage: required for base, `protocols/substreams/base-example/integration_test.tycho.yaml` tests this "
            "protocol system; run the harness with `--coverage <file>` and pass the file to this check\n"
        ))

    def test_decisions_that_need_a_run_fail_without_one(self):
        code, out, _ = self.check(coverage=False, repo=self.make_repo("without-test", "other_system"))
        self.assertEqual(code, 1)
        lines = out.splitlines()
        self.assertEqual(lines[2:4], ["- result: open (0 alarms, 5 open items, 0 decision problems)",
                                      "- coverage on base: not measured, no harness test file"])
        needs_a_run = "needs a run: it is checked against a coverage file, and none was given"
        for line in (
            f"- `call:50` (CALL at pc 50, `swap(uint256)`, argument 0 from `read:transient.array(0x5, 4)`): `target: pool` {needs_a_run}",
            f"- `read:mapping(0x2)` (mapping keyed by address, read at pc 160, written by `0x1a019e37`): `tracked: storage` {needs_a_run}",
            "- `read:slot(0x1)[0:19]` (slot, read at pc 150, written by `0x03fa0d0b`): `tracked: attribute:pocket` "
            + needs_a_run,
            f"- `call:500` (STATICCALL at pc 500, constant target `{ORACLE}`, `getConversionRate()`): "
            f"`target: excluded` {needs_a_run}",
            f"- `call:600` (CALL at pc 600, `transfer(address,uint256)`): `target: excluded` {needs_a_run}",
        ):
            self.assertIn(line, lines)
        self.assertIn("- branch edges: 8 feasible, 1 panic-exempt, 2 accepted, 0 open, 5 not measured, 2 ruled out by a constant",
                      lines)

    def test_undecided_items_other_than_branches_are_open_without_a_run(self):
        self.use_declaration("unmeasured")
        self.declare("      - item: read:slot(0x7)\n        constant: true\n", "")
        self.declare("      - item: branch:300/fallthrough\n        accepted: the executor passes a minimum of zero\n", "")
        code, out, _ = self.check(coverage=False, repo=self.make_repo("without-test", "other_system"))
        self.assertEqual(code, 1)
        lines = out.splitlines()
        self.assertIn("- result: open (0 alarms, 1 open item, 0 decision problems)", lines)
        self.assertIn("- `read:slot(0x7)` (slot, read at pc 170, no writers): closes with `constant: true` or "
                      "`accepted: <reason>`", lines)
        self.assertIn("- branch edges: 8 feasible, 1 panic-exempt, 1 accepted, 0 open, 6 not measured, 2 ruled out by a constant",
                      lines)

    def test_failing_branch_decision_is_open_without_a_run(self):
        self.use_declaration("unmeasured")
        self.declare("accepted: the executor passes a minimum of zero", "constant: true")
        code, out, _ = self.check(coverage=False, repo=self.make_repo("without-test", "other_system"))
        self.assertEqual(code, 1)
        self.assertIn("- `branch:300/fallthrough` (guard, reverts on fallthrough with `Pool/amount-too-low`): "
                      "`constant` does not apply; an item of kind `branch` takes `accepted`", out.splitlines())

    def test_coverage_file_of_a_failed_run(self):
        def change(data):
            data["passed"] = False

        self.edit("coverage.json", change)
        code, out, _ = self.check()
        self.assertEqual(code, 1)
        self.assertEqual(out.splitlines()[2:], [
            "- result: open (1 input problem, nothing else was checked)",
            "",
            "## Input problems",
            "",
            "- coverage: `coverage.json` is of a failed run (`passed` is false)",
        ])

    def test_coverage_file_of_another_protocol_system(self):
        def change(data):
            data["protocol_system"] = "other_system"

        self.edit("coverage.json", change)
        code, out, _ = self.check()
        self.assertEqual(code, 1)
        self.assertEqual(out.splitlines()[6:], ["- coverage: `coverage.json` is of the protocol system `other_system`"])


class ChainsTest(CheckCase):
    """The executor and the pools on a second chain, arbitrum: the same code at the same addresses."""

    def setUp(self):
        super().setUp()
        for address in (EXECUTOR, POOL_A, POOL_B):
            text = (self.dir / f"lists/base-{address}.json").read_text()
            self.assertEqual(text.count('"chain": "base"'), 1)
            (self.dir / f"lists/arbitrum-{address}.json").write_text(
                text.replace('"chain": "base"', '"chain": "arbitrum"'))
        shutil.copy(self.dir / "coverage.json", self.dir / "arbitrum.json")
        self.edit("arbitrum.json", lambda data: data.update(chain="arbitrum"))
        excluded = "".join(f'  - {{ chain: arbitrum, address: "{a}", reason: outside }}\n'
                           for a in (TOKEN_X, TOKEN_Y, ORACLE))
        self.declare("excluded:\n", "excluded:\n" + excluded)
        self.both = ["coverage.json", "arbitrum.json"]

    def assert_open(self, result: str, *expected: str) -> list[str]:
        code, out, _ = self.check(self.both)
        self.assertEqual(code, 1)
        lines = out.splitlines()
        self.assertEqual(lines[2], result)
        for line in expected:
            self.assertIn(line, lines)
        return lines

    def without_edge(self, file: str, pc: int, edge: str):
        def change(data):
            kept = [e for e in data["edges"] if (e["pc"], e["edge"]) != (pc, edge)]
            self.assertLess(len(kept), len(data["edges"]))
            data["edges"] = kept

        self.edit(file, change)

    def test_every_chain_closed(self):
        code, out, _ = self.check(self.both)
        self.assertEqual(code, 0)
        lines = out.splitlines()
        self.assertEqual(lines[2:5], [CLOSED, "- coverage on arbitrum: 4 traces", "- coverage on base: 4 traces"])
        self.assertEqual([line for line in lines if line.startswith("## ")], [
            "## executor on arbitrum", "## pool on arbitrum", "## executor on base", "## pool on base",
            "## Excluded contracts on arbitrum", "## Excluded contracts on base", "## Excluded contracts on ethereum",
            "## Constants that differ between contracts with one skeleton"])

    def test_edge_executed_on_one_chain_is_open_on_the_other(self):
        self.without_edge("arbitrum.json", 400, "taken")
        lines = self.assert_open("- result: open (0 alarms, 1 open item, 0 decision problems)")
        item = lines.index("- `branch:400/taken` (fork): closes with a traced call that executes it or "
                           "`accepted: <reason>`")
        self.assertGreater(item, lines.index("## pool on arbitrum"))
        self.assertLess(item, lines.index("## executor on base"))

    def test_decision_that_only_one_chain_needs(self):
        self.without_edge("arbitrum.json", 400, "taken")
        self.declare("      - item: branch:300/fallthrough\n",
                     "      - item: branch:400/taken\n        accepted: a reason\n"
                     "      - item: branch:300/fallthrough\n")
        code, out, _ = self.check(self.both)
        self.assertEqual(code, 0)
        self.assertEqual(out.count("- `branch:400/taken` (fork): a reason"), 1)

    def test_decision_that_no_chain_needs(self):
        self.declare("      - item: branch:300/fallthrough\n",
                     "      - item: branch:400/taken\n        accepted: a reason\n"
                     "      - item: branch:300/fallthrough\n")
        self.assert_open("- result: open (0 alarms, 0 open items, 2 decision problems)",
                         "- `branch:400/taken`: the decision is not needed, a traced call executed the edge")

    def test_condition_that_holds_on_one_chain_only(self):
        self.edit("arbitrum.json", lambda data: data.update(attributes=["fee"]))
        self.assert_open("- result: open (0 alarms, 1 open item, 0 decision problems)",
                         "- `read:slot(0x1)[0:19]` (slot, read at pc 150, written by `0x03fa0d0b`): "
                         "`tracked: attribute:pocket` fails: the run's `attributes` have no `pocket`")

    def split_pool(self):
        """On arbitrum the pool is other code, 0x00, declared as an entry of its own that lists nothing."""
        self.declare("excluded:\n", f'  - name: pool-arbitrum\n    skeleton: "{STOP_SKELETON}"\n'
                     '    entrypoints: ["0x1a019e37", "0x2e1a7d4d"]\n'
                     "    decisions: []\nexcluded:\n")

        def other_list(data):
            # Code without a PUSH32 is its own skeleton.
            data["contract"].update(skeleton=STOP_SKELETON, code_hash=STOP_SKELETON, constants={})
            data.update(branches=[], reads=[], calls=[], env=[])

        def other_code(data):
            for pool in (POOL_A, POOL_B):
                data["code"][pool] = "0x00"
            for records in ("edges", "reads", "calls"):
                data[records] = [r for r in data[records] if r["code"] not in (POOL_A, POOL_B)]

        self.edit(f"lists/arbitrum-{POOL_A}.json", other_list)
        (self.dir / f"lists/arbitrum-{POOL_B}.json").unlink()
        self.edit("arbitrum.json", other_code)

    def test_target_that_differs_per_chain(self):
        self.split_pool()
        self.assert_open("- result: open (0 alarms, 1 open item, 0 decision problems)",
                         "- `call:50` (CALL at pc 50, `swap(uint256)`, argument 0 from `read:transient.array(0x5, 4)`, "
                         f"traced to `{POOL_A}`, `{POOL_B}`): `target: pool` fails: the traced target `{POOL_A}` has "
                         "the skeleton of the code entry `pool-arbitrum`")
        self.declare("target: pool", "target: [pool, pool-arbitrum]")
        code, out, _ = self.check(self.both)
        self.assertEqual((code, out.splitlines()[2]), (0, CLOSED))

    def test_target_list_with_a_name_that_is_not_declared(self):
        self.declare("target: pool", "target: [pool, vault]")
        self.assert_open("- result: open (0 alarms, 2 open items, 0 decision problems)",
                         "- `call:50` (CALL at pc 50, `swap(uint256)`, argument 0 from `read:transient.array(0x5, 4)`, "
                         f"traced to `{POOL_A}`, `{POOL_B}`): `target: [pool, vault]` fails: no code entry is named "
                         "`vault`")

    def test_code_listed_on_another_chain_only(self):
        (self.dir / f"lists/arbitrum-{EXECUTOR}.json").unlink()
        code, out, _ = self.check(self.both)
        self.assertEqual(code, 1)
        self.assertEqual(out.splitlines()[6:], [
            f"- `executor`: no list file for the version of the code executed on arbitrum at `{EXECUTOR}`; write one "
            "with `analyse.py` from the code in `arbitrum.json`"])

    def test_chain_with_a_harness_test_and_no_run(self):
        test_file = self.repo / "protocols/substreams/base-example/integration_test_arbitrum.tycho.yaml"
        test_file.write_text("substreams_yaml_path: ./test-arbitrum-example.yaml\nprotocol_system: example_system\n")
        code, out, _ = self.check()
        self.assertEqual(code, 1)
        self.assertEqual(out.splitlines()[6:], [
            "- coverage: required for arbitrum, "
            "`protocols/substreams/base-example/integration_test_arbitrum.tycho.yaml` tests this protocol system; run "
            "the harness with `--coverage <file>` and pass the file to this check"])

    def test_two_runs_on_one_chain(self):
        shutil.copy(self.dir / "coverage.json", self.dir / "again.json")
        code, out, _ = self.check(["coverage.json", "again.json"])
        self.assertEqual(code, 1)
        self.assertIn("- coverage: `coverage.json` and `again.json` are both of runs on base", out.splitlines())

    def test_manifest_names(self):
        self.assertEqual(check.manifest_chain("./substreams.yaml"), "ethereum")
        self.assertEqual(check.manifest_chain("./base-aero-cl.yaml"), "base")
        self.assertEqual(check.manifest_chain("./test-base-lunarbase.yaml"), "base")


class VersionsTest(CheckCase):
    """The pools 0xa1… and 0xa2… are two versions of one code: a change to one list is a change to one version."""

    CLOSES = "closes with a traced call that executes it or `accepted: <reason>`"

    def test_edge_only_the_second_version_allows(self):
        def change(data):
            data["branches"][3]["feasible"]["0x1a019e37"] = ["taken", "fallthrough"]

        self.edit("coverage.json", lambda data: data.update(edges=[e for e in data["edges"]
                                                                   if (e["code"], e["pc"]) != (POOL_B, 400)]))
        self.edit(POOL_LIST, lambda data: data["branches"][3]["feasible"].pop("0x2e1a7d4d"))
        self.edit(POOL_B_LIST, change)
        self.assert_open_item(f"- `branch:400/fallthrough` (fork): {self.CLOSES}")

    def test_edge_executed_on_a_version_that_does_not_allow_it(self):
        self.edit(POOL_LIST, lambda data: data["branches"][3]["feasible"].update({"0x1a019e37": ["fallthrough"]}))
        _, out, _ = self.check()
        self.assertIn(f"- `pool` at `{POOL_A}`, key `0x1a019e37`, pc 400: executed edge `taken` is not feasible for "
                      "this key", out.splitlines())

    def test_guard_of_one_version_only_is_a_fork(self):
        def change(data):
            data["branches"][1] = {"pc": 200, "kind": "fork", "feasible": data["branches"][1]["feasible"]}

        self.edit(POOL_B_LIST, change)
        self.assert_open_item(f"- `branch:200/taken` (fork): {self.CLOSES}")

    def test_constant_with_a_writer_in_one_version(self):
        def change(data):
            data["reads"][3]["writers"] = [{"selector": "0x11111111", "guard": None}]

        self.edit(POOL_B_LIST, change)
        self.assert_open_item(
            "- `read:slot(0x7)` (slot, read at pc 170, written by `0x11111111`): `constant: true` fails: the read is "
            "written by `0x11111111`", "- result: open (0 alarms, 2 open items, 0 decision problems)")

    def test_writer_guards_that_differ(self):
        self.edit(POOL_B_LIST, lambda data: data["reads"][0]["writers"][0].update(guard="CALLER == slot(0x9)"))
        _, out, _ = self.check()
        self.assertIn("(guarded by `CALLER == slot(0x0)[0:19] or CALLER == slot(0x9)`)", out)

    def test_writer_that_one_version_does_not_guard(self):
        self.edit(POOL_B_LIST, lambda data: data["reads"][0]["writers"][0].update(guard=None))
        _, out, _ = self.check()
        self.assertIn("- `writer:slot(0x1)[0:19]/0x03fa0d0b` (no caller check found): ", out)

    def test_read_of_another_slot_in_one_version(self):
        def change(data):
            data["reads"][3]["id"] = "read:slot(0x8)"

        self.edit(POOL_B_LIST, change)
        self.assert_open_item(
            "- `read:slot(0x8)` (slot, read at pc 170, no writers): closes with `tracked: attribute:<name>`, "
            "`tracked: storage`, `constant: true` or `accepted: <reason>`")

    def test_every_constant_target_is_checked(self):
        self.edit(POOL_B_LIST, lambda data: data["calls"][0].update(target=STRANGER))
        self.assert_open_item(
            f"- `call:500` (STATICCALL at pc 500, constant target `{STRANGER}` or `{ORACLE}`, "
            f"`getConversionRate()`, traced to `{ORACLE}`): `target: excluded` fails: the constant target "
            f"`{STRANGER}` is not an excluded contract on base")

    def test_executed_version_without_a_list(self):
        (self.dir / POOL_B_LIST).unlink()
        code, out, _ = self.check()
        self.assertEqual(code, 1)
        self.assertEqual(out.splitlines()[2:], [
            "- result: open (1 input problem, nothing else was checked)", "", "## Input problems", "",
            f"- `pool`: no list file for the version of the code executed on base at `{POOL_B}`; write one with "
            "`analyse.py` from the code in `coverage.json`"])

    def test_contracts_with_the_same_code_need_one_list(self):
        (self.dir / POOL_B_LIST).unlink()
        self.edit("coverage.json", lambda data: data["code"].update({POOL_B: data["code"][POOL_A]}))
        code, out, _ = self.check()
        self.assertEqual(code, 0)
        self.assertNotIn("## Constants that differ", out)

    def test_constants_that_differ_in_the_same_way_share_a_line(self):
        self.edit(POOL_LIST, lambda data: data["contract"].update(constants={"0": "0x01", "40": "0x01", "80": "0x05"}))
        self.edit(POOL_B_LIST, lambda data: data["contract"].update(constants={"0": "0x02", "40": "0x02", "80": "0x05"}))
        _, out, _ = self.check()
        self.assertEqual(out.splitlines()[-2:], [
            "", f"- `pool`, pc 0, 40: `0x1` at base `{POOL_A}`; `0x2` at base `{POOL_B}`"])


class InputsAgreeTest(CheckCase):
    def assert_input_problems(self, problems: list[str]):
        code, out, _ = self.check()
        self.assertEqual(code, 1)
        self.assertEqual(out.splitlines()[2:], [
            f"- result: open ({len(problems)} input problem{'s' if len(problems) > 1 else ''}, nothing else was "
            "checked)",
            "",
            "## Input problems",
            "",
            *(f"- {p}" for p in problems),
        ])

    def test_code_entry_without_a_list_file(self):
        self.declare("excluded:\n", f'  - name: vault\n    skeleton: "{STRANGER_SKELETON}"\n'
                     '    entrypoints: ["0x1a019e37"]\n    decisions: []\nexcluded:\n')
        self.assert_input_problems([f"`vault`: no list file has its skeleton `{STRANGER_SKELETON}`"])

    def test_list_file_of_no_code_entry(self):
        shutil.copy(self.dir / POOL_LIST, self.dir / f"lists/base-{STRANGER}.json")
        self.edit(f"lists/base-{STRANGER}.json",
                  lambda data: data["contract"].update(address=STRANGER, skeleton=STRANGER_SKELETON))
        self.assert_input_problems([f"`base-{STRANGER}.json`: no code entry of the declaration has its skeleton "
                                    f"`{STRANGER_SKELETON}`"])

    def test_list_file_with_other_entry_keys(self):
        self.declare('entrypoints: ["0x1a019e37", "0x2e1a7d4d"]', 'entrypoints: ["0x1a019e37", "empty"]')
        self.assert_input_problems([f"`pool`: entry keys differ; only in the declaration: `empty`; only in "
                                    f"`base-{pool}.json`: `0x2e1a7d4d`" for pool in (POOL_A, POOL_B)])

    def test_list_file_that_describes_another_contract(self):
        def change(data):
            data["contract"]["address"] = POOL_B

        self.edit(POOL_LIST, change)
        self.assert_input_problems([f"`base-{POOL_A}.json`: describes base `{POOL_B}`"])

    def test_two_code_entries_with_one_name(self):
        self.declare("  - name: pool", "  - name: executor")
        self.assert_input_problems(["declaration: 2 code entries have the name `executor`"])

    def test_two_code_entries_with_one_skeleton(self):
        self.declare("excluded:\n", f'  - name: pool-again\n    skeleton: "{POOL_SKELETON}"\n'
                     '    entrypoints: ["0x1a019e37", "0x2e1a7d4d"]\n    decisions: []\nexcluded:\n')
        code, out, _ = self.check()
        self.assertEqual(code, 1)
        self.assertIn(f"- declaration: 2 code entries have the skeleton `{POOL_SKELETON}`", out.splitlines())

    def test_code_entry_named_like_the_excluded_target(self):
        self.declare("  - name: pool", "  - name: excluded")
        self.assert_input_problems(["declaration: a code entry is named `excluded`, which `target:` reserves for the "
                                    "excluded contracts"])


class InputFormatTest(CheckCase):
    def test_unquoted_selector_in_the_declaration(self):
        # YAML reads an unquoted 0x01020304 as the integer 16909060.
        self.declare('entrypoints: ["0x01020304"]', "entrypoints: [0x01020304]")
        self.assert_input_error(
            f"{self.dir}/example_system.yaml: code[0].entrypoints[0]: expected an entry key (`empty` or a 4-byte "
            "selector) as a quoted lowercase hex string with 0x, found the integer 16909060")

    def test_uppercase_address_in_the_declaration(self):
        self.declare(f'{{ chain: base, address: "{TOKEN_X}"',
                     '{ chain: base, address: "0xC1C1C1C1C1C1C1C1C1C1C1C1C1C1C1C1C1C1C1C1"')
        self.assert_input_error(
            f"{self.dir}/example_system.yaml: excluded[0].address: expected a 20-byte address as a quoted "
            "lowercase hex string with 0x, found the text `0xC1C1C1C1C1C1C1C1C1C1C1C1C1C1C1C1C1C1C1C1`")

    def test_unknown_field_in_the_declaration(self):
        # A comma inside an unquoted value of a flow mapping starts another key.
        self.declare(f'{{ chain: base, address: "{TOKEN_X}", reason: traded token }}',
                     f'{{ chain: base, address: "{TOKEN_X}", reason: traded token, standard selectors only }}')
        self.assert_input_error(
            f"{self.dir}/example_system.yaml: excluded[0].standard selectors only: unknown field; the fields are "
            "chain, address, reason")

    def test_decision_without_an_item(self):
        self.declare("      - item: call:50\n        target: pool\n", "      - target: pool\n")
        self.assert_input_error(f"{self.dir}/example_system.yaml: code[0].decisions[1].item: missing")

    def test_missing_field_in_a_list(self):
        def change(data):
            del data["branches"][2]["feasible"]

        self.edit(POOL_LIST, change)
        self.assert_input_error(f"{self.dir}/{POOL_LIST}: branches[2].feasible: missing")

    def test_edge_name_in_a_list(self):
        def change(data):
            data["branches"][3]["feasible"]["0x2e1a7d4d"] = ["fall-through"]

        self.edit(POOL_LIST, change)
        self.assert_input_error(f"{self.dir}/{POOL_LIST}: branches[3].feasible.0x2e1a7d4d[0]: expected `taken` or "
                                "`fallthrough`, found the text `fall-through`")

    def test_feasible_key_that_is_not_an_entrypoint_of_the_list(self):
        def change(data):
            data["branches"][0]["feasible"]["0xdeadbeef"] = ["taken"]

        self.edit(POOL_LIST, change)
        self.assert_input_error(f"{self.dir}/{POOL_LIST}: branches[0].feasible.0xdeadbeef: not a key of `entrypoints`")

    def test_call_without_arguments_in_a_list(self):
        def change(data):
            del data["calls"][1]["variants"][2]["arguments"]

        self.edit(POOL_LIST, change)
        self.assert_input_error(f"{self.dir}/{POOL_LIST}: calls[1].variants[2].arguments: missing")

    def test_writer_key_in_a_list(self):
        def change(data):
            data["reads"][0]["writers"][0]["selector"] = "fallback"

        self.edit(POOL_LIST, change)
        self.assert_input_error(f"{self.dir}/{POOL_LIST}: reads[0].writers[0].selector: expected a writer key "
                                "(`empty`, `other` or a 4-byte selector) as a quoted lowercase hex string with 0x, "
                                "found the text `fallback`")

    def test_frame_key_of_half_a_byte(self):
        def change(data):
            data["frames"][0]["key"] = "0x12a"

        self.edit("coverage.json", change)
        self.assert_input_error(f"{self.dir}/coverage.json: frames[0].key: expected a frame key (`empty` or the first "
                                "one to four bytes of the input) as a quoted lowercase hex string with 0x, found the "
                                "text `0x12a`")

    def test_repeated_id_in_a_list(self):
        def change(data):
            data["env"].append(dict(data["env"][0]))

        self.edit(POOL_LIST, change)
        self.assert_input_error(f"{self.dir}/{POOL_LIST}: env: the id `env:CALLER@140` occurs 2 times")

    def test_repeated_branch_in_a_list(self):
        def change(data):
            data["branches"].append(dict(data["branches"][1]))

        self.edit(POOL_LIST, change)
        self.assert_input_error(f"{self.dir}/{POOL_LIST}: branches: the pc 200 occurs 2 times")

    def test_coverage_file_that_is_not_json(self):
        (self.dir / "coverage.json").write_text("{")
        code, out, err = self.check()
        self.assertEqual(code, 2)
        self.assertEqual(out, "")
        self.assertTrue(err.startswith(f"check.py: error: {self.dir}/coverage.json: not valid JSON: "), err)

    def test_coverage_record_of_code_that_the_file_does_not_hold(self):
        def change(data):
            data["edges"][1]["code"] = STRANGER

        self.edit("coverage.json", change)
        self.assert_input_error(f"{self.dir}/coverage.json: edges[1].code: `{STRANGER}` is not an address of `code`")

    def test_coverage_field_of_the_wrong_type(self):
        def change(data):
            data["passed"] = "yes"

        self.edit("coverage.json", change)
        self.assert_input_error(f"{self.dir}/coverage.json: passed: expected true or false, found the text `yes`")

    def test_coverage_code_that_is_not_hex(self):
        def change(data):
            data["code"][ROUTER] = "0x5b0"

        self.edit("coverage.json", change)
        self.assert_input_error(f"{self.dir}/coverage.json: code.{ROUTER}: expected runtime bytecode as hex")

    def test_missing_declaration(self):
        (self.dir / "example_system.yaml").unlink()
        self.assert_input_error(f"{self.dir}/example_system.yaml: No such file or directory")

    def test_missing_coverage_file(self):
        (self.dir / "coverage.json").unlink()
        self.assert_input_error(f"{self.dir}/coverage.json: No such file or directory")

    def test_lists_directory_that_does_not_exist(self):
        shutil.rmtree(self.dir / "lists")
        self.assert_input_error(f"{self.dir}/lists: not a directory")

    def test_repo_without_substreams(self):
        empty = self.dir / "empty"
        empty.mkdir()
        code, _, err = self.check(repo=empty)
        self.assertEqual(code, 2)
        self.assertEqual(err, f"check.py: error: {empty}: not a repository root, it has no protocols/substreams "
                              "directory\n")

    def test_missing_argument_is_a_usage_error(self):
        err = io.StringIO()
        with contextlib.redirect_stderr(err), self.assertRaises(SystemExit) as raised:
            check.main(["--declaration", str(self.dir / "example_system.yaml")])
        self.assertEqual(raised.exception.code, 2)
        self.assertIn("the following arguments are required: --lists", err.getvalue())


if __name__ == "__main__":
    unittest.main()
