#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = ["pyyaml>=6,<7", "pycryptodome>=3.20,<4"]
# ///
"""Check a protocol system's bytecode declaration against the list files and the coverage files.

Reads the files `formats.md` defines: the committed declaration, one list file per version of
the declared code (written by `analyse.py`) and, for every chain the protocol system has a harness
test file for, the coverage file of a range run. Prints a Markdown summary to stdout that can be
pasted into a pull request description.

Contracts that share a skeleton are the same code with other 32-byte constants, and each set of
constants is a version. On one chain the versions of a code entry are checked together: what any
of them can do has to be executed on one of them or decided. Every chain is checked on its own,
what a run executed closes nothing on another chain. The decisions of a code entry apply on every
chain, and their conditions have to hold on each of them.

The checks, in order:

1. The inputs agree: every list file has the skeleton of a code entry, every code entry has a list
   file, entry names and skeletons are unique.
2. A coverage file is required for every chain of a harness test file of the protocol system
   (`<repo>/protocols/substreams/*/integration_test*.tycho.yaml`).
3. Every coverage file is of a passed run of this protocol system, one per chain, and every
   version of declared code it executed has a list file of that chain.
4. Alarms: what a run executed and the list of that version does not allow.
5. Every item of the lists is closed by the run or by a decision whose condition holds, and every
   decision names an item that is open without it on at least one chain. A call is closed when all
   its targets are declared or excluded.

usage:
  uv run --script check.py --declaration protocols/testing/bytecode/<protocol_system>.yaml
                           --lists <dir> [--coverage <file>]... [--repo <root>]

The protocol system is the declaration's file name. `--repo` defaults to the repository this script
is in.

exit codes: 0 nothing is open; 1 an alarm, an open item, a failed decision or inputs that do not
fit together; 2 a usage error or a malformed input file.
"""

import argparse
import collections
import dataclasses
import itertools
import json
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import NoReturn

import yaml
from Crypto.Hash import keccak

sys.path.insert(0, str(Path(__file__).resolve().parent))
from skeleton import code_hash, skeleton  # noqa: E402

REPO = Path(__file__).resolve().parents[4]
HARNESS_TESTS = "protocols/substreams/*/integration_test*.tycho.yaml"

EDGES = ("taken", "fallthrough")
ADDRESS = re.compile(r"0x[0-9a-f]{40}")
HASH = re.compile(r"0x[0-9a-f]{64}")
SELECTOR = re.compile(r"0x[0-9a-f]{8}")
# The key of an executed frame: the first bytes of its input, at most four.
FRAME_KEY = re.compile(r"0x(?:[0-9a-f]{2}){1,4}")
WORD = re.compile(r"0x[0-9a-f]{1,64}")
PC = re.compile(r"0x(0|[1-9a-f][0-9a-f]*)")
EMPTY_KEY = "empty"
# The writer key of a call whose selector the code compares against nothing.
OTHER_KEY = "other"
MAPPING_SLOT_INPUT = 64  # bytes hashed for the slot of a mapping value: the key, then the mapping's slot
SHOWN_MAPPING_KEYS = 3
EXECUTOR_ROLE = "executor"
UNKNOWN_TARGET = "unknown"
BYTE_RANGE = re.compile(r"\[[0-9]+:[0-9]+\]")
WHOLE_SLOT = "[0:31]"
SIGNATURE = re.compile(r"[A-Za-z_$][\w$]*\([\w$,()\[\]]*\)")
BRANCH_EDGE = re.compile(r"0x(0|[1-9a-f][0-9a-f]*)/(taken|fallthrough)")
STATE_DECISIONS = ("tracked", "constant", "accepted")
# Where the declaration takes the reason that closes an item, by the item's kind.
REASON_AT = {
    "partial": "a reason under `partial`",
    "branch": "`accepted: <reason>` under `branches`",
    "read": "`accepted: <reason>`",
    "transient": "a reason under `transient`",
    "call": "a reason under `calls`",
    "env": "a reason under `env`",
    "writer": "a reason under the slot's `writers`",
}
# The codes of Solidity's Panic(uint256). A check for one of the first kind can be a limit of the
# venue that a quote has to respect; one of the second kind says nothing about the swap.
PANICS = {"0x1": "assertion", "0x11": "overflow", "0x12": "division by zero", "0x32": "array index"}
EXEMPT_PANICS = {"0x0": "generic", "0x21": "enum conversion", "0x22": "storage encoding", "0x31": "pop from empty array",
                 "0x41": "memory allocation", "0x51": "uninitialised function pointer"}
ERC20_SELECTORS = {
    "0xa9059cbb",  # transfer(address,uint256)
    "0x23b872dd",  # transferFrom(address,address,uint256)
    "0x095ea7b3",  # approve(address,uint256)
    "0x70a08231",  # balanceOf(address)
    "0xdd62ed3e",  # allowance(address,address)
    "0x18160ddd",  # totalSupply()
    "0x313ce567",  # decimals()
    "0x95d89b41",  # symbol()
    "0x06fdde03",  # name()
}


class InputError(Exception):
    """A malformed input file; the message names the file and the field."""


