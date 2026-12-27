#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = ["pyyaml>=6,<7"]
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

1. The inputs agree: every list file has the skeleton and the entry keys of a code entry, every
   code entry has a list file, entry names and skeletons are unique.
2. A coverage file is required for every chain of a harness test file of the protocol system
   (`<repo>/protocols/substreams/*/integration_test*.tycho.yaml`).
3. Every coverage file is of a passed run of this protocol system, one per chain, and every
   version of declared code it executed has a list file of that chain.
4. Alarms: what a run executed and the list of that version does not allow.
5. Every item of the lists is closed by the run or by a decision whose condition holds, and every
   decision names an item that is open without it on at least one chain.

usage:
  uv run --script check.py --declaration protocols/testing/bytecode/<protocol_system>.yaml
                           --lists <dir> [--coverage <file>]... [--repo <root>]

uv and python are pinned in the repo's `mise.toml`: prefix the command with `mise exec --` in a
shell without mise activated. The protocol system is the declaration's file name. `--repo`
defaults to the repository this script is in.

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
EMPTY_KEY = "empty"
# The writer key of a call whose selector the code compares against nothing.
OTHER_KEY = "other"
MAPPING_SLOT_INPUT = 64  # bytes hashed for the slot of a mapping value: the key, then the mapping's slot
SHOWN_MAPPING_KEYS = 3
EXECUTOR_ROLE = "executor"
EXCLUDED_TARGET = "excluded"
DECISION_KEYS = ("accepted", "tracked", "constant", "target")
DECISION_KEYS_OF = {
    "partial": ("accepted",),
    "branch": ("accepted",),
    "read": ("tracked", "constant", "accepted"),
    "call": ("target", "accepted"),
    "env": ("accepted",),
    "writer": ("accepted",),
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

    def text(self) -> str:
        if not isinstance(self.value, str) or not self.value:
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

    def word(self) -> int:
        return int(self._hex(WORD, "a value of at most 32 bytes"), 16)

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


@dataclass
class Decision:
    """One entry of `decisions`: the item it names and every other key it carries."""

    item: str
    keys: dict


@dataclass
class CodeEntry:
    name: str
    skeleton: str
    entrypoints: list[str]
    decisions: list[Decision]


@dataclass
class Excluded:
    chain: str
    address: str
    reason: str


@dataclass
class Declaration:
    code: list[CodeEntry]
    excluded: list[Excluded]

    def excluded_on(self, chain: str) -> set[str]:
        return {e.address for e in self.excluded if e.chain == chain}


def load_declaration(path: Path) -> Declaration:
    try:
        root = View(path, "", yaml.safe_load(path.read_text()))
    except OSError as e:
        raise InputError(f"{path}: {e.strerror}") from e
    except yaml.YAMLError as e:
        raise InputError(f"{path}: not valid YAML: {e}") from e
    root.only("code", "excluded")

    code = []
    for entry in root.at("code").each():
        entry.only("name", "skeleton", "entrypoints", "decisions")
        decisions = []
        for decision in entry.at("decisions").each():
            item = decision.at("item").text()
            decisions.append(Decision(item, {str(k): v for k, v in decision.value.items() if k != "item"}))
        code.append(CodeEntry(
            name=entry.at("name").text(),
            skeleton=entry.at("skeleton").hash(),
            entrypoints=[key.entry_key() for key in entry.at("entrypoints").each()],
            decisions=decisions,
        ))

    excluded = []
    for entry in root.at("excluded").each():
        entry.only("chain", "address", "reason")
        excluded.append(Excluded(entry.at("chain").text(), entry.at("address").address(), entry.at("reason").text()))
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

    def exempt(self) -> bool:
        return bool(self.panic) and all(code in EXEMPT_PANICS for code in self.panic)


@dataclass
class Site:
    pc: int
    entrypoints: list[str]


@dataclass
class Writer:
    selector: str
    guard: str | None


@dataclass
class Read:
    id: str
    kind: str
    # Per nesting level of a mapping or array, outermost first, `address` or None; empty for other kinds.
    keys: list[str | None]
    sites: list[Site]
    writers: list[Writer]


@dataclass
class CallShape:
    """What the code fixes of a call: the fields a call record and each of its variants share."""

    # The address called when it is a constant; several when versions of the code differ in it.
    targets: list[str]
    selector: str | None
    signature: str | None
    # Per 32-byte word of the input after the selector, the id of the read the word is, or None.
    arguments: list[str | None]

    def describe(self) -> str:
        parts = [f"constant target {ticks(self.targets, ' or ')}"] if self.targets else []
        if self.signature:
            parts.append(f"`{self.signature}`")
        elif self.selector:
            parts.append(f"selector `{self.selector}`")
        parts += [f"argument {word} from `{read}`" for word, read in enumerate(self.arguments) if read]
        return ", ".join(parts)


@dataclass
class Call:
    id: str
    pc: int
    op: str
    # Every listed key that reaches the call, through any variant.
    entrypoints: list[str]
    # What all ways into the call agree on.
    shape: CallShape
    # Per place the call's function is entered from, the pc of the entering jump (None for a way in that is
    # not a jump to the function's start) and what the call is when reached through it.
    variants: list[tuple[int | None, CallShape]]

    def constant_targets(self) -> list[str]:
        return sorted({target for shape in (self.shape, *(shape for _, shape in self.variants))
                       for target in shape.targets})


@dataclass
class Env:
    id: str
    pc: int
    op: str
    flows_to: list[str]


@dataclass
class ListFile:
    chain: str
    address: str
    code_hash: str
    skeleton: str
    # The operand of every PUSH32, by pc: what contracts with one skeleton can differ in.
    constants: dict[int, int]
    partial: list[str]
    diagnostics: list[str]
    unreferenced_unreachable_blocks: list[int]
    entrypoints: list[str]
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


def load_list(path: Path) -> ListFile:
    root = load_json(path)
    contract = root.at("contract")
    entrypoints = [View(path, f"entrypoints.{key}", key).entry_key() for key, _ in root.at("entrypoints").pairs()]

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
            pc=b.at("pc").integer(),
            kind=kind,
            reverts_on=b.at("reverts_on").edge() if is_guard else None,
            panic=[code.text() for code in panic.each()] if is_guard and panic else [],
            reason=reason.text() if reason else None,
            feasible=feasible,
        ))

    reads = []
    for r in root.at("reads").each():
        read_id = r.at("id").text()
        if not read_id.startswith("read:"):
            r.at("id").fail(f"expected an id starting with `read:`, found `{read_id}`")
        sites = [Site(s.at("pc").integer(), [k.entry_key() for k in s.at("entrypoints").each()])
                 for s in r.at("sites").each()]
        writers = []
        for w in r.at("writers").each():
            guard = w.find("guard")
            writers.append(Writer(w.at("selector").writer_key(), guard.text() if guard else None))
        keys = r.find("keys")
        reads.append(Read(read_id, r.at("kind").text(),
                          [None if k.value is None else k.text() for k in keys.each()] if keys else [],
                          sites, writers))

    calls = []
    for c in root.at("calls").each():
        keys = [k.entry_key() for k in c.at("entrypoints").each()]
        variants = []
        for v in (found.each() if (found := c.find("variants")) else []):
            site = v.find("site")
            variants.append((site.integer() if site else None, call_shape(v)))
            keys += [k.entry_key() for k in v.at("entrypoints").each() if k.value not in keys]
        calls.append(Call(c.at("id").text(), c.at("pc").integer(), c.at("op").text(), keys, call_shape(c), variants))

    env = []
    for e in root.at("env").each():
        flows_to = e.find("flows_to")
        env.append(Env(e.at("id").text(), e.at("pc").integer(), e.at("op").text(),
                       [f.text() for f in flows_to.each()] if flows_to else []))

    for pc, count in collections.Counter(b.pc for b in branches).items():
        if count > 1:
            root.at("branches").fail(f"the pc {pc} occurs {count} times")
    for kind, ids in (("reads", [r.id for r in reads]), ("calls", [c.id for c in calls]), ("env", [e.id for e in env])):
        for item_id, count in collections.Counter(ids).items():
            if count > 1:
                root.at(kind).fail(f"the id `{item_id}` occurs {count} times")

    return ListFile(
        chain=contract.at("chain").text(),
        address=contract.at("address").address(),
        code_hash=contract.at("code_hash").hash(),
        skeleton=contract.at("skeleton").hash(),
        constants={int(pc): value.word() for pc, value in contract.at("constants").pairs()},
        partial=[reason.text() for reason in contract.at("partial").each()],
        diagnostics=[d.text() for d in contract.at("diagnostics").each()],
        unreferenced_unreachable_blocks=[pc.integer() for pc in contract.at("unreferenced_unreachable_blocks").each()],
        entrypoints=entrypoints,
        branches=branches,
        reads=reads,
        calls=calls,
        env=env,
    )