class View:
    """A value of a parsed input file together with the file and the field it was found at."""

    def __init__(self, file: Path, name: str, value):
        self.file = file
        self.name = name
        self.value = value

    def fail(self, message: str) -> NoReturn:
        raise InputError(f"{self.file}: {self.name or 'document'}: {message}")

    def _mapping(self) -> dict:
        if not isinstance(self.value, dict):
            self.fail(f"expected a mapping, found {describe(self.value)}")
        return self.value

    def at(self, key: str) -> "View":
        if key not in self._mapping():
            View(self.file, join(self.name, key), None).fail("missing")
        return View(self.file, join(self.name, key), self.value[key])

    def find(self, key: str) -> "View | None":
        """The field `key`, or None when it is absent or null."""
        value = self._mapping().get(key)
        return None if value is None else View(self.file, join(self.name, key), value)

    def only(self, *keys: str):
        for key in self._mapping():
            if key not in keys:
                View(self.file, join(self.name, str(key)), None).fail(f"unknown field; the fields are {', '.join(keys)}")

    def each(self) -> list["View"]:
        if not isinstance(self.value, list):
            self.fail(f"expected a list, found {describe(self.value)}")
        return [View(self.file, f"{self.name}[{i}]", v) for i, v in enumerate(self.value)]

    def pairs(self) -> list[tuple[str, "View"]]:
        return [(str(k), View(self.file, join(self.name, str(k)), v)) for k, v in self._mapping().items()]

    def entries(self) -> list[tuple["View", "View"]]:
        """The keys and the values of a mapping, a key with the name of its value."""
        return [(View(self.file, join(self.name, str(k)), k), View(self.file, join(self.name, str(k)), v))
                for k, v in self._mapping().items()]

    def optional(self, key: str) -> list[tuple["View", "View"]]:
        """The entries of the mapping at `key`, none when it is absent."""
        found = self.find(key)
        return found.entries() if found else []

    def text(self) -> str:
        if not isinstance(self.value, str) or not self.value.strip():
            self.fail(f"expected non-empty text, found {describe(self.value)}")
        return self.value

    def integer(self) -> int:
        if not isinstance(self.value, int) or isinstance(self.value, bool):
            self.fail(f"expected an integer, found {describe(self.value)}")
        return self.value

    def flag(self) -> bool:
        if not isinstance(self.value, bool):
            self.fail(f"expected true or false, found {describe(self.value)}")
        return self.value

    def _hex(self, pattern: re.Pattern, what: str) -> str:
        if not isinstance(self.value, str) or not pattern.fullmatch(self.value):
            self.fail(f"expected {what} as a quoted lowercase hex string with 0x, found {describe(self.value)}")
        return self.value

    def address(self) -> str:
        return self._hex(ADDRESS, "a 20-byte address")

    def hash(self) -> str:
        return self._hex(HASH, "a 32-byte hash")

    def entry_key(self) -> str:
        if self.value == EMPTY_KEY:
            return EMPTY_KEY
        return self._hex(SELECTOR, f"an entry key (`{EMPTY_KEY}` or a 4-byte selector)")

    def selector(self) -> str:
        return self._hex(SELECTOR, "a 4-byte selector")

    def frame_key(self) -> str:
        if self.value == EMPTY_KEY:
            return EMPTY_KEY
        return self._hex(FRAME_KEY, f"a frame key (`{EMPTY_KEY}` or the first one to four bytes of the input)")

    def writer_key(self) -> str:
        if self.value in (EMPTY_KEY, OTHER_KEY):
            return self.value
        return self._hex(SELECTOR, f"a writer key (`{EMPTY_KEY}`, `{OTHER_KEY}` or a 4-byte selector)")

    def pc(self) -> int:
        return int(self._hex(PC, "a pc"), 16)

    def word(self) -> int:
        return int(self._hex(WORD, "a value of at most 32 bytes"), 16)

    def tracked(self) -> str:
        if self.value != "storage" and not re.fullmatch(r"attribute:.+", str(self.value)):
            self.fail(f"expected `storage` or `attribute:<name>`, found {describe(self.value)}")
        return self.value

    def true(self) -> bool:
        if self.value is not True:
            self.fail(f"expected true, found {describe(self.value)}")
        return True

    def byte_range(self) -> str:
        if not isinstance(self.value, str) or not BYTE_RANGE.fullmatch(self.value):
            self.fail(f"expected a byte range such as `\"[0:19]\"`, found {describe(self.value)}")
        return self.value

    def branch_edge(self) -> str:
        if not isinstance(self.value, str) or not BRANCH_EDGE.fullmatch(self.value):
            self.fail(f"expected an edge such as `0x64/taken`, found {describe(self.value)}")
        return self.value

    def edge(self) -> str:
        if self.value not in EDGES:
            self.fail(f"expected `taken` or `fallthrough`, found {describe(self.value)}")
        return self.value


def join(parent: str, key: str) -> str:
    return f"{parent}.{key}" if parent else key


def describe(value) -> str:
    if value is None:
        return "nothing"
    if isinstance(value, bool):
        return f"the boolean {str(value).lower()}"
    if isinstance(value, int):
        return f"the integer {value}"
    if isinstance(value, str):
        return f"the text `{value}`"
    return "a mapping" if isinstance(value, dict) else "a list" if isinstance(value, list) else repr(value)


# ---------------------------------------------------------------------------- declaration file


class UniqueKeyLoader(yaml.SafeLoader):
    """Refuses a mapping with a repeated key, of which YAML keeps the last value only."""

    def construct_mapping(self, node, deep=False):
        keys = [self.construct_object(key, deep=True) for key, _ in node.value]
        for (key_node, _), key in zip(node.value, keys):
            if keys.count(key) > 1:
                raise yaml.constructor.ConstructorError(None, None, f"the key `{key}` occurs more than once",
                                                        key_node.start_mark)
        return super().construct_mapping(node, deep)


@dataclass
class Decision:
    """What the declaration says about an item, or about the reads of a slot or their writers together."""

    item: str
    key: str  # accepted, tracked or constant
    value: str | bool
    signature: str | None = None  # of a writer that is declared with it


@dataclass
class CodeEntry:
    name: str
    skeleton: str
    decisions: list[Decision]


@dataclass
class Declaration:
    code: list[CodeEntry]
    excluded: dict[str, dict[str, str]]  # by chain, the reason by address

    def excluded_on(self, chain: str) -> dict[str, str]:
        return self.excluded.get(chain, {})


def selector_of(signature: str) -> str:
    return "0x" + keccak.new(digest_bits=256, data=signature.encode()).hexdigest()[:8]


def state_decisions(construct: str, slot: View) -> list[Decision]:
    """The decisions about a slot or another storage construct: a value for all its reads, or one per byte range."""
    slot.only(*STATE_DECISIONS, "writers")
    parse = {"tracked": View.tracked, "constant": View.true, "accepted": View.text}
    given = [(key, view) for key in STATE_DECISIONS if (view := slot.find(key))]
    if len(given) > 1 and not all(isinstance(view.value, dict) for _, view in given):
        slot.fail(f"{ticks([key for key, _ in given], ' and ')} need byte ranges, `\"[0:19]\": <value>`, "
                  "to stand next to each other")
    decisions = []
    for key, view in given:
        if isinstance(view.value, dict):
            decisions += [Decision(f"read:{construct}{part.byte_range()}", key, parse[key](value))
                          for part, value in view.entries()]
        else:
            decisions.append(Decision(f"read:{construct}", key, parse[key](view)))
    for writer, reason in slot.optional("writers"):
        signature = writer.value if isinstance(writer.value, str) and SIGNATURE.fullmatch(writer.value) else None
        selector = selector_of(signature) if signature else writer.writer_key()
        decisions.append(Decision(f"writer:{construct}/{selector}", "accepted", reason.text(), signature))
    return decisions


def load_declaration(path: Path) -> Declaration:
    try:
        root = View(path, "", yaml.load(path.read_text(), UniqueKeyLoader))
    except OSError as e:
        raise InputError(f"{path}: {e.strerror}") from e
    except yaml.YAMLError as e:
        raise InputError(f"{path}: not valid YAML: {e}") from e
    root.only("code", "excluded", "examples")  # analyse.py reads the examples

    code = []
    for entry in root.at("code").each():
        entry.only("name", "skeleton", "partial", "branches", "state", "transient", "calls", "env")
        decisions = [Decision(f"partial:{key.text()}", "accepted", reason.text())
                     for key, reason in entry.optional("partial")]
        branches = entry.find("branches")
        for group in branches.each() if branches else []:
            group.only("accepted", "items")
            reason = group.at("accepted").text()
            decisions += [Decision(f"branch:{edge.branch_edge()}", "accepted", reason)
                          for edge in group.at("items").each()]
        for construct, slot in entry.optional("state"):
            decisions += state_decisions(construct.text(), slot)
        decisions += [Decision(f"transient:{key.text()}", "accepted", reason.text())
                      for key, reason in entry.optional("transient")]
        decisions += [Decision(f"call:{key.pc():#x}", "accepted", reason.text())
                      for key, reason in entry.optional("calls")]
        decisions += [Decision(f"env:{key.text()}", "accepted", reason.text())
                      for key, reason in entry.optional("env")]
        code.append(CodeEntry(entry.at("name").text(), entry.at("skeleton").hash(), decisions))

    excluded = {chain: {address.address(): reason.text() for address, reason in contracts.entries()}
                for chain, contracts in root.at("excluded").pairs()}
    return Declaration(code, excluded)