def call_shape(record: View) -> CallShape:
    target, selector, signature = record.find("target"), record.find("selector"), record.find("signature")
    return CallShape(
        targets=[target.address()] if target else [],
        selector=selector.selector() if selector else None,
        signature=signature.text() if signature else None,
        arguments=[None if a.value is None else a.text() for a in record.at("arguments").each()],
    )


# --------------------------------------------------------------------- the versions of one code


def agreed(values: list):
    """The value all versions have, None when they differ."""
    return values[0] if all(value == values[0] for value in values) else None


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
        branches=[merge_branch(same) for same in grouped((b for v in versions for b in v.branches), lambda b: b.pc)],
        reads=[merge_read(same) for same in grouped((r for v in versions for r in v.reads), lambda r: r.id)],
        calls=[merge_call(same) for same in grouped((c for v in versions for c in v.calls), lambda c: c.id)],
        env=[dataclasses.replace(same[0], flows_to=union(e.flows_to for e in same))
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
    )


def merge_read(same: list[Read]) -> Read:
    writers = []
    for by_selector in grouped((w for r in same for w in r.writers), lambda w: w.selector):
        guards = union([w.guard] for w in by_selector)
        writers.append(Writer(by_selector[0].selector, None if None in guards else " or ".join(guards)))
    return dataclasses.replace(
        same[0],
        keys=merge_words([r.keys for r in same]),
        sites=[Site(sites[0].pc, union(s.entrypoints for s in sites))
               for sites in grouped((s for r in same for s in r.sites), lambda s: s.pc)],
        writers=writers,
    )