# ----------------------------------------------------------------------------------- list file


@dataclass
class Branch:
    pc: int
    kind: str
    reverts_on: str | None
    # The codes of the panics behind the reverting edge, `unknown` for one the analysis could not read;
    # empty when the edge can revert with anything else.
    panic: list[str]
    reason: str | None
    feasible: dict[str, list[str]]
    source: str | None

    def exempt(self) -> bool:
        return bool(self.panic) and all(code in EXEMPT_PANICS for code in self.panic)


@dataclass
class Site:
    pc: int
    op: str
    entrypoints: list[str]
    source: str | None


@dataclass(frozen=True)
class Writer:
    selector: str
    code: str | None  # the contract whose code writes when it is another one, on the same storage


@dataclass
class Read:
    id: str
    kind: str
    sites: list[Site]
    writers: list[Writer]

    def transient(self) -> bool:
        return all(site.op == "TLOAD" for site in self.sites)

    def names(self) -> list[str]:
        """Its construct as the declaration names it: with its byte range, `[0:31]` when it has none, and without."""
        name = self.id.removeprefix("read:").removeprefix("transient.")
        construct = re.sub(BYTE_RANGE.pattern + "$", "", name)
        return [name, construct] if construct != name else [name, name + WHOLE_SLOT]


@dataclass
class Call:
    id: str
    pc: int
    op: str
    entrypoints: list[str]
    # The constant addresses the call can reach, and `unknown` when it can reach others.
    targets: list[str]
    selector: str | None
    signature: str | None
    source: str | None

    def constant_targets(self) -> list[str]:
        return [target for target in self.targets if target != UNKNOWN_TARGET]

    def describe(self) -> str:
        parts = []
        if constant := self.constant_targets():
            other = " or an unknown one" if UNKNOWN_TARGET in self.targets else ""
            parts.append(f"constant target {ticks(constant, ' or ')}{other}")
        return ", ".join(filter(None, [*parts, self.function()]))

    def function(self) -> str:
        return f"`{self.signature}`" if self.signature else f"selector `{self.selector}`" if self.selector else ""


@dataclass
class Env:
    id: str
    pc: int
    op: str
    source: str | None


@dataclass
class ListFile:
    chain: str
    address: str
    code_hash: str
    skeleton: str
    # What contracts with one skeleton can differ in, by pc: the operands of PUSH32 and the hash in the metadata.
    constants: dict[int, int]
    partial: list[str]
    diagnostics: list[str]
    unreferenced_unreachable_blocks: list[int]
    entrypoints: dict[str, str | None]  # the signature by entry key
    branches: list[Branch]
    reads: list[Read]
    calls: list[Call]
    env: list[Env]


def load_json(path: Path) -> View:
    try:
        return View(path, "", json.loads(path.read_text()))
    except OSError as e:
        raise InputError(f"{path}: {e.strerror}") from e
    except json.JSONDecodeError as e:
        raise InputError(f"{path}: not valid JSON: {e}") from e


def source_of(record: View) -> str | None:
    source = record.find("source")
    return source.text() if source else None


def load_list(path: Path) -> ListFile:
    root = load_json(path)
    contract = root.at("contract")
    entrypoints = {key.entry_key(): None if signature.value is None else signature.text()
                   for key, signature in root.at("entrypoints").entries()}

    branches = []
    for b in root.at("branches").each():
        kind = b.at("kind").text()
        if kind not in ("guard", "fork"):
            b.at("kind").fail(f"expected `guard` or `fork`, found `{kind}`")
        feasible = {}
        for key, edges in b.at("feasible").pairs():
            if key not in entrypoints:
                edges.fail("not a key of `entrypoints`")
            feasible[key] = [e.edge() for e in edges.each()]
        is_guard = kind == "guard"
        reason = b.find("reason")
        panic = b.find("panic")
        branches.append(Branch(
            pc=b.at("pc").pc(),
            kind=kind,
            reverts_on=b.at("reverts_on").edge() if is_guard else None,
            panic=[code.text() for code in panic.each()] if is_guard and panic else [],
            reason=reason.text() if reason else None,
            feasible=feasible,
            source=source_of(b),
        ))

    reads = []
    for r in root.at("reads").each():
        read_id = r.at("id").text()
        if not read_id.startswith("read:"):
            r.at("id").fail(f"expected an id starting with `read:`, found `{read_id}`")
        sites = [Site(s.at("pc").pc(), s.at("op").text(), [k.entry_key() for k in s.at("entrypoints").each()],
                      source_of(s))
                 for s in r.at("sites").each()]
        writers = []
        for w in r.at("writers").each():
            code = w.find("code")
            writers.append(Writer(w.at("selector").writer_key(), code.text() if code else None))
        reads.append(Read(read_id, r.at("kind").text(), sites, writers))

    calls = []
    for c in root.at("calls").each():
        keys = [k.entry_key() for k in c.at("entrypoints").each()]
        selector, signature = c.find("selector"), c.find("signature")
        calls.append(Call(
            c.at("id").text(), c.at("pc").pc(), c.at("op").text(), keys,
            targets=[UNKNOWN_TARGET if t.value == UNKNOWN_TARGET else t.address() for t in c.at("targets").each()],
            selector=selector.selector() if selector else None,
            signature=signature.text() if signature else None,
            source=source_of(c),
        ))

    env = [Env(e.at("id").text(), e.at("pc").pc(), e.at("op").text(), source_of(e)) for e in root.at("env").each()]

    for pc, count in collections.Counter(b.pc for b in branches).items():
        if count > 1:
            root.at("branches").fail(f"the pc {pc:#x} occurs {count} times")
    for kind, ids in (("reads", [r.id for r in reads]), ("calls", [c.id for c in calls]), ("env", [e.id for e in env])):
        for item_id, count in collections.Counter(ids).items():
            if count > 1:
                root.at(kind).fail(f"the id `{item_id}` occurs {count} times")

    return ListFile(
        chain=contract.at("chain").text(),
        address=contract.at("address").address(),
        code_hash=contract.at("code_hash").hash(),
        skeleton=contract.at("skeleton").hash(),
        constants={int(pc, 16): value.word() for pc, value in contract.at("constants").pairs()},
        partial=[reason.text() for reason in contract.at("partial").each()],
        diagnostics=[d.text() for d in contract.at("diagnostics").each()],
        unreferenced_unreachable_blocks=[pc.pc() for pc in contract.at("unreferenced_unreachable_blocks").each()],
        entrypoints=entrypoints,
        branches=branches,
        reads=reads,
        calls=calls,
        env=env,
    )


# --------------------------------------------------------------------- the versions of one code


def agreed(values: list):
    """The value all versions have, None when they differ."""
    return values[0] if all(value == values[0] for value in values) else None


def known_source(records) -> str | None:
    """The source line of the versions of one record: they share the code, and not each has to be verified."""
    return next((record.source for record in records if record.source), None)


def grouped(records, key) -> list[list]:
    groups = collections.defaultdict(list)
    for record in records:
        groups[key(record)].append(record)
    return list(groups.values())


def union(lists) -> list:
    return list(dict.fromkeys(value for values in lists for value in values))


def merge_versions(versions: list[ListFile]) -> ListFile:
    """What any version can do, as one list: the versions share every pc and differ in constants."""
    if len(versions) == 1:
        return versions[0]
    return dataclasses.replace(
        versions[0],
        partial=union(v.partial for v in versions),
        diagnostics=union(v.diagnostics for v in versions),
        unreferenced_unreachable_blocks=union(v.unreferenced_unreachable_blocks for v in versions),
        entrypoints={key: signature for v in versions for key, signature in v.entrypoints.items()},
        branches=[merge_branch(same) for same in grouped((b for v in versions for b in v.branches), lambda b: b.pc)],
        reads=[merge_read(same) for same in grouped((r for v in versions for r in v.reads), lambda r: r.id)],
        calls=[merge_call(same) for same in grouped((c for v in versions for c in v.calls), lambda c: c.id)],
        env=[dataclasses.replace(same[0], source=known_source(same))
             for same in grouped((e for v in versions for e in v.env), lambda e: e.id)],
    )


def merge_branch(same: list[Branch]) -> Branch:
    reverts_on = agreed([b.reverts_on for b in same])
    return Branch(
        pc=same[0].pc,
        # A guard in one version only is no guard: its other edge does not always revert.
        kind="guard" if reverts_on else "fork",
        reverts_on=reverts_on,
        panic=union(b.panic for b in same) if reverts_on and all(b.panic for b in same) else [],
        reason=agreed([b.reason for b in same]) if reverts_on else None,
        feasible={key: [edge for edge in EDGES if any(edge in b.feasible.get(key, []) for b in same)]
                  for key in union(b.feasible for b in same)},
        source=known_source(same),
    )


def merge_read(same: list[Read]) -> Read:
    return dataclasses.replace(
        same[0],
        sites=[Site(sites[0].pc, sites[0].op, union(s.entrypoints for s in sites), known_source(sites))
               for sites in grouped((s for r in same for s in r.sites), lambda s: s.pc)],
        writers=union(r.writers for r in same),
    )


def merge_call(same: list[Call]) -> Call:
    return dataclasses.replace(
        same[0],
        entrypoints=union(c.entrypoints for c in same),
        targets=sorted(union(c.targets for c in same)),
        selector=agreed([c.selector for c in same]),
        signature=agreed([c.signature for c in same]),
        source=known_source(same),
    )


# ------------------------------------------------------------------------------- coverage file


@dataclass
class Coverage:
    path: Path
    chain: str
    protocol_system: str
    passed: bool
    traces: int
    harness_contracts: dict[str, str]
    # Address of every contract whose code executed, mapped to that code and to its skeleton.
    code: dict[str, bytes]
    skeletons: dict[str, str]
    frames: list[tuple[str, str, int]]  # code, key, count
    edges: list[tuple[str, str, int, str]]  # code, key, pc, edge
    reads: list[tuple[str, str, int, str, str, int]]  # code, key, pc, op, storage, slot
    calls: list[tuple[str, str, int, str, str]]  # code, key, pc, op, target
    # Every recorded hash of a mapping value's slot, mapped to the mapping key and the slot hashed with it.
    mapping_slots: dict[int, tuple[int, int]]
    attributes: set[str]
    indexed_contracts: set[str]


def load_coverage(path: Path) -> Coverage:
    root = load_json(path)

    codes = {}
    for address, code in root.at("code").pairs():
        View(path, f"code.{address}", address).address()
        try:
            codes[address] = bytes.fromhex(code.text().removeprefix("0x"))
        except ValueError:
            code.fail("expected runtime bytecode as hex")

    def code_of(record: View) -> str:
        address = record.at("code").address()
        if address not in codes:
            record.at("code").fail(f"`{address}` is not an address of `code`")
        return address

    harness_contracts = {}
    for address, role in root.at("harness_contracts").pairs():
        View(path, f"harness_contracts.{address}", address).address()
        harness_contracts[address] = role.text()

    mapping_slots = {}
    for record in root.at("hashes").each():
        try:
            hashed = bytes.fromhex(record.at("input").text().removeprefix("0x"))
        except ValueError:
            record.at("input").fail("expected the hashed bytes as hex")
        if len(hashed) == MAPPING_SLOT_INPUT:
            half = MAPPING_SLOT_INPUT // 2
            mapping_slots[int(record.at("hash").hash(), 16)] = (int.from_bytes(hashed[:half]),
                                                                 int.from_bytes(hashed[half:]))

    return Coverage(
        path=path,
        chain=root.at("chain").text(),
        protocol_system=root.at("protocol_system").text(),
        passed=root.at("passed").flag(),
        traces=root.at("traces").integer(),
        harness_contracts=harness_contracts,
        code=codes,
        skeletons={address: skeleton(code) for address, code in codes.items()},
        frames=[(code_of(f), f.at("key").frame_key(), f.at("count").integer()) for f in root.at("frames").each()],
        edges=[(code_of(e), e.at("key").frame_key(), e.at("pc").pc(), e.at("edge").edge())
               for e in root.at("edges").each()],
        reads=[(code_of(r), r.at("key").frame_key(), r.at("pc").pc(), r.at("op").text(),
                r.at("storage").address(), r.at("slot").word()) for r in root.at("reads").each()],
        calls=[(code_of(c), c.at("key").frame_key(), c.at("pc").pc(), c.at("op").text(),
                c.at("target").address()) for c in root.at("calls").each()],
        mapping_slots=mapping_slots,
        attributes={a.text() for a in root.at("attributes").each()},
        indexed_contracts={a.address() for a in root.at("indexed_contracts").each()},
    )


# ---------------------------------------------------------------------- checks 1 to 3: the inputs


# The list files of one entry, one per version of its code or more, by chain and entry name.
Lists = dict[str, dict[str, list[ListFile]]]


def match_lists(declaration: Declaration, lists_dir: Path, problems: list[str]) -> Lists:
    """The list files of every code entry; what does not fit goes to `problems`."""
    if not lists_dir.is_dir():
        raise InputError(f"{lists_dir}: not a directory")

    for what, values in (("name", [e.name for e in declaration.code]),
                         ("skeleton", [e.skeleton for e in declaration.code])):
        for value, count in sorted(collections.Counter(values).items()):
            if count > 1:
                problems.append(f"declaration: {count} code entries have the {what} `{value}`")

    lists: Lists = collections.defaultdict(lambda: collections.defaultdict(list))
    by_skeleton = {entry.skeleton: entry for entry in declaration.code}
    for path in sorted(lists_dir.glob("*.json")):
        found = load_list(path)
        if path.name != f"{found.chain}-{found.address}.json":
            problems.append(f"`{path.name}`: describes {found.chain} `{found.address}`")
        entry = by_skeleton.get(found.skeleton)
        if entry is None:
            problems.append(f"`{path.name}`: no code entry of the declaration has its skeleton `{found.skeleton}`")
            continue
        lists[found.chain][entry.name].append(found)
    return lists


def unlisted_versions(declaration: Declaration, lists: Lists, coverage: Coverage) -> list[str]:
    """A problem per version of declared code that the run executed and no list file of its chain describes."""
    problems = []
    for entry in declaration.code:
        listed = {found.code_hash for found in lists[coverage.chain][entry.name]}
        executed = [a for a in sorted(coverage.code) if coverage.skeletons[a] == entry.skeleton]
        for same in grouped(executed, lambda a: code_hash(coverage.code[a])):
            if code_hash(coverage.code[same[0]]) not in listed:
                problems.append(f"`{entry.name}`: no list file for the version of the code executed on "
                                f"{coverage.chain} at {ticks(same)}; write the lists again with `analyse.py "
                                f"--coverage {coverage.path.name}`")
    return problems