def merge_words(same: list[list[str | None]]) -> list[str | None]:
    return [agreed(list(words)) for words in itertools.zip_longest(*same)]


def merge_shape(same: list[CallShape]) -> CallShape:
    return CallShape(targets=sorted(union(s.targets for s in same)), selector=agreed([s.selector for s in same]),
                     signature=agreed([s.signature for s in same]), arguments=merge_words([s.arguments for s in same]))


def merge_call(same: list[Call]) -> Call:
    variants = grouped((v for c in same for v in c.variants), lambda v: v[0])
    return dataclasses.replace(
        same[0],
        entrypoints=union(c.entrypoints for c in same),
        shape=merge_shape([c.shape for c in same]),
        variants=[(ways[0][0], merge_shape([shape for _, shape in ways])) for ways in variants],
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
        edges=[(code_of(e), e.at("key").frame_key(), e.at("pc").integer(), e.at("edge").edge())
               for e in root.at("edges").each()],
        reads=[(code_of(r), r.at("key").frame_key(), r.at("pc").integer(), r.at("op").text(),
                r.at("storage").address(), r.at("slot").word()) for r in root.at("reads").each()],
        calls=[(code_of(c), c.at("key").frame_key(), c.at("pc").integer(), c.at("op").text(),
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
    for entry in declaration.code:
        if entry.name == EXCLUDED_TARGET:
            problems.append(f"declaration: a code entry is named `{EXCLUDED_TARGET}`, which `target:` reserves "
                            "for the excluded contracts")
        for key in sorted({k for k in entry.entrypoints if entry.entrypoints.count(k) > 1}):
            problems.append(f"declaration: `{entry.name}` lists the entrypoint `{key}` more than once")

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
        declared, listed = set(entry.entrypoints), set(found.entrypoints)
        if declared != listed:
            only_declared = ", ".join(f"`{k}`" for k in sorted(declared - listed)) or "none"
            only_listed = ", ".join(f"`{k}`" for k in sorted(listed - declared)) or "none"
            problems.append(f"`{entry.name}`: entry keys differ; only in the declaration: {only_declared}; "
                            f"only in `{path.name}`: {only_listed}")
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
                                f"{coverage.chain} at {ticks(same)}; write one with `analyse.py` from the code in "
                                f"`{coverage.path.name}`")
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
    for found in itertools.chain.from_iterable(lists.values()):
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

    # Frames, edges, reads and calls under a key that is not an entrypoint, counted per address and key.
    foreign: dict[tuple[str, str], list[int]] = {}

    def is_entrypoint(address: str, key: str, column: int, count: int) -> bool:
        if key in entry_at[address].entrypoints:
            return True
        foreign.setdefault((address, key), [0, 0, 0, 0])[column] += count
        return False

    for address, key, count in coverage.frames:
        if address in entry_at:
            is_entrypoint(address, key, 0, count)

    for address, key, pc, edge in coverage.edges:
        if address not in entry_at:
            continue
        entry = entry_at[address]
        traced[entry.name].edges.add((pc, edge))
        if not is_entrypoint(address, key, 1, 1):
            continue
        branch = branch_at[version_at[address]].get(pc)
        where = f"`{entry.name}` at `{address}`, key `{key}`, pc {pc}"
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
        if not is_entrypoint(address, key, 2, 1):
            continue
        if key not in site_keys[version_at[address]].get(pc, ()):
            alarms.append((3, address, key, pc, f"`{entry.name}` at `{address}`, key `{key}`, pc {pc}: "
                           f"executed {op} is not a site of any listed read for this key"))

    for address, key, pc, op, target in coverage.calls:
        if address not in entry_at:
            continue
        entry = entry_at[address]
        traced[entry.name].call_targets.setdefault(pc, set()).add(target)
        if not is_entrypoint(address, key, 3, 1):
            continue
        if key not in call_keys[version_at[address]].get(pc, ()):
            alarms.append((4, address, key, pc, f"`{entry.name}` at `{address}`, key `{key}`, pc {pc}: "
                           f"executed {op} is not a listed call site for this key"))

    for (address, key), (frames, edges, reads, calls) in foreign.items():
        alarms.append((1, address, key, 0, f"`{entry_at[address].name}` at `{address}`, key `{key}`: not among the "
                       f"entry's entrypoints ({plural(frames, 'frame')}, {plural(edges, 'edge')}, "
                       f"{plural(reads, 'read')} and {plural(calls, 'call')} executed under it)"))

    return [text for *_, text in sorted(alarms)], traced


# ------------------------------------------------------------ check 5: the items and decisions


@dataclass
class Item:
    id: str
    kind: str  # a key of DECISION_KEYS_OF
    about: str
    # The list record the item stands for: a Branch, Read, Call or Env, for a writer the Read it writes, and
    # for a reason the list is partial that reason.
    record: object
    # One of executed, panic, accepted, decided, unmeasured; empty while the item is open.
    closed: str = ""
    # The accepted reason, or why the item's decision fails.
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


def entry_items(entry: CodeEntry, found: ListFile, traced: Traced | None) -> list[Item]:
    items = [Item(f"partial:{reason}", "partial", "code may be missing from the list", reason)
             for reason in found.partial]
    for branch in sorted(found.branches, key=lambda b: b.pc):
        feasible = {edge for key in entry.entrypoints for edge in branch.feasible.get(key, [])}
        about = "fork"
        if branch.kind == "guard":
            about = f"guard, reverts on {branch.reverts_on}"
            about += f" with `{branch.reason}`" if branch.reason else ""
            named = [f"`Panic({code})` ({(PANICS | EXEMPT_PANICS).get(code, 'not named')})" for code in branch.panic]
            about += f" with {' or '.join(named)}" if named else ""
        for edge in EDGES:
            if edge not in feasible:
                continue
            item = Item(f"branch:{branch.pc}/{edge}", "branch", about, branch)
            if traced is not None and (branch.pc, edge) in traced.edges:
                item.closed = "executed"
            elif branch.exempt() and edge == branch.reverts_on:
                item.closed = "panic"
            items.append(item)

    reads = sorted(found.reads, key=lambda r: r.id)
    for read in reads:
        pcs = ", ".join(str(pc) for pc in sorted({s.pc for s in read.sites}))
        writers = ticks(sorted({w.selector for w in read.writers}))
        keyed = " keyed by " + " then ".join(key or "unknown" for key in read.keys) if read.keys else ""
        items.append(Item(read.id, "read", f"{read.kind}{keyed}, read at pc {pcs}, " +
                          (f"written by {writers}" if read.writers else "no writers"), read))

    for call in sorted(found.calls, key=lambda c: (c.pc, c.id)):
        about = ", ".join(filter(None, [f"{call.op} at pc {call.pc}", call.shape.describe()]))
        if traced is not None:
            reached = sorted(traced.call_targets.get(call.pc, ()))
            about += f", traced to {ticks(reached)}" if reached else ", not traced"
        items.append(Item(call.id, "call", about, call))

    for env in sorted(found.env, key=lambda e: (e.pc, e.id)):
        about = f"{env.op} at pc {env.pc}"
        if env.flows_to:
            about += ", flows to " + ", ".join(env.flows_to)
        items.append(Item(env.id, "env", about, env))

    for read in reads:
        guards: dict[str, list[str]] = {}
        for writer in read.writers:
            guards.setdefault(writer.selector, [])
            if writer.guard and writer.guard not in guards[writer.selector]:
                guards[writer.selector].append(writer.guard)
        for selector in sorted(guards):
            about = "guarded by " + ticks(guards[selector], " and ") if guards[selector] else "no caller check found"
            items.append(Item(f"writer:{read.id.removeprefix('read:')}/{selector}", "writer", about, read))
    return items


def decide(entry: CodeEntry, found: ListFile, declaration: Declaration, coverage: Coverage | None,
           traced: Traced | None) -> EntryResult:
    """Apply the entry's decisions to the items of its list."""
    items = entry_items(entry, found, traced)
    by_id = {item.id: item for item in items}
    problems = []
    decided = set()

    for decision in entry.decisions:
        item = by_id.get(decision.item)
        if item is None:
            problems.append(DecisionProblem(decision.item, "the decision names an item that does not exist"))
        elif decision.item in decided:
            problems.append(DecisionProblem(decision.item, "a second decision for the same item", unused=False))
        elif item.closed == "executed":
            problems.append(DecisionProblem(decision.item, "the decision is not needed, a traced call executed the "
                                                           "edge"))
        elif item.closed == "panic":
            problems.append(DecisionProblem(decision.item, "the decision is not needed, the edge is the reverting edge "
                                                           "of an exempt panic guard"))
        else:
            apply_decision(item, decision, found, declaration, coverage, traced)
        decided.add(decision.item)

    if coverage is None:
        for item in items:
            if item.kind == "branch" and not item.closed and not item.note:
                item.closed = "unmeasured"
    return EntryResult(items, problems)


def drop_used_elsewhere(results: list[EntryResult]):
    """Drop the problem of an unused decision when another chain of the same code entry uses it."""
    unused = [{p.item for p in result.problems if p.unused} for result in results]
    unused_everywhere = set.intersection(*unused)
    for result in results:
        result.problems = [p for p in result.problems if not p.unused or p.item in unused_everywhere]


def apply_decision(item: Item, decision: Decision, found: ListFile, declaration: Declaration,
                   coverage: Coverage | None, traced: Traced | None):
    """Close `item` when the decision's condition holds, else leave it open with the reason in its note."""
    takes = f"an item of kind `{item.kind}` takes {ticks(DECISION_KEYS_OF[item.kind], ' or ')}"
    unknown = [key for key in decision.keys if key not in DECISION_KEYS]
    given = [key for key in decision.keys if key in DECISION_KEYS]
    if unknown:
        item.note = f"the decision has the unknown key {ticks(unknown, ' and ')}"
    elif not given:
        item.note = f"the decision has no decision key; {takes}"
    elif len(given) > 1:
        item.note = f"the decision has several decision keys ({ticks(given)}); exactly one is needed"
    elif given[0] not in DECISION_KEYS_OF[item.kind]:
        item.note = f"`{given[0]}` does not apply; {takes}"
    if item.note:
        return

    key, value = given[0], decision.keys[given[0]]
    text = str(value).lower() if isinstance(value, bool) else value
    shown = f"`{key}: [{', '.join(map(str, value))}]`" if isinstance(value, list) else f"`{key}: {text}`"
    failure = None
    if key == "accepted":
        if isinstance(value, str) and value.strip():
            item.closed, item.note = "accepted", value.strip()
            return
        failure = "`accepted` needs the reason as non-empty text"
    elif key == "constant":
        if value is not True:
            failure = f"{shown} fails: the value must be `true`"
        elif item.record.writers:
            writers = ticks(sorted({w.selector for w in item.record.writers}))
            failure = f"{shown} fails: the read is written by {writers}"
        elif found.partial:
            failure = f"{shown} fails: the list is partial, a writer may be missing from it"
    elif coverage is None or traced is None:
        failure = f"{shown} needs a run: it is checked against a coverage file, and none was given"
    elif key == "tracked":
        failure = tracked_failure(item.record, value, coverage, traced)
        failure = failure and f"{shown} fails: {failure}"
    elif key == "target":
        failure = target_failure(item.record, value, declaration, coverage, traced)
        failure = failure and f"{shown} fails: {failure}"

    if failure:
        item.note = failure
    else:
        item.closed = "decided"


def tracked_failure(read: Read, value, coverage: Coverage, traced: Traced) -> str | None:
    if value == "storage":
        pcs = sorted({site.pc for site in read.sites})
        accounts = set().union(*(traced.read_accounts.get(pc, set()) for pc in pcs))
        if not accounts:
            return "no traced call executed the read at pc " + ", ".join(str(pc) for pc in pcs)
        missing = sorted(accounts - coverage.indexed_contracts)
        if missing:
            return f"the read used the storage of {ticks(missing)}, which the run's `indexed_contracts` lacks"
        return None
    if isinstance(value, str) and value.startswith("attribute:") and value != "attribute:":
        name = value.removeprefix("attribute:")
        return None if name in coverage.attributes else f"the run's `attributes` have no `{name}`"
    return "the value must be `storage` or `attribute:<name>`"


def target_failure(call: Call, value, declaration: Declaration, coverage: Coverage, traced: Traced) -> str | None:
    reached = sorted(traced.call_targets.get(call.pc, ()))
    targets = [(t, "traced") for t in reached] + [(t, "constant") for t in call.constant_targets() if t not in reached]
    if not targets:
        return "the site has neither a traced target nor a constant target"
    if value == EXCLUDED_TARGET:
        excluded = declaration.excluded_on(coverage.chain)
        for target, origin in targets:
            if target not in excluded:
                return f"the {origin} target `{target}` is not an excluded contract on {coverage.chain}"
        return None
    names = {e.skeleton: e.name for e in declaration.code}
    wanted = value if isinstance(value, list) else [value]
    if not wanted:
        return "the list names no code entry"
    for name in wanted:
        if name not in names.values():
            return f"no code entry is named `{name}`"
    for target, origin in targets:
        code_skeleton = coverage.skeletons.get(target)
        if code_skeleton is None:
            return f"no code of the {origin} target `{target}` executed in the run"
        if names.get(code_skeleton) not in wanted:
            actual = f"the code entry `{names[code_skeleton]}`" if code_skeleton in names else "no code entry"
            return f"the {origin} target `{target}` has the skeleton of {actual}"
    return None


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
    elif item.kind == "call" and measured and (item.record.constant_targets() or traced.call_targets.get(item.record.pc)):
        options = ["`target: <code entry>`", "`target: excluded`"]
    accepted = "`accepted: <reason>`"
    return "closes with " + (", ".join(options) + f" or {accepted}" if options else accepted)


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

    def show(slot: int, keys: tuple[int, ...]) -> str:
        # A key at a level the list types as an address is shown as its 20 bytes.
        levels = read.keys if len(read.keys) == len(keys) else [None] * len(keys)
        return f"{slot:#x}" + "".join(f"[{key:#042x}]" if level == "address" else f"[{key:#x}]"
                                      for level, key in zip(levels, keys))

    shown = ticks(show(*access) for access in accesses[:SHOWN_MAPPING_KEYS])
    more = f" and {len(accesses) - SHOWN_MAPPING_KEYS} more" if len(accesses) > SHOWN_MAPPING_KEYS else ""
    return f"\n  - traced mapping keys, as slot[key]: {shown}{more}"


def call_variants(call: Call) -> str:
    """One sub-item per variant of a call: what the call is when its function is entered from that place."""
    lines = []
    for site, shape in call.variants:
        entered = f"entered at pc {site}" if site is not None else "entered without a jump to the function's start"
        parts = [None if shape.targets else "no constant target", shape.describe()]
        lines.append(f"\n  - {entered}: " + ", ".join(filter(None, parts)))
    return "".join(lines)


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
        lines.append(f"- `{entry.name}`, pc {', '.join(map(str, pcs))}: {shown}")
    return lines


def render_entry(chain: str, entry: CodeEntry, found: ListFile, result: EntryResult, coverage: Coverage | None,
                 traced: Traced | None, analysed: list[str]) -> list[str]:
    """The section of one code entry on one chain; `analysed` are the addresses `found` is merged from."""
    measured = traced is not None
    lines = [f"## {entry.name} on {chain}", "",
             f"- skeleton `{entry.skeleton}`, analysed at {ticks(analysed)}"]
    if measured:
        lines.append(f"- executed at {ticks(traced.addresses)}" if traced.addresses else "- not executed in the run")

    branch = [f"{result.count('branch', '', *'executed panic accepted unmeasured'.split())} feasible"]
    if measured:
        branch.append(f"{result.count('branch', 'executed')} executed")
    branch += [f"{result.count('branch', 'panic')} panic-exempt",
               f"{result.count('branch', 'accepted')} accepted", f"{result.count('branch', '')} open"]
    if not measured:
        branch.append(f"{result.count('branch', 'unmeasured')} not measured")
    ruled_out = sum(len(EDGES) - len(edges) for b in found.branches for edges in b.feasible.values())
    branch.append(f"{ruled_out} ruled out by a constant")
    lines.append("- branch edges: " + ", ".join(branch))
    for label, kind in (("reads", "read"), ("calls", "call"), ("env", "env"), ("writers", "writer")):
        lines.append(f"- {label}: {result.count(kind, 'decided', 'accepted')} decided, {result.count(kind, '')} open")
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
        if item.kind == "call":
            return call_variants(item.record)
        return traced_mapping_keys(item.record, coverage, traced) if item.kind == "read" and measured else ""

    section("Open", [f"`{i.id}` ({i.about}): {i.note or closing(i, found, traced)}{detail(i)}"
                     for i in result.items if not i.closed])
    section("Decision problems", [f"`{p.item}`: {p.text}" for p in result.problems])
    section("Accepted", [f"`{i.id}` ({i.about}): {i.note}{detail(i)}" for i in result.items if i.closed == "accepted"])
    section("Exempt panics, for information", [f"`{i.id}` ({i.about})" for i in result.items if i.closed == "panic"])
    section("Not measured, for information", [f"`{i.id}` ({i.about})" for i in result.items if i.closed == "unmeasured"])
    return lines


def render_excluded(excluded_contracts: list[Excluded], coverage: Coverage | None) -> list[str]:
    lines = []
    for excluded in excluded_contracts:
        line = f"- `{excluded.address}` ({excluded.reason}): "
        if coverage is None:
            line += "not measured"
        else:
            keys = sorted({key for code, key, _ in coverage.frames if code == excluded.address})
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
        (chain, entry.name): decide(entry, merged[chain, entry.name], declaration, runs.get(chain),
                                    traced[chain].get(entry.name))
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
    for chain in dict.fromkeys([*chains, *(e.chain for e in declaration.excluded)]):
        excluded = [e for e in declaration.excluded if e.chain == chain]
        if excluded:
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