def manifest_chain(manifest: str) -> str:
    """The chain a Substreams manifest is for, by the harness's file name convention: the first word
    of the name, after a `test-` prefix; a plain `substreams.yaml` is for ethereum."""
    name = Path(manifest).stem.removeprefix("test-")
    return "ethereum" if name == "substreams" else name.split("-")[0]


def harness_test_files(repo: Path, protocol_system: str) -> dict[str, list[Path]]:
    """The harness test files of the protocol system by chain, as paths relative to the repository root."""
    if not (repo / "protocols/substreams").is_dir():
        raise InputError(f"{repo}: not a repository root, it has no protocols/substreams directory")
    found = collections.defaultdict(list)
    for path in sorted(repo.glob(HARNESS_TESTS)):
        try:
            document = yaml.safe_load(path.read_text())
        except yaml.YAMLError as e:
            raise InputError(f"{path}: not valid YAML: {e}") from e
        if isinstance(document, dict) and document.get("protocol_system") == protocol_system:
            manifest = View(path, "", document).at("substreams_yaml_path").text()
            found[manifest_chain(manifest)].append(path.relative_to(repo))
    return found


# ------------------------------------------------------------------------- check 4: the alarms


@dataclass
class Traced:
    """What the run executed on the code of one declared entry, merged over its addresses."""

    addresses: list[str] = field(default_factory=list)
    edges: set[tuple[int, str]] = field(default_factory=set)
    read_accounts: dict[int, set[str]] = field(default_factory=dict)
    read_slots: dict[int, set[int]] = field(default_factory=dict)
    call_targets: dict[int, set[str]] = field(default_factory=dict)


def trace_alarms(declaration: Declaration, lists: dict[str, list[ListFile]],
                 coverage: Coverage) -> tuple[list[str], dict[str, Traced]]:
    """The alarms of one run and what it executed per code entry; `lists` are those of the run's chain."""
    by_skeleton = {entry.skeleton: entry for entry in declaration.code}
    excluded = declaration.excluded_on(coverage.chain)
    entry_at = {address: by_skeleton[s] for address, s in coverage.skeletons.items() if s in by_skeleton}
    traced = {entry.name: Traced() for entry in declaration.code}
    for address in sorted(entry_at):
        traced[entry_at[address].name].addresses.append(address)

    # What each version lists, by the hash of its code: the branches by pc, and the keys by pc of a site.
    branch_at: dict[str, dict[int, Branch]] = {}
    site_keys: dict[str, dict[int, set[str]]] = {}
    call_keys: dict[str, dict[int, set[str]]] = {}
    entry_keys: dict[str, set[str]] = {}
    for same in grouped(itertools.chain.from_iterable(lists.values()), lambda found: found.code_hash):
        found = merge_versions(same)
        entry_keys[found.code_hash] = set(found.entrypoints)
        branch_at[found.code_hash] = {b.pc: b for b in found.branches}
        site_keys[found.code_hash] = collections.defaultdict(set)
        for site in (site for read in found.reads for site in read.sites):
            site_keys[found.code_hash][site.pc].update(site.entrypoints)
        call_keys[found.code_hash] = collections.defaultdict(set)
        for call in found.calls:
            call_keys[found.code_hash][call.pc].update(call.entrypoints)
    version_at = {address: code_hash(coverage.code[address]) for address in entry_at}

    # Sorted by kind of alarm, address, key and pc.
    alarms: list[tuple[int, str, str, int, str]] = []

    for address in sorted(coverage.skeletons):
        if address in entry_at:
            continue
        role = coverage.harness_contracts.get(address)
        code_skeleton = coverage.skeletons[address]
        if role == EXECUTOR_ROLE:
            alarms.append((0, address, "", 0, f"`{address}`: the executor's code has skeleton `{code_skeleton}`, "
                           "which is not a declared code entry"))
        elif role is None and address not in excluded:
            keys = sorted({key for code, key, _ in coverage.frames if code == address})
            entered = f", entered with {ticks(keys)}" if keys else ""
            alarms.append((0, address, "", 0, f"`{address}`: executed code with skeleton `{code_skeleton}` is neither "
                           f"a declared code entry nor excluded on {coverage.chain}{entered}"))

    # Frames, edges, reads and calls under a key that is not listed, counted per address and key.
    foreign: dict[tuple[str, str], list[int]] = {}

    def is_listed(address: str, key: str, column: int, count: int) -> bool:
        if key in entry_keys[version_at[address]]:
            return True
        foreign.setdefault((address, key), [0, 0, 0, 0])[column] += count
        return False

    for address, key, count in coverage.frames:
        if address in entry_at:
            is_listed(address, key, 0, count)

    for address, key, pc, edge in coverage.edges:
        if address not in entry_at:
            continue
        entry = entry_at[address]
        traced[entry.name].edges.add((pc, edge))
        if not is_listed(address, key, 1, 1):
            continue
        branch = branch_at[version_at[address]].get(pc)
        where = f"`{entry.name}` at `{address}`, key `{key}`, pc {pc:#x}"
        if branch is None:
            alarms.append((2, address, key, pc, f"{where}: executed edge `{edge}` of a JUMPI that is not a listed branch"))
        elif edge not in branch.feasible.get(key, []):
            alarms.append((2, address, key, pc, f"{where}: executed edge `{edge}` is not feasible for this key"))

    for address, key, pc, op, storage, slot in coverage.reads:
        if address not in entry_at:
            continue
        entry = entry_at[address]
        traced[entry.name].read_accounts.setdefault(pc, set()).add(storage)
        traced[entry.name].read_slots.setdefault(pc, set()).add(slot)
        if not is_listed(address, key, 2, 1):
            continue
        if key not in site_keys[version_at[address]].get(pc, ()):
            alarms.append((3, address, key, pc, f"`{entry.name}` at `{address}`, key `{key}`, pc {pc:#x}: "
                           f"executed {op} is not a site of any listed read for this key"))

    for address, key, pc, op, target in coverage.calls:
        if address not in entry_at:
            continue
        entry = entry_at[address]
        traced[entry.name].call_targets.setdefault(pc, set()).add(target)
        if not is_listed(address, key, 3, 1):
            continue
        if key not in call_keys[version_at[address]].get(pc, ()):
            alarms.append((4, address, key, pc, f"`{entry.name}` at `{address}`, key `{key}`, pc {pc:#x}: "
                           f"executed {op} is not a listed call site for this key"))

    for (address, key), (frames, edges, reads, calls) in foreign.items():
        alarms.append((1, address, key, 0, f"`{entry_at[address].name}` at `{address}`, key `{key}`: not among the "
                       f"listed entry keys ({plural(frames, 'frame')}, {plural(edges, 'edge')}, "
                       f"{plural(reads, 'read')} and {plural(calls, 'call')} executed under it)"))

    return [text for *_, text in sorted(alarms)], traced


# ------------------------------------------------------------ check 5: the items and decisions


@dataclass
class Item:
    id: str
    kind: str  # a key of REASON_AT
    about: str
    # The list record the item stands for: a Branch, Read, Call or Env, for a writer the Read it writes, and
    # for a reason the list is partial that reason.
    record: object
    # What a decision can name it by.
    names: list[str]
    # One of executed, panic, settled, accepted, decided, unmeasured; empty while the item is open.
    closed: str = ""
    # The accepted reason, the targets of a settled call, or why the item is open.
    note: str = ""


@dataclass
class DecisionProblem:
    item: str
    text: str
    # The decision closes nothing on this chain, which is a problem only when that holds on every chain.
    unused: bool = True


@dataclass
class EntryResult:
    """The items of a code entry on one chain."""

    items: list[Item]
    problems: list[DecisionProblem]

    def count(self, kind: str, *closed: str) -> int:
        return sum(1 for item in self.items if item.kind == kind and item.closed in closed)

    def open_count(self) -> int:
        return sum(1 for item in self.items if not item.closed)


def known_contracts(declaration: Declaration, chain: str, lists: dict[str, list[ListFile]],
                    coverage: Coverage | None) -> dict[str, str]:
    """What every contract is that the check accounts for on a chain, by address."""
    known = {found.address: f"`{name}`" for name, versions in lists.items() for found in versions}
    if coverage:
        names = {entry.skeleton: entry.name for entry in declaration.code}
        known |= {address: f"`{names[s]}`" for address, s in coverage.skeletons.items() if s in names}
        for address, role in coverage.harness_contracts.items():
            known.setdefault(address, f"the harness's {role}")
    return known | {address: f"excluded, {reason}" for address, reason in declaration.excluded_on(chain).items()}


def in_source(records) -> str:
    """Where the source has the records, without the text of the lines."""
    places = union([record.source.split(" ")[0]] for record in records if record.source)
    return f" in {ticks(places)}" if places else ""


def call_item(call: Call, chain: str, known: dict[str, str], traced: Traced | None) -> Item:
    reached = sorted(traced.call_targets.get(call.pc, ())) if traced else []
    site = f"{call.op} at pc {call.pc:#x}{in_source([call])}"
    about = ", ".join(filter(None, [site, call.describe()]))
    if traced is not None:
        about += f", traced to {ticks(reached)}" if reached else ", not traced"
    item = Item(call.id, "call", about, call, [call.id])

    targets = union([reached, call.constant_targets()])
    strangers = [target for target in targets if target not in known]
    if strangers:
        verb = "is" if len(strangers) == 1 else "are"
        item.note = f"{ticks(strangers)} {verb} neither declared nor excluded on {chain}"
    elif not targets or UNKNOWN_TARGET in call.targets and not reached:
        item.note = "the code does not fix the target, and no traced call shows one"
    else:
        item.closed = "settled"
        item.about = ", ".join(filter(None, [site, call.function()]))
        item.note = "; ".join(f"`{target}` {known[target]}" for target in targets)
    return item


def entry_items(found: ListFile, known: dict[str, str], traced: Traced | None) -> list[Item]:
    items = [Item(f"partial:{reason}", "partial", "code may be missing from the list", reason, [f"partial:{reason}"])
             for reason in found.partial]
    for branch in sorted(found.branches, key=lambda b: b.pc):
        feasible = {edge for edges in branch.feasible.values() for edge in edges}
        about = "fork"
        if branch.kind == "guard":
            about = f"guard, reverts on {branch.reverts_on}"
            about += f" with `{branch.reason}`" if branch.reason else ""
            named = [f"`Panic({code})` ({(PANICS | EXEMPT_PANICS).get(code, 'not named')})" for code in branch.panic]
            about += f" with {' or '.join(named)}" if named else ""
        for edge in EDGES:
            if edge not in feasible:
                continue
            item_id = f"branch:{branch.pc:#x}/{edge}"
            item = Item(item_id, "branch", about, branch, [item_id])
            if traced is not None and (branch.pc, edge) in traced.edges:
                item.closed = "executed"
            elif branch.exempt() and edge == branch.reverts_on:
                item.closed = "panic"
            items.append(item)

    reads = sorted(found.reads, key=lambda r: r.id)
    for read in reads:
        pcs = ", ".join(hex(pc) for pc in sorted({s.pc for s in read.sites})) + in_source(read.sites)
        writers = ticks(sorted({w.selector for w in read.writers}))
        kind = "transient" if read.transient() else "read"
        names = [f"{kind}:{name}" for name in read.names()]
        items.append(Item(names[0], kind, f"{read.kind}, read at pc {pcs}, " +
                          (f"written by {writers}" if read.writers else "no writers"), read, names))

    items += [call_item(call, found.chain, known, traced) for call in sorted(found.calls, key=lambda c: (c.pc, c.id))]
    items += [Item(env.id, "env", f"{env.op} at pc {env.pc:#x}{in_source([env])}", env, [env.id])
              for env in sorted(found.env, key=lambda e: (e.pc, e.id))]

    for read in (read for read in reads if not read.transient()):
        for selector in sorted({w.selector for w in read.writers}):
            codes = {w.code for w in read.writers if w.selector == selector}
            about = "in " + " and ".join((["the contract's own code"] if None in codes else [])
                                         + [f"the code of `{code}`" for code in sorted(codes - {None})])
            names = [f"writer:{name}/{selector}" for name in read.names()]
            items.append(Item(names[0], "writer", about, read, names))
    return items


def decide(entry: CodeEntry, found: ListFile, known: dict[str, str], coverage: Coverage | None,
           traced: Traced | None) -> EntryResult:
    """Apply the entry's decisions to the items of its list."""
    items = entry_items(found, known, traced)
    by_name = collections.defaultdict(list)
    for item in items:
        for name in item.names:
            by_name[name].append(item)
    problems = []
    decided = set()
    not_needed = {"executed": "a traced call executed the edge",
                  "panic": "the edge is the reverting edge of an exempt panic guard",
                  "settled": "every target of the call is declared or excluded"}

    for decision in entry.decisions:
        shown = decision.item + (f" {decision.signature}" if decision.signature else "")
        if decision.item not in by_name:
            problems.append(DecisionProblem(shown, "the decision names an item that does not exist"))
        for item in by_name.get(decision.item, []):
            if item.id in decided:
                problems.append(DecisionProblem(shown, "a second decision for the same item", unused=False))
            elif item.closed:
                problems.append(DecisionProblem(shown, f"the decision is not needed, {not_needed[item.closed]}"))
            else:
                apply_decision(item, decision, found, coverage, traced)
            decided.add(item.id)

    if coverage is None:
        for item in items:
            if item.kind == "branch" and not item.closed:
                item.closed = "unmeasured"
    return EntryResult(items, problems)


def drop_used_elsewhere(results: list[EntryResult]):
    """Drop the problem of an unused decision when another chain of the same code entry uses it."""
    unused = [{p.item for p in result.problems if p.unused} for result in results]
    unused_everywhere = set.intersection(*unused)
    for result in results:
        result.problems = [p for p in result.problems if not p.unused or p.item in unused_everywhere]


def apply_decision(item: Item, decision: Decision, found: ListFile, coverage: Coverage | None,
                   traced: Traced | None):
    """Close `item` when the decision's condition holds, else leave it open with the reason in its note."""
    if decision.signature:
        item.about = f"`{decision.signature}`, {item.about}"
    if decision.key == "accepted":
        item.closed, item.note = "accepted", decision.value.strip()
        return

    failure = None
    if decision.key == "constant":
        if item.record.writers:
            failure = "the read is written by " + ticks(sorted({w.selector for w in item.record.writers}))
        elif found.partial:
            failure = "the list is partial, a writer may be missing from it"
    elif coverage is None or traced is None:
        failure = "it is checked against a coverage file, and none was given"
    else:
        failure = tracked_failure(item.record, decision.value, coverage, traced)

    if failure:
        value = "true" if decision.value is True else decision.value
        item.note = f"`{decision.key}: {value}` fails: {failure}"
    else:
        item.closed = "decided"


def tracked_failure(read: Read, value: str, coverage: Coverage, traced: Traced) -> str | None:
    if value == "storage":
        pcs = sorted({site.pc for site in read.sites})
        accounts = set().union(*(traced.read_accounts.get(pc, set()) for pc in pcs))
        if not accounts:
            return "no traced call executed the read at pc " + ", ".join(hex(pc) for pc in pcs)
        missing = sorted(accounts - coverage.indexed_contracts)
        if missing:
            return f"the read used the storage of {ticks(missing)}, which the run's `indexed_contracts` lacks"
        return None
    name = value.removeprefix("attribute:")
    return None if name in coverage.attributes else f"the run's `attributes` have no `{name}`"


def closing(item: Item, found: ListFile, traced: Traced | None) -> str:
    """What would close an open item; `traced` is None when no run was measured."""
    measured = traced is not None
    options = []
    if item.kind == "branch":
        options = ["a traced call that executes it"]
    elif item.kind == "read":
        options = ["`tracked: attribute:<name>`", "`tracked: storage`"] if measured else []
        if not item.record.writers and not found.partial:
            options.append("`constant: true`")
    elif item.kind == "call":
        options = ["a declared or excluded target"]
    options.append(REASON_AT[item.kind])
    return "closes with " + ", ".join(options[:-1]) + (" or " if len(options) > 1 else "") + options[-1]


# ---------------------------------------------------------------------------------- the summary


def ticks(values, last: str = ", ") -> str:
    values = [f"`{v}`" for v in values]
    return ", ".join(values) if len(values) < 2 or last == ", " else ", ".join(values[:-1]) + last + values[-1]


def plural(count: int, noun: str) -> str:
    return f"{count} {noun}" if count == 1 else f"{count} {noun}s"


def mapping_access(slot: int, mapping_slots: dict[int, tuple[int, int]]) -> tuple[int, tuple[int, ...]] | None:
    """The mapping slot and the keys, outermost first, that a storage slot was hashed from; None for any other slot."""
    keys = []
    hashes = set()
    while slot in mapping_slots and slot not in hashes:
        hashes.add(slot)
        key, slot = mapping_slots[slot]
        keys.insert(0, key)
    return (slot, tuple(keys)) if keys else None


def traced_mapping_keys(read: Read, coverage: Coverage, traced: Traced) -> str:
    """A sub-item naming the mapping keys the run read the construct with, empty when it recorded none."""
    slots = set().union(*(traced.read_slots.get(site.pc, set()) for site in read.sites))
    accesses = sorted({access for slot in slots if (access := mapping_access(slot, coverage.mapping_slots))})
    if not accesses:
        return ""

    shown = ticks(f"{slot:#x}" + "".join(f"[{key:#x}]" for key in keys)
                  for slot, keys in accesses[:SHOWN_MAPPING_KEYS])
    more = f" and {len(accesses) - SHOWN_MAPPING_KEYS} more" if len(accesses) > SHOWN_MAPPING_KEYS else ""
    return f"\n  - traced mapping keys, as slot[key]: {shown}{more}"


def render_constants(entry: CodeEntry, lists: Lists) -> list[str]:
    """The constants in which the versions of the entry differ, on all chains, equal rows together."""
    versions = {found.code_hash: found for by_name in lists.values() for found in by_name[entry.name]}
    values = {pc: tuple(found.constants[pc] for found in versions.values())
              for pc in sorted(next(iter(versions.values())).constants)}
    lines = []
    for pcs in grouped((pc for pc, row in values.items() if len(set(row)) > 1), lambda pc: values[pc]):
        at = collections.defaultdict(list)
        for found, value in zip(versions.values(), values[pcs[0]]):
            at[value].append(f"{found.chain} `{found.address}`")
        shown = "; ".join(f"`{value:#x}` at {', '.join(where)}" for value, where in at.items())
        lines.append(f"- `{entry.name}`, pc {', '.join(map(hex, pcs))}: {shown}")
    return lines


def render_entry(chain: str, entry: CodeEntry, found: ListFile, result: EntryResult, coverage: Coverage | None,
                 traced: Traced | None, analysed: list[str]) -> list[str]:
    """The section of one code entry on one chain; `analysed` are the addresses `found` is merged from."""
    measured = traced is not None
    lines = [f"## {entry.name} on {chain}", "",
             f"- skeleton `{entry.skeleton}`, analysed at {ticks(analysed)}",
             "- functions: " + ", ".join(f"`{key}`" + (f" `{signature}`" if signature else "")
                                         for key, signature in found.entrypoints.items())]
    if measured:
        lines.append(f"- executed at {ticks(traced.addresses)}" if traced.addresses else "- not executed in the run")

    branch = [f"{result.count('branch', '', 'executed', 'panic', 'accepted', 'unmeasured')} feasible"]
    if measured:
        branch.append(f"{result.count('branch', 'executed')} executed")
    branch += [f"{result.count('branch', 'panic')} panic-exempt",
               f"{result.count('branch', 'accepted')} accepted", f"{result.count('branch', '')} open"]
    if not measured:
        branch.append(f"{result.count('branch', 'unmeasured')} not measured")
    ruled_out = sum(len(EDGES) - len(edges) for b in found.branches for edges in b.feasible.values())
    branch.append(f"{ruled_out} ruled out")
    lines.append("- branch edges: " + ", ".join(branch))
    for label, kind in (("reads", "read"), ("transient reads", "transient"), ("calls", "call"), ("env", "env"),
                        ("writers", "writer")):
        lines.append(f"- {label}: {result.count(kind, 'settled', 'decided', 'accepted')} decided, {result.count(kind, '')} open")
    if found.partial:
        lines.append(f"- partial list: {result.count('partial', 'accepted')} reasons accepted, "
                     f"{result.count('partial', '')} open")
    if found.diagnostics:
        lines.append(f"- diagnostics: {', '.join(found.diagnostics)}")
    if found.unreferenced_unreachable_blocks:
        lines.append(f"- unreferenced unreachable blocks: {len(found.unreferenced_unreachable_blocks)}, for information")

    def section(title: str, entries: list[str]):
        if entries:
            lines.extend(["", f"### {title}", "", *(f"- {e}" for e in entries)])

    def detail(item: Item) -> str:
        return traced_mapping_keys(item.record, coverage, traced) if item.kind == "read" and measured else ""

    def open_text(item: Item) -> str:
        if item.note and item.kind != "call":
            return item.note
        return (f"{item.note}; " if item.note else "") + closing(item, found, traced)

    def by_line(items: list[Item]) -> list[str]:
        """One entry per source line, with the edges as `items` of the declaration names them."""
        return [f"`{same[0].record.source}`: " + ", ".join(
                    f"`{i.id.removeprefix('branch:')}`" + (" reverts" if i.id.endswith(f"/{i.record.reverts_on}") else "")
                    for i in same)
                for same in grouped(items, lambda i: i.record.source)]

    located = [i for i in result.items if i.kind == "branch" and i.record.source]
    section("Open branches by source line", by_line([i for i in located if not i.closed]))
    section("Open", [f"`{i.id}` ({i.about}): {open_text(i)}{detail(i)}"
                     for i in result.items if not i.closed and i not in located])
    section("Decision problems", [f"`{p.item}`: {p.text}" for p in result.problems])
    section("Accepted", [f"`{i.id}` ({i.about}): {i.note}{detail(i)}" for i in result.items if i.closed == "accepted"])
    section("Settled calls, for information", [f"`{i.id}` ({i.about}): {i.note}" for i in result.items
                                               if i.closed == "settled"])
    section("Exempt panics, for information", [f"`{i.id}` ({i.about})" for i in result.items if i.closed == "panic"])
    section("Branches not measured, by source line", by_line([i for i in located if i.closed == "unmeasured"]))
    section("Not measured, for information", [f"`{i.id}` ({i.about})" for i in result.items
                                              if i.closed == "unmeasured" and i not in located])
    return lines


def render_excluded(excluded_contracts: dict[str, str], coverage: Coverage | None) -> list[str]:
    lines = []
    for address, reason in excluded_contracts.items():
        line = f"- `{address}` ({reason}): "
        if coverage is None:
            line += "not measured"
        else:
            keys = sorted({key for code, key, _ in coverage.frames if code == address})
            line += f"entered with {ticks(keys)}" if keys else "not entered in the run"
            if keys and set(keys) <= ERC20_SELECTORS:
                line += "; standard ERC-20 selectors only"
        lines.append(line)
    return lines


def load_runs(paths: list[Path], protocol_system: str, tests: dict[str, list[Path]],
              problems: list[str]) -> dict[str, Coverage]:
    """The coverage of every measured chain, by chain; what does not fit goes to `problems`."""
    runs: dict[str, Coverage] = {}
    for coverage in map(load_coverage, paths):
        if coverage.chain in runs:
            problems.append(f"coverage: `{runs[coverage.chain].path.name}` and `{coverage.path.name}` are both of runs "
                            f"on {coverage.chain}")
        runs[coverage.chain] = coverage
        if not coverage.passed:
            problems.append(f"coverage: `{coverage.path.name}` is of a failed run (`passed` is false)")
        if coverage.protocol_system != protocol_system:
            problems.append(f"coverage: `{coverage.path.name}` is of the protocol system `{coverage.protocol_system}`")
    for chain in sorted(tests.keys() - runs.keys()):
        problems.append(f"coverage: required for {chain}, {ticks(tests[chain], ' and ')} tests this protocol system; "
                        "run the harness with `--coverage <file>` and pass the file to this check")
    return runs


def check(declaration_path: Path, lists_dir: Path, coverage_paths: list[Path], repo: Path) -> tuple[str, bool]:
    """The Markdown summary, and whether anything is open."""
    protocol_system = declaration_path.stem
    declaration = load_declaration(declaration_path)
    lines = [f"# Bytecode check: {protocol_system}", ""]

    problems: list[str] = []
    lists = match_lists(declaration, lists_dir, problems)
    runs = load_runs(coverage_paths, protocol_system, harness_test_files(repo, protocol_system), problems)
    executed = {found for coverage in runs.values() for found in coverage.skeletons.values()}
    for entry in declaration.code:
        if entry.skeleton not in executed and not any(entry.name in by_name for by_name in lists.values()):
            problems.append(f"`{entry.name}`: no list file has its skeleton `{entry.skeleton}`")
    for coverage in runs.values():
        problems += unlisted_versions(declaration, lists, coverage)
    if problems:
        lines += [f"- result: open ({plural(len(problems), 'input problem')}, nothing else was checked)", "",
                  "## Input problems", "", *(f"- {p}" for p in problems)]
        return "\n".join(lines), True

    chains = sorted(lists.keys() | runs.keys())
    alarms: dict[str, list[str]] = {}
    traced: dict[str, dict[str, Traced]] = {chain: {} for chain in chains}
    for chain, coverage in runs.items():
        alarms[chain], traced[chain] = trace_alarms(declaration, lists[chain], coverage)
    merged = {(chain, entry.name): merge_versions(lists[chain][entry.name])
              for chain in chains for entry in declaration.code if lists[chain][entry.name]}
    results = {
        (chain, entry.name): decide(entry, merged[chain, entry.name],
                                    known_contracts(declaration, chain, lists[chain], runs.get(chain)),
                                    runs.get(chain), traced[chain].get(entry.name))
        for chain in chains for entry in declaration.code if (chain, entry.name) in merged
    }
    for entry in declaration.code:
        drop_used_elsewhere([result for (_, name), result in results.items() if name == entry.name])

    alarm_count = sum(map(len, alarms.values()))
    open_items = sum(r.open_count() for r in results.values())
    decision_problems = sum(len(r.problems) for r in results.values())
    is_open = bool(alarm_count or open_items or decision_problems)

    counts = ", ".join([plural(alarm_count, "alarm"), plural(open_items, "open item"),
                        plural(decision_problems, "decision problem")])
    lines.append(f"- result: open ({counts})" if is_open else "- result: closed")
    for chain in chains:
        measured = plural(runs[chain].traces, "trace") if chain in runs else "not measured, no harness test file"
        lines.append(f"- coverage on {chain}: {measured}")
    for chain in chains:
        if alarms.get(chain):
            lines += ["", f"## Alarms on {chain}", "", *(f"- {a}" for a in alarms[chain])]
    for chain in chains:
        for entry in declaration.code:
            if (chain, entry.name) in merged:
                lines += ["", *render_entry(chain, entry, merged[chain, entry.name], results[chain, entry.name],
                                            runs.get(chain), traced[chain].get(entry.name),
                                            [found.address for found in lists[chain][entry.name]])]
    for chain in dict.fromkeys([*chains, *declaration.excluded]):
        if excluded := declaration.excluded_on(chain):
            lines += ["", f"## Excluded contracts on {chain}", "", *render_excluded(excluded, runs.get(chain))]
    constants = [line for entry in declaration.code for line in render_constants(entry, lists)]
    if constants:
        lines += ["", "## Constants that differ between contracts with one skeleton", "", *constants]
    return "\n".join(lines), is_open


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        prog="check.py",
        description="Check a bytecode declaration against the list files and the coverage files.",
    )
    parser.add_argument("--declaration", type=Path, required=True,
                        help="protocols/testing/bytecode/<protocol_system>.yaml")
    parser.add_argument("--lists", type=Path, required=True, help="directory of the list files of analyse.py")
    parser.add_argument("--coverage", type=Path, action="append", default=[],
                        help="coverage file of the harness's range run; one per chain, repeat the option")
    parser.add_argument("--repo", type=Path, default=REPO, help="repository root (default: this script's repository)")
    args = parser.parse_args(argv)
    try:
        summary, is_open = check(args.declaration, args.lists, args.coverage, args.repo)
    except InputError as e:
        print(f"check.py: error: {e}", file=sys.stderr)
        return 2
    print(summary)
    return 1 if is_open else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
