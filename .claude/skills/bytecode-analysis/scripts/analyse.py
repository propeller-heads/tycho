#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = ["pyyaml>=6,<7", "pycryptodome>=3,<4"]
# ///
"""Write the lists of an executor and of every contract its calls reach: what a swap can do in their bytecode.

The bytecode is decompiled by Gigahorse in a container (image built by `gigahorse/build_image.sh`)
and queried by the Datalog client `gigahorse/rules/analysis.dl`. Every fact of a list file is derived
there; this script fetches the code, runs the toolchain, joins the client's output relations and
writes `<out>/<chain>-<address>.json` for each contract in the list-file format of `formats.md`. Next
to it are the bytecode (`.hex`) and the decompiled code (`.tac`), and `<out>/<chain>-call-tree.txt`
has the calls.

usage:
  analyse.py --chain <chain> --address <0x…> [--block <n>] --out <dir> [--code <file with hex runtime bytecode>]
             [--declaration <file>] [--coverage <file>]

`--address` is the executor. It is entered as the router does: `swap` and `handleCallback` run on
the router's storage, `handleCallback` whenever a contract calls the router back. The router's own
code is not analysed; its address is the chain's in `router_addresses.json` of tycho-execution.

Code and storage are read at `--block`, or at the latest finalized block, from the RPC in the
environment variable `RPC_URL` for ethereum and `<CHAIN>_RPC_URL` for any other chain. The block is
recorded in `contract.block` of the lists: pass it to further runs whose lists have to describe the
same state. `--code` gives the executor's code. Code that the coverage file holds is taken from there.

A call's target that is a constant of the code is followed, and so is one read from a storage slot,
with the value the slot holds. A call to the caller goes to the contracts found to call the function.
Any other target needs an example, which can come from
  - `--coverage`: the calls a range run made, from the coverage file of the chain;
  - `--declaration`: `examples` in the declaration file, single calls and transactions, whose calls are
    traced (the RPC has to support `debug_traceTransaction`).
An example adds to what is found without it. `excluded` in the declaration file names the contracts
that are not entered. `formats.md` defines both files. The calls that lack an example are printed at
the end, and the exit code is 1.

The entries of a contract that is verified on Sourcify have the line of the source they come from
(`source`). This sends the addresses of the contracts to Sourcify.

An entry key is a 4-byte selector (`0x1a019e37`) or `empty`. A selector the dispatcher does not
compare against is listed with what a call with an unknown selector reaches.

Code that runs on the storage of another contract by DELEGATECALL can write what that contract
reads. Such code is analysed for every function the call can enter, and its writers are added to the
lists. What was not found of it is an entry of `contract.partial`.

Decompiler runs. The decompiler runs with its fallback configurations disabled, at its default
context depth first, then at depth 7, then at depth 6; a run that hits the memory limit or the
timeout is followed by the next. The first run that completes is used and `contract.gigahorse`
records its depth. When none completes, one more run allows the fallback configurations; its list
is marked `fallback mode` in `contract.partial`, and `memory limit` too when a run without
fallback died at the memory limit. Each run is reported on stderr with its outcome and duration.

The compiled client is kept in `.cache/` of the skill's directory. The first invocation, and the
first after a change to `gigahorse/rules/*.dl` or the image, compiles it, which takes minutes and has the
directory to itself. Analyses only read it and can run in parallel; each may use 8 GB.

The script exits with 1 and writes nothing when
  - a reached statement uses a variable that has no possible value, or a reached JUMPI has no
    feasible edge: the fixpoint lost a value, so code behind it is missing from the list;
  - a constant that is not in canonical hex form reached a comparison;
  - a reached JUMPI, call or environment read has no program counter;
  - a listed statement is in the metadata that the compiler puts behind the code;
  - a requested selector has a public function in the decompiler's output that is not entered
    under that selector;
  - the toolchain failed: the image is missing, a run ended in an error, the client timed out, or
    every run failed.
Conditions that leave the list usable are in its `contract.partial` and `contract.diagnostics`,
which `formats.md` describes.
"""

import argparse
import collections
import contextlib
import copy
import csv
import dataclasses
import fcntl
import functools
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from typing import NoReturn

import yaml
from Crypto.Hash import keccak

sys.path.insert(0, str(Path(__file__).resolve().parent))
from skeleton import code_hash, constants, metadata_start, parse_hex, pushes, skeleton  # noqa: E402
from source_lines import NoSource, fetch, source_lines  # noqa: E402

GIGAHORSE_COMMIT = "e5a3a26a13bb6684bf66dad68a78546bbd623473"
CLIENT_DIR = Path(__file__).resolve().parents[1] / "gigahorse" / "rules"
# The start of the hash of the patch that gigahorse/build_image.sh applies to that commit.
GIGAHORSE_PATCH = hashlib.sha256((CLIENT_DIR.parent / "shared_code.patch").read_bytes()).hexdigest()[:7]
IMAGE = f"tycho-gigahorse:{GIGAHORSE_COMMIT[:7]}-{GIGAHORSE_PATCH}"
TOOLCHAIN = "/opt/gigahorse/gigahorse-toolchain"  # where the image holds Gigahorse
IMAGE_PROGRAMS = f"{TOOLCHAIN}/cache"  # where gigahorse/Dockerfile puts Gigahorse's own compiled programs
RESULTS = "/results"  # where a run writes in its container
CACHE_DIR = Path(__file__).resolve().parents[1] / ".cache"
COMPILED_CLIENT = "analysis.dl_compiled"  # Gigahorse's name for the compiled analysis.dl

DEFAULT_CONTEXT_DEPTH = 20  # Gigahorse's own default
CONTEXT_DEPTHS = (DEFAULT_CONTEXT_DEPTH, 7, 6)
# Most contracts need less than 5 GB. On a few the decompiler grows until it hits any limit and completes at a
# smaller context depth. The limit is a fixed number because it decides the depth, and with it the list.
MEMORY_LIMIT = "8g"
# Seconds Gigahorse gives the decompiler, and again the client, on one contract.
ANALYSIS_TIMEOUT = 300
# Seconds until a container is killed: both phases of a run and some slack.
CONTAINER_TIMEOUT = 2 * ANALYSIS_TIMEOUT + 60
COMPILE_TIMEOUT = 1800

KEY = re.compile(r"0x[0-9a-f]{8}|empty")
TRANSACTION = re.compile(r"0x[0-9a-f]{64}")
ADDRESS = re.compile(r"0x[0-9a-f]{40}")
UNMODELLED = "unmodelled"  # begins the name of an access that the decompiler has no construct for
TRANSIENT = "transient."  # in front of the name of a construct of transient storage
MAX_ARRAY_SLOTS = 2**64  # solc limits the length of a dynamic array to this
HASHED_SLOT = 2**64  # a constant slot from here on is a hash, and not a position in the storage layout
JUMPDEST = 0x5B
MAX_STRUCT_SLOTS = 2**16  # gigahorse/rules/storage.dl has no larger offset in a struct
SMALL_KEYS = 256  # the numbers below it are tried as the key of any mapping
MAX_HASHES = 3_000_000  # tried per mapping, about ten seconds
# The slots of EIP-1967 for the implementation, the admin and the beacon of a proxy.
PROXY_SLOTS = {0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc,
               0xb53127684a568b3173ae13b9f8a6016e243e63b6e8ee1178d6a717850b5d6103,
               0xa3f0ad74e5423aebfd80d3ef4346578335a9a72aeaee59ff6cb3582b35133d50}
ROUTERS = Path(__file__).resolve().parents[4] / "crates" / "tycho-execution" / "config" / "router_addresses.json"
# The functions of an executor by how the router (`Dispatcher.sol`) uses them. With DELEGATECALL:
SWAP, HANDLE_CALLBACK = "0x6df0e4a8", "0x7003fdf4"
# With STATICCALL: getTransferData and fundsExpectedAddress before a swap, getCallbackTransferData in a callback.
BEFORE_SWAP, CALLBACK_TRANSFER = ("0xa5a38e98", "0xa44abc53"), "0xee3dbf9b"
SHARES_STORAGE = ("DELEGATECALL", "CALLCODE")  # the calls that run other code on the caller's storage
EDGES = ("taken", "fallthrough")
ERROR_STRING_LENGTH_OFFSET = 0x24  # of the length word, from the start of the revert data
ERROR_STRING_DATA_OFFSET = 0x44


class Unusable(Exception):
    """The analysis gives no list for a contract."""


def fail(message: str) -> NoReturn:
    sys.exit(f"analyse.py: {message}")


# ------------------------------------------------------------------------------------ bytecode

def rpc(url: str, method: str, params: list):
    request = urllib.request.Request(
        url, json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode(),
        {"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            answer = json.load(response)
    except (urllib.error.URLError, TimeoutError, json.JSONDecodeError) as e:
        # The exception text can hold the URL, which carries the key.
        fail(f"{method} failed: {type(e).__name__}")
    if "result" not in answer:
        fail(f"{method} failed: {json.dumps(answer.get('error'))}")
    return answer["result"]


@functools.cache
def rpc_url(chain: str) -> str:
    variable = "RPC_URL" if chain == "ethereum" else f"{chain.upper()}_RPC_URL"
    url = os.environ.get(variable)
    if not url:
        fail(f"the environment variable {variable} is not set; it holds the RPC URL of {chain}")
    return url


@functools.cache
def fetch_code(chain: str, address: str, block: int) -> bytes:
    return parse_hex(rpc(rpc_url(chain), "eth_getCode", [address, hex(block)]))


@functools.cache
def fetch_slot(chain: str, address: str, slot: int, block: int) -> int:
    return int(rpc(rpc_url(chain), "eth_getStorageAt", [address, hex(slot), hex(block)]), 16)


# ----------------------------------------------------------------------------------- toolchain

def docker(*args: str, timeout: int | None = None) -> subprocess.CompletedProcess:
    return subprocess.run(["docker", *args], capture_output=True, text=True, timeout=timeout)


def gigahorse_command(container: str, run_dir: Path, mounts: tuple[str, ...] = ()) -> list[str]:
    """The arguments of `docker` for Gigahorse on `contract.hex` in `run_dir`; options may follow.
    The results stay in the container, for `docker cp`, which creates files of the user who calls it.
    Gigahorse compiles the programs that are missing in the image's directory."""
    return ["run", "--name", container, "--network", "none", "--memory", MEMORY_LIMIT, "-u", "0:0",
            "-v", f"{run_dir}:/analysis:ro", "-v", f"{CLIENT_DIR}:{TOOLCHAIN}/tycho:ro", *mounts,
            "-w", RESULTS, IMAGE, "/analysis/contract.hex",
            "--cache_dir", IMAGE_PROGRAMS, "-w", f"{RESULTS}/work", "-r", f"{RESULTS}/results.json",
            "--reuse_datalog_bin", "-j", "1", "-T", str(ANALYSIS_TIMEOUT),
            "-C", f"{TOOLCHAIN}/tycho/analysis.dl,{TOOLCHAIN}/clients/visualizeout.py"]


def rules_version() -> str:
    """Identifies what the compiled client depends on: the image and the client's rules."""
    version = hashlib.sha256(IMAGE.encode())
    for path in sorted(CLIENT_DIR.glob("*.dl")):
        version.update(f"\n{path.name}\n".encode() + path.read_bytes())
    return version.hexdigest()


def compile_client():
    """Compiles the client by a run on a contract of one STOP and copies the program into the cache."""
    container = f"tycho-bytecode-analysis-{os.getpid()}-compile"
    started = time.monotonic()
    print("analyse.py: compiling gigahorse/rules/analysis.dl, this takes minutes", file=sys.stderr)
    with tempfile.TemporaryDirectory(prefix="tycho-bytecode-analysis-") as directory:
        run_dir = Path(directory)
        (run_dir / "contract.hex").write_text("00")
        (run_dir / "entry_keys.facts").write_text("empty\n")
        try:
            finished = docker(*gigahorse_command(container, run_dir), timeout=COMPILE_TIMEOUT)
            copied = docker("cp", f"{container}:{IMAGE_PROGRAMS}/{COMPILED_CLIENT}", str(CACHE_DIR / COMPILED_CLIENT))
        except subprocess.TimeoutExpired:
            docker("kill", container)
            fail(f"compiling gigahorse/rules/analysis.dl took more than {COMPILE_TIMEOUT} s")
        finally:
            docker("rm", "--force", container)
    if finished.returncode or copied.returncode:
        log = "\n".join((finished.stdout + finished.stderr + copied.stderr).strip().splitlines()[-30:])
        fail(f"compiling gigahorse/rules/analysis.dl failed:\n{log}")
    print(f"analyse.py: compiled gigahorse/rules/analysis.dl ({time.monotonic() - started:.0f} s)", file=sys.stderr)


@contextlib.contextmanager
def compiled_client():
    """Keeps the client compiled from the current rules in the cache, compiling it when it is not there."""
    CACHE_DIR.mkdir(exist_ok=True)
    version_file = CACHE_DIR / "version"

    def current() -> bool:
        return version_file.is_file() and version_file.read_text() == rules_version()

    with open(CACHE_DIR / "lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_SH)
        # Changing the kind of a lock gives it up in between, so the version is read again after each change.
        while not current():
            fcntl.flock(lock, fcntl.LOCK_EX)
            if not current():
                version = rules_version()
                version_file.unlink(missing_ok=True)
                compile_client()
                version_file.write_text(version)
            fcntl.flock(lock, fcntl.LOCK_SH)
        yield


def run_gigahorse(run_dir: Path, depth: int, fallback: bool) -> tuple[str, Path | None, str | None]:
    """One decompiler and client run in a container. Returns the outcome (`ok`, `memory`,
    `timeout`), and for `ok` the directory with the client's relations and the decompiler mode."""
    name = f"depth-{depth}" + ("-fallback" if fallback else "")
    container = f"tycho-bytecode-analysis-{os.getpid()}-{name}"
    client = ("-v", f"{CACHE_DIR / COMPILED_CLIENT}:{IMAGE_PROGRAMS}/{COMPILED_CLIENT}:ro")
    command = [*gigahorse_command(container, run_dir, client), "-cd", str(depth)]
    if not fallback:
        command.append("--disable_scalable_fallback")
    try:
        finished = docker(*command, timeout=CONTAINER_TIMEOUT)
        # The kernel kills the Datalog process that exceeds the limit, not the container, so the
        # exit code does not show it.
        out_of_memory = docker("inspect", "--format", "{{.State.OOMKilled}}", container).stdout.strip() == "true"
        copied = docker("cp", f"{container}:{RESULTS}", str(run_dir / name))
    except subprocess.TimeoutExpired:
        docker("kill", container)
        fail(f"the Gigahorse container ({name}) was still running after {CONTAINER_TIMEOUT} s")
    finally:
        docker("rm", "--force", container)
    log = "\n".join((finished.stdout + finished.stderr).strip().splitlines()[-30:])

    if out_of_memory:
        return "memory", None, None
    results_file = run_dir / name / "results.json"
    if copied.returncode:
        fail(f"could not copy the results of Gigahorse ({name}):\n{copied.stderr.strip()}")
    if finished.returncode or not results_file.is_file():
        fail(f"Gigahorse ({name}) failed with exit code {finished.returncode}:\n{log}")
    results = json.loads(results_file.read_text())
    if len(results) != 1:
        fail(f"Gigahorse ({name}) reported {len(results)} contracts, expected 1:\n{log}")
    _, _, flags, analytics = results[0]
    if "TIMEOUT" in flags:
        return "timeout", None, None
    if flags:
        fail(f"Gigahorse ({name}) reported {', '.join(flags)}:\n{log}")
    mode = {"DefaultDecomp": "default", "ScalableDecomp": "scalable",
            "LastResortDecomp": "last resort"}.get(analytics["decompiler_config"])
    if mode is None:
        fail(f"Gigahorse ({name}) ran in the unknown configuration {analytics['decompiler_config']!r}")
    return "ok", run_dir / name / "work" / "contract" / "out", mode


def reported_run(run_dir: Path, depth: int, fallback: bool) -> tuple[str, Path | None, str | None]:
    """`run_gigahorse`, with a line on stderr that says how the run ended and how long it took."""
    started = time.monotonic()
    outcome, relations, mode = run_gigahorse(run_dir, depth, fallback)
    ended = {"ok": f"completed in {mode} mode", "memory": f"hit the memory limit of {MEMORY_LIMIT}",
             "timeout": f"hit the timeout of {ANALYSIS_TIMEOUT} s"}[outcome]
    print(f"analyse.py: Gigahorse at context depth {depth}{', fallback allowed' if fallback else ''}: "
          f"{ended} ({time.monotonic() - started:.0f} s)", file=sys.stderr)
    return outcome, relations, mode


def decompile(run_dir: Path) -> tuple[Path, dict, list[str]]:
    """Runs Gigahorse by the policy in the module docstring. Returns the directory with the
    client's relations, the `contract.gigahorse` record and the partial reasons of the run."""
    if docker("image", "inspect", IMAGE).returncode:
        fail(f"the image {IMAGE} does not exist; build it with {CLIENT_DIR.parent / 'build_image.sh'}")

    def record(mode: str, depth: int) -> dict:
        return {"commit": GIGAHORSE_COMMIT, "patch": GIGAHORSE_PATCH, "mode": mode, "context_depth": depth}

    with compiled_client():
        outcomes = []
        for depth in CONTEXT_DEPTHS:
            outcome, relations, mode = reported_run(run_dir, depth, fallback=False)
            if outcome == "ok":
                return relations, record(mode, depth), []
            outcomes.append(outcome)
        outcome, relations, mode = reported_run(run_dir, DEFAULT_CONTEXT_DEPTH, fallback=True)
    if outcome != "ok":
        tried = ", ".join(f"depth {d}: {o}" for d, o in zip(CONTEXT_DEPTHS, outcomes))
        raise Unusable(f"no Gigahorse run completed ({tried}, with fallback: {outcome})")
    partial = [] if mode == "default" else ["fallback mode"]
    if "memory" in outcomes:
        partial.append("memory limit")
    return relations, record(mode, DEFAULT_CONTEXT_DEPTH), partial


# ------------------------------------------------------------------------------------- joining

class Relations:
    """The output relations of the client, one tab-separated file each."""

    def __init__(self, directory: Path):
        self.directory = directory

    def rows(self, relation: str) -> list[list[str]]:
        path = self.directory / f"{relation}.csv"
        if not path.is_file():
            fail(f"the client did not write the relation {relation} ({path})")
        with open(path, newline="") as f:
            return list(csv.reader(f, delimiter="\t", quoting=csv.QUOTE_NONE))


def decompiled_code(relations: Relations, tac: str) -> str:
    """The decompiler's text with the pc behind each statement: the decompiler renumbers what it copies or moves."""
    pcs = dict(relations.rows("StmtPc"))
    lines = []
    for line in tac.splitlines():
        pc = pcs.get(line.strip().partition(": ")[0])
        lines.append(f"{line.rstrip()}  // {pc}\n" if pc else f"{line.rstrip()}\n")
    return "".join(lines)


def key_order(key: str) -> tuple[int, str]:
    return (1, "") if key == "empty" else (0, key)


def error_string(words: dict[int, set[str]]) -> str | None:
    """The string of an Error(string) revert from the constant words stored at byte offsets of
    the revert data, or None when the words do not determine one printable string."""
    if any(len(values) != 1 for values in words.values()) or ERROR_STRING_LENGTH_OFFSET not in words:
        return None
    word = {offset: int(next(iter(values)), 16) for offset, values in words.items()}
    length = word[ERROR_STRING_LENGTH_OFFSET]
    data = b""
    for offset in range(ERROR_STRING_DATA_OFFSET, ERROR_STRING_DATA_OFFSET + length, 32):
        if offset not in word:
            return None
        data += word[offset].to_bytes(32, "big")
    try:
        text = data[:length].decode()
    except UnicodeDecodeError:
        return None
    return text if text and text.isprintable() else None


def branches(relations: Relations) -> list[dict]:
    feasible: dict[int, dict[str, set[str]]] = collections.defaultdict(lambda: collections.defaultdict(set))
    for pc, key, edge in relations.rows("BranchEdge"):
        feasible[int(pc, 16)][key].add(edge)
    reverts_on = {int(pc, 16): edge for pc, edge in relations.rows("Guard")}
    panics = collections.defaultdict(set)
    for pc, code in relations.rows("PanicGuardCode"):
        panics[int(pc, 16)].add(code)

    # A guard has one reverting edge per copy the decompiler made of it. The reason is given when
    # all of them revert with the same string.
    targets = collections.defaultdict(set)
    for pc, target in relations.rows("RevertTarget"):
        targets[int(pc, 16)].add(target)
    words: dict[tuple[int, str], dict[int, set[str]]] = collections.defaultdict(lambda: collections.defaultdict(set))
    for pc, target, offset, value in relations.rows("GuardReasonWord"):
        words[int(pc, 16), target][int(offset)].add(value)

    records = []
    for pc in sorted(feasible):
        record: dict = {"pc": hex(pc)}
        if pc in reverts_on:
            record |= {"kind": "guard", "reverts_on": reverts_on[pc]}
            if pc in panics:
                record["panic"] = sorted(panics[pc])
            reasons = {error_string(words[pc, target]) if (pc, target) in words else None for target in targets[pc]}
            if len(reasons) == 1 and None not in reasons:
                record["reason"] = reasons.pop()
        else:
            record["kind"] = "fork"
        record["feasible"] = {key: [edge for edge in EDGES if edge in feasible[pc][key]]
                              for key in sorted(feasible[pc], key=key_order)}
        records.append(record)
    return records


@dataclass(frozen=True)
class Write:
    """An entry key under which the code writes a construct."""
    construct: str  # the name of what it writes, `unmodelled` when the decompiler has none
    key: str


def writes(relations: Relations) -> list[Write]:
    return [Write(construct, key) for construct, key in relations.rows("Write")]


def slot_bytes(construct: str) -> tuple[str, int, int]:
    """`slot(0x1)[0:19]` as the slot and its first and last byte."""
    name, low, high = re.fullmatch(r"(.*?)(?:\[(\d+):(\d+)\])?", construct).groups()
    return name, int(low or 0), int(high or 31)


@dataclass(frozen=True)
class Slots:
    """The slots a construct can be in, `first` to `last`. They count from slot 0 of the storage, or from
    where the values of a mapping or the elements of a dynamic array (`kind`) at the slots `parent` start."""
    first: int
    last: int
    kind: str = ""
    parent: "Slots | None" = None

    def moved(self, by: int, more: int = 0) -> "Slots":
        return dataclasses.replace(self, first=self.first + by, last=self.last + by + more)

    def meet(self, other: "Slots", keys: frozenset[int]) -> bool:
        if self.kind == other.kind:
            return self.first <= other.last and other.first <= self.last \
                and (self.parent is None or self.parent.meet(other.parent, keys))
        return self.holds_constant(other, keys) or other.holds_constant(self, keys)

    def holds_constant(self, other: "Slots", keys: frozenset[int]) -> bool:
        """Whether `other` is a slot the compiler calculated for a value of this mapping under one of `keys`, or for an
        element of this dynamic array."""
        if not self.kind or other.kind or other.last < HASHED_SLOT:
            return False
        first, last = (0, MAX_ARRAY_SLOTS - 1) if self.kind == "array" else (self.first, self.last)
        return any(start + first <= other.last and other.first <= start + last
                   for start in starts(self.kind, self.parent, keys))

    def structures(self) -> "list[Slots]":
        """The mapping or dynamic array it lies in, and those around that one."""
        return [self, *self.parent.structures()] if self.parent else []

    def constant(self) -> "Slots":
        """The constant slots that the calculation of its slots begins with."""
        return self.parent.constant() if self.parent else self


@functools.cache
def starts(kind: str, parent: Slots, keys: frozenset[int]) -> list[int]:
    """Where the values of the mapping at `parent` start under each of `keys`, or the elements of the dynamic array
    there. None when these are too many to try."""
    before = starts(parent.kind, parent.parent, keys) if parent.kind else [0]
    tried = [b""] if kind == "array" else [key.to_bytes(32) for key in keys]
    if len(before) * (parent.last - parent.first + 1) * len(tried) > MAX_HASHES:
        return []
    return [int.from_bytes(keccak.new(digest_bits=256, data=key + ((start + n) % 2**256).to_bytes(32)).digest())
            for start in before for n in range(parent.first, parent.last + 1) for key in tried]


@functools.cache
def mapping_keys(code: bytes) -> frozenset[int]:
    """The values to try as a constant key of a mapping: small numbers and the constants of the code. A constant that
    is a jump target is most likely only that."""
    values = {int.from_bytes(operand) for _, operand in pushes(code)}
    return frozenset(range(SMALL_KEYS)) | {v for v in values if v >= len(code) or code[v] != JUMPDEST}


def slots(name: str) -> Slots:
    """The slots of a construct by its name without the byte range (gigahorse/rules/storage.dl)."""
    if found := re.fullmatch(r"(?:slot\()?(0x[0-9a-f]+)\)?", name):
        return Slots(int(found[1], 16), int(found[1], 16))
    if found := re.fullmatch(r"(.*)\+(\d+)", name):
        return slots(found[1]).moved(int(found[2]))
    if found := re.fullmatch(r"array\((.*), (\d+)\)", name):
        return slots(found[1]).moved(0, int(found[2]) - 1)
    if found := re.fullmatch(r"array\((.*)\)\.length", name):
        return slots(found[1])
    if found := re.fullmatch(r"(mapping|array)\((.*)\)", name):
        return Slots(0, 0, found[1], slots(found[2]))
    raise ValueError(f"no construct is named {name}")


def overlap(one: str, other: str, keys: frozenset[int]) -> bool:
    """Whether two constructs can share bytes. One storage location can have several names: the element 3 of the
    array of 9 at slot 5 is `array(0x5, 9)` where the index is a variable and `slot(0x8)` where it is a constant.
    A value of a mapping under a constant key is `slot(<hash>)`, and is recognised when `keys` has the key. An access
    the decompiler has no name for can be to any construct of the same storage."""
    if one.startswith(TRANSIENT) != other.startswith(TRANSIENT):
        return False
    one, other = one.removeprefix(TRANSIENT), other.removeprefix(TRANSIENT)
    if one.startswith(UNMODELLED) or other.startswith(UNMODELLED):
        return True
    (name, low, high), (other_name, other_low, other_high) = slot_bytes(one), slot_bytes(other)
    return low <= other_high and other_low <= high and slots(name).meet(slots(other_name), keys)


def unknown_slots(read: list[str], written: list[str], keys: frozenset[int]) -> set[str]:
    """A diagnostic for each hash that is a slot in one of the lists of constructs, when it can be a value of a
    mapping or an element of an array in the other list and nothing shows which. Transient storage has no mappings
    or arrays that solc lays out."""
    places = [[slots(slot_bytes(name)[0]) for name in names if not name.startswith((UNMODELLED, TRANSIENT))]
              for names in (read, written)]
    structures = [{dataclasses.replace(structure, first=0, last=MAX_STRUCT_SLOTS - 1)
                   for place in some for structure in place.structures()} for some in places]
    found = set()
    for some, others in zip(places, reversed(structures)):
        for slot in {place.constant() for place in some}:
            if others and slot.last >= HASHED_SLOT and slot.first not in PROXY_SLOTS \
                    and not any(s.holds_constant(slot, keys) for s in structures[0] | structures[1]):
                found.add(f"slot of unknown origin {slot.first:#x}")
    return found


def writers(read: dict, candidates: list[Write], keys: frozenset[int]) -> list[dict]:
    """The entry keys that write what `read` reads."""
    construct = read["id"].removeprefix("read:")
    found = {write.key for write in candidates if overlap(construct, write.construct, keys)}
    return [{"selector": key} for key in sorted(found, key=key_order)]


def reads(relations: Relations, mapping_keys: frozenset[int]) -> list[dict]:
    kinds = {}
    sites: dict[str, dict[tuple[int, str], set[str]]] = collections.defaultdict(lambda: collections.defaultdict(set))
    for read, kind, pc, op, key in relations.rows("ReadSite"):
        kinds[read] = kind
        sites[read][int(pc, 16), op].add(key)

    own_writes = writes(relations)
    records = []
    for read in sorted(sites):
        record: dict = {"id": read, "kind": kinds[read]}
        record["sites"] = [{"pc": hex(pc), "op": op, "entrypoints": sorted(keys, key=key_order)}
                           for (pc, op), keys in sorted(sites[read].items())]
        record["writers"] = writers(record, own_writes, mapping_keys)
        records.append(record)
    return records


def calls(relations: Relations, sites: str = "CallSite") -> list[dict]:
    """The records of the calls in `sites`: the calls of the listed keys, or with `DelegateSite` those that
    run other code on the contract's storage, under every key."""
    ops = {}
    keys = collections.defaultdict(set)
    for pc, op, key in relations.rows(sites):
        ops[int(pc, 16)] = op
        keys[int(pc, 16)].add(key)
    targets, sources = collections.defaultdict(set), collections.defaultdict(set)
    for pc, target in relations.rows("CallTarget"):
        targets[int(pc, 16)].add(target)
    for pc, source in relations.rows("TargetSource"):
        sources[int(pc, 16)].add(source)
    selectors = {int(pc, 16): selector for pc, selector in relations.rows("CallSelector")}
    forwards = {int(pc, 16) for pc, in relations.rows("ForwardsInput")}
    signatures = collections.defaultdict(set)
    for selector, signature in relations.rows("SelectorSignature"):
        signatures[selector].add(signature)

    records = []
    for pc in sorted(ops):
        selector = selectors.get(pc)
        names = signatures[selector] if selector else set()
        records.append({
            "id": f"call:{pc:#x}", "pc": hex(pc), "op": ops[pc], "entrypoints": sorted(keys[pc], key=key_order),
            "targets": sorted(targets[pc]), "unknown_from": sorted(sources[pc]), "selector": selector,
            # A selector with several known signatures has none that can be named.
            "signature": next(iter(names)) if len(names) == 1 else None,
            "forwards_input": pc in forwards})
    return records


def env(relations: Relations) -> list[dict]:
    keys = collections.defaultdict(set)
    for pc, op, key in relations.rows("EnvKey"):
        keys[int(pc, 16), op].add(key)
    return [{"id": f"env:{op}@{pc:#x}", "pc": hex(pc), "op": op, "entrypoints": sorted(keys[pc, op], key=key_order)}
            for pc, op in sorted(keys)]


def list_file(relations: Relations, contract: dict, code: bytes) -> dict:
    """Joins the client's relations into the list file."""
    fatal = relations.rows("Fatal")
    if fatal:
        raise Unusable("the analysis is unusable for this contract:\n"
                       + "\n".join(f"  {what}: {detail}" for what, detail in fatal))

    keys = sorted((key for key, in relations.rows("Listed")), key=key_order)
    signatures = collections.defaultdict(set)
    for key, signature in relations.rows("KeySignature"):
        signatures[key].add(signature)

    if relations.rows("Partial_NoPublicFunctions"):
        contract["partial"].append("no public functions")
    contract["partial"] += [f"referenced unreachable block {pc:#x}" for pc in
                            sorted(int(pc, 16) for pc, in relations.rows("Partial_ReferencedUnreachableBlock"))]
    # A lost edge is named by the pc of its jump, or by `block <id>`; pcs first, in order.
    lost = sorted((where for where, in relations.rows("Partial_LostEdge")),
                  key=lambda where: (0, int(where, 16), "") if where.startswith("0x") else (1, 0, where))
    contract["partial"] += [f"lost edge at {where}" for where in lost]
    contract["partial"] += [f"{op} at {pc} reached under no entry key" for op, pc in
                            sorted(relations.rows("Partial_UnreachedWrite"), key=lambda row: int(row[1], 16))]
    contract["unreferenced_unreachable_blocks"] = sorted(
        (pc for pc, in relations.rows("UnreferencedUnreachableBlock")), key=lambda pc: int(pc, 16))
    contract["diagnostics"] = sorted({f"{name} {detail}".strip() for name, detail in relations.rows("Diagnostic")})

    return {
        "contract": contract,
        # A selector with several known signatures has none that can be named.
        "entrypoints": {key: next(iter(signatures[key])) if len(signatures[key]) == 1 else None for key in keys},
        "branches": branches(relations),
        "reads": reads(relations, mapping_keys(code)),
        "calls": calls(relations),
        "env": env(relations),
    }


def refuse_code_in_metadata(result: dict, start: int):
    """The skeleton leaves out the hash in the metadata, which holds only when nothing there is executed."""
    sites = [*result["branches"], *result["calls"], *result["env"], *(s for r in result["reads"] for s in r["sites"])]
    if inside := sorted(int(site["pc"], 16) for site in sites if int(site["pc"], 16) >= start):
        raise Unusable(f"the code executes the compiler's metadata, at pc {', '.join(map(hex, inside))}")


@dataclass
class Analysis:
    result: dict  # the list file
    writes: list[Write]
    delegates: list[dict]  # call records
    code: bytes
    tac: str  # the decompiled code


@functools.cache
def analyse(chain: str, address: str, block: int, code: bytes, keys: tuple[str, ...]) -> Analysis:
    """One contract under the given entry keys."""
    with tempfile.TemporaryDirectory(prefix="tycho-bytecode-analysis-") as directory:
        run_dir = Path(directory)
        (run_dir / "contract.hex").write_text(code.hex())
        # Read by gigahorse/rules/reach.dl, which names this path.
        (run_dir / "entry_keys.facts").write_text("".join(f"{key}\n" for key in keys))
        relations_dir, gigahorse, partial = decompile(run_dir)
        contract = {"chain": chain, "address": address, "block": block, "code_hash": code_hash(code),
                    "skeleton": skeleton(code),
                    "constants": {hex(pc): "0x" + value.hex() for pc, value in constants(code).items()},
                    "gigahorse": gigahorse, "partial": partial}
        relations = Relations(relations_dir)
        result = list_file(relations, contract, code)
        refuse_code_in_metadata(result, metadata_start(code))
        return Analysis(result, writes(relations), calls(relations, "DelegateSite"),
                        code, decompiled_code(relations, (relations_dir / "contract.tac").read_text()))


def not_followed(site: dict, address: str | None = None) -> str:
    """The partial reason for a call whose code may write the contract's storage and is not analysed."""
    return f"writers behind {site['op']} at {site['pc']}" + (f" of {address}" if address else "") + " not listed"


# ---------------------------------------------------------------------------------- the call tree

NO_TARGET = "none"  # the target of an example for a call that is not made
ALL_KEYS = None  # as the keys of a guest: every function of it can be entered


@dataclass(frozen=True)
class Example:
    target: str  # an address, or `none` for a call that is not made
    key: str | None  # the entry key of the call's input, or the input itself when it has 1 to 3 bytes
    origin: str


UNKNOWN_CALLER = "unknown"  # who calls the router
RECORDED = {"transaction", "coverage"}  # the origins of an example that was executed


@dataclass
class Contract:
    """Code that a call reaches. `entered` has, by the account whose storage the code runs on and by the entry
    key, the accounts that CALLER can be."""
    entered: dict[str, dict[str, set[str]]] = field(
        default_factory=lambda: collections.defaultdict(lambda: collections.defaultdict(set)))

    @property
    def keys(self) -> set[str]:
        return set().union(*self.entered.values())

    @property
    def storages(self) -> set[str]:
        return set(self.entered)


def read_declaration(path: Path, chain: str) -> tuple[dict[tuple[str, str], set[Example]], list[str], set[str]]:
    """The example calls of the chain by code address and pc, its example transactions and the excluded addresses."""
    try:
        root = yaml.safe_load(path.read_text()) or {}
        examples = collections.defaultdict(set)
        given = (root.get("examples") or {}).get(chain) or {}
        if unknown := given.keys() - {"transactions", "calls"}:
            raise ValueError(f"unknown field {', '.join(sorted(unknown))} in the examples of {chain}")
        transactions = given.get("transactions") or []
        for transaction in transactions:
            if not isinstance(transaction, str) or not TRANSACTION.fullmatch(transaction.lower()):
                raise ValueError(f"expected the hash of a transaction in quotes, found {transaction!r}")
        for entry in given.get("calls") or []:
            if unknown := entry.keys() - {"code", "call", "target", "key"}:
                raise ValueError(f"unknown field {', '.join(sorted(unknown))} in an example")
            key = entry.get("key")
            target = "0x" + "0" * 40 if entry["target"] == NO_TARGET else entry["target"]
            for value, pattern in ((entry["code"], ADDRESS), (target, ADDRESS), (key or "empty", KEY)):
                if not isinstance(value, str) or not pattern.fullmatch(value.lower()):
                    raise ValueError(f"expected an address or an entry key in quotes, found {value!r} in an example")
            examples[entry["code"].lower(), hex(int(str(entry["call"]), 0))].add(
                Example(entry["target"].lower(), key and key.lower(), "example"))
        excluded = {address.lower() for address in (root.get("excluded") or {}).get(chain) or {}}
    except (OSError, yaml.YAMLError, KeyError, ValueError, AttributeError, TypeError) as e:
        fail(f"{path}: {type(e).__name__}: {e}")
    return examples, transactions, excluded


def traced_calls(chain: str, transaction: str) -> dict[tuple[str, str], set[Example]]:
    """Every call the transaction made, by the address of the code that made it and the pc."""
    url = rpc_url(chain)
    root = rpc(url, "debug_traceTransaction", [transaction, {"tracer": "callTracer"}])
    steps = rpc(url, "debug_traceTransaction",
                [transaction, {"disableStorage": True, "enableMemory": False, "enableReturnData": False}])["structLogs"]
    found = collections.defaultdict(set)
    frames, children, entered = [root], [iter(root.get("calls", []))], None
    for step in steps:
        if step["depth"] > len(frames):
            frames.append(entered)
            children.append(iter(entered.get("calls", [])))
        del frames[step["depth"]:], children[step["depth"]:]
        if step["op"] in ("CREATE", "CREATE2"):
            entered = next(children[-1], None)
        elif step["op"] in ("CALL", "CALLCODE", "DELEGATECALL", "STATICCALL"):
            entered = next(children[-1], None)
            # The call tracer has no frame for a call that ran out of gas or stack before it started.
            if entered is None:
                continue
            if int(entered["to"], 16) != int(step["stack"][-2], 16) % 2**160:
                fail(f"the two traces of {transaction} do not fit together at pc {step['pc']:#x}")
            call_input = entered.get("input", "0x")
            key = call_input[:10] if call_input != "0x" else "empty"
            found[frames[-1]["to"].lower(), hex(step["pc"])].add(Example(entered["to"].lower(), key, "transaction"))
    return found


def read_coverage(path: Path, chain: str) -> tuple[dict[tuple[str, str], set[Example]], dict[str, bytes]]:
    """The calls of a range run by the address of the code that made them and the pc, and the code by address."""
    found = collections.defaultdict(set)
    try:
        root = json.loads(path.read_text())
        if root["chain"] != chain:
            raise ValueError(f"it is of {root['chain']}, not of {chain}")
        for call in root["calls"]:
            found[call["code"], call["pc"]].add(Example(call["target"], call["selector"], "coverage"))
        codes = {address: parse_hex(code) for address, code in root["code"].items()}
    except (OSError, KeyError, ValueError, AttributeError, TypeError) as e:
        fail(f"{path}: {type(e).__name__}: {e}")
    return found, codes


def slot_address(source: str, chain: str, storage: str, block: int) -> str | None:
    """The address in the storage slot `source` names, or None when it names no slot or the slot is empty."""
    slot = re.fullmatch(r"read:slot\((0x[0-9a-f]+)\)(?:\[(\d+):\d+\])?", source)
    if not slot:
        return None
    value = fetch_slot(chain, storage, int(slot[1], 16), block) >> 8 * int(slot[2] or 0)
    return f"0x{value % 2**160:040x}" if value % 2**160 else None


class CallTree:
    """The executor `root`, run by the router, and every contract its calls reach."""

    def __init__(self, chain: str, block: int, root: str, codes: dict[str, bytes], router: str,
                 examples: dict[tuple[str, str], set[Example]], excluded: set[str]):
        self.chain, self.block, self.root, self.router = chain, block, root, router
        self.codes = codes  # by address; the code of any other contract is read from the chain
        self.examples, self.excluded = examples, excluded
        self.contracts = collections.defaultdict(Contract)
        self.contracts[root].entered[router][SWAP] = {UNKNOWN_CALLER}
        self.contracts[root].entered[root].update({key: {router} for key in BEFORE_SWAP})
        # The code that runs on the storage of an account, and with which entry keys.
        self.guests: dict[str, dict[str, set[str] | None]] = collections.defaultdict(dict)
        self.guests[router][root] = {SWAP}
        self.guests[root][root] = ALL_KEYS
        self.failed: dict[str, str] = {}
        self.lines: dict[str, set[str]] = {}
        self.missing: set[str] = set()
        self.incomplete: dict[str, dict[str, dict]] = {}  # by code address and pc: the delegates not followed

    def code(self, address: str) -> bytes:
        return self.codes[address] if address in self.codes else fetch_code(self.chain, address, self.block)

    def analysis(self, address: str) -> Analysis | None:
        if address in self.failed:
            return None
        # A contract that only writes the storage of another one has no keys of its own to list.
        keys = tuple(sorted(self.contracts[address].keys if address in self.contracts else ())) or ("empty",)
        try:
            return analyse(self.chain, address, self.block, self.code(address), keys)
        except Unusable as e:
            self.failed[address] = str(e)
            return None

    def targets(self, address: str, site: dict, storage: str) -> tuple[set[Example], list[str]]:
        """Where a call goes, and the sources of its target that only an example can give."""
        found = {Example(target, None, "constant") for target in site["targets"] if target != "unknown"}
        open_sources = []
        for source in site["unknown_from"]:
            if target := slot_address(source, self.chain, storage, self.block):
                found.add(Example(target, None, source))
            else:
                open_sources.append(source)
        return found | self.examples.get((address, site["pc"]), set()), open_sources

    def enters(self, target: str) -> str | None:
        """Why a target is not entered, or None when it is."""
        if target == NO_TARGET:
            return "not called"
        if target in self.excluded:
            return "excluded"
        return None if self.code(target) else "no code"

    def add_guest(self, storage: str, address: str, keys: set[str] | None):
        known = self.guests[storage].get(address, set())
        self.guests[storage][address] = ALL_KEYS if keys is ALL_KEYS or known is ALL_KEYS else known | keys

    def follow_calls(self, address: str):
        """Adds what the listed functions of a contract call."""
        contract = self.contracts[address]
        for storage in sorted(contract.storages):
            on_storage = contract.entered[storage]
            for site in self.analysis(address).result["calls"]:
                reached = {k: on_storage[k] for k in site["entrypoints"] if k in on_storage}
                if not reached:
                    continue
                callers = set().union(*reached.values())
                targets, open_sources = self.targets(address, site, storage)
                sample = {e.key for e in targets if e.key}
                if "CALLER" in open_sources:
                    if UNKNOWN_CALLER not in callers:
                        open_sources.remove("CALLER")
                    if not open_sources:  # the caller in an execution can be another router
                        targets = {e for e in targets if e.origin not in RECORDED}
                    targets |= {Example(caller, None, "caller") for caller in callers - {UNKNOWN_CALLER}}
                keys = {site["selector"]} if site["selector"] else set(reached) if site["forwards_input"] \
                    else set()
                place = f"{address} call {site['pc']}: {site['op']} with "
                if open_sources and not (address, site["pc"]) in self.examples:
                    self.missing.add(f"{place}a target from {', '.join(open_sources)}")
                for target in sorted({e.target for e in targets}):
                    examples = [e for e in targets if e.target == target]
                    entered = keys or {e.key for e in examples if e.key} or sample
                    why_not = "router" if target == self.router else self.enters(target)
                    names = " ".join(sorted(entered)) or "unknown selector"
                    origins = ", ".join(sorted({e.origin for e in examples}) + ([why_not] if why_not else []))
                    self.lines.setdefault(address, set()).add(
                        f"  {site['pc']:>6} {site['op']:<12} {target} {names} ({origins})")
                    if target == self.router and storage != self.router:
                        self.call_back(storage)
                    if why_not:
                        continue
                    if short := sorted(key for key in entered if not KEY.fullmatch(key)):
                        self.missing.add(f"{place}the input {', '.join(short)} to {target}, too short for an entry key")
                        continue
                    if not entered:
                        self.missing.add(f"{place}an unknown selector to {target}")
                        continue
                    runs_on = storage if site["op"] in SHARES_STORAGE else target
                    for key in entered:
                        if site["op"] != "DELEGATECALL":
                            called_by = {storage}
                        else:  # keeps the caller
                            called_by = reached[key] if site["forwards_input"] and key in reached else callers
                        self.contracts[target].entered[runs_on][key] |= called_by
                    if runs_on == target:
                        self.add_guest(runs_on, target, ALL_KEYS)

    def call_back(self, caller: str):
        """Enters the executor as the router does when an account calls it during a swap."""
        self.contracts[self.root].entered[self.root][CALLBACK_TRANSFER] |= {self.router}
        self.contracts[self.root].entered[self.router][HANDLE_CALLBACK] |= {caller}
        self.add_guest(self.router, self.root, {HANDLE_CALLBACK})

    def follow_delegates(self, storage: str, address: str, keys: set[str] | None):
        """Adds the code that a contract runs on the storage it runs on itself."""
        for site in self.analysis(address).delegates:
            reached = [k for k in site["entrypoints"] if keys is ALL_KEYS or k in keys or k == "other"]
            if not reached:
                continue
            targets, open_sources = self.targets(address, site, storage)
            followed = not open_sources
            for example in targets:
                if self.enters(example.target):
                    followed = False
                    continue
                if site["selector"]:
                    entered = {site["selector"]}
                elif site["forwards_input"] and "other" not in reached:
                    entered = set(reached)
                else:
                    entered = ALL_KEYS
                self.add_guest(storage, example.target, entered)
            if not followed:
                self.incomplete.setdefault(address, {})[site["pc"]] = site

    def build(self):
        before = None
        while before != (before := copy.deepcopy((self.contracts, self.guests))):
            self.lines, self.missing, self.incomplete = {}, set(), {}
            for address in sorted(self.contracts):
                if self.analysis(address):
                    self.follow_calls(address)
            for storage in sorted(self.guests):
                for address, keys in sorted(self.guests[storage].items()):
                    if self.analysis(address):
                        self.follow_delegates(storage, address, keys)

    def list_of(self, address: str) -> dict:
        """The list file of a contract with the writers of all code that runs on its storage."""
        result = copy.deepcopy(self.analysis(address).result)
        if self.router in self.contracts[address].storages and result["reads"]:
            result["contract"]["partial"].append("writers in the router not listed")
        written, tried = [], mapping_keys(self.code(address))
        guests: dict[str, set[str] | None] = {address: ALL_KEYS}
        for storage in self.contracts[address].storages:
            for guest, keys in self.guests[storage].items():
                known = guests.get(guest, set())
                guests[guest] = ALL_KEYS if keys is ALL_KEYS or known is ALL_KEYS else known | keys
        for guest, keys in sorted(guests.items()):
            other = guest if guest != address else None
            if guest in self.failed:
                result["contract"]["partial"].append(f"writers in {guest} not listed")
                continue
            for site in self.incomplete.get(guest, {}).values():
                result["contract"]["partial"].append(not_followed(site, other))
            written += [write.construct for write in self.analysis(guest).writes]
            if other:
                tried |= mapping_keys(self.code(guest))
                if guest not in self.contracts:  # it has no list of its own that says so
                    result["contract"]["partial"] += [
                        f"{reason} in {guest}" for reason in self.analysis(guest).result["contract"]["partial"]]
                entered = [w for w in self.analysis(guest).writes if keys is ALL_KEYS or w.key in keys | {"other"}]
                for read in result["reads"]:
                    read["writers"] += [writer | {"code": guest} for writer in writers(read, entered, tried)]
        read_constructs = [read["id"].removeprefix("read:") for read in result["reads"]]
        result["contract"]["diagnostics"] = sorted(
            {*result["contract"]["diagnostics"], *unknown_slots(read_constructs, written, tried)})
        return result

    def text(self) -> str:
        blocks = []
        for address, contract in sorted(self.contracts.items(), key=lambda item: item[0] != self.root):
            on = sorted(contract.storages - {address})
            blocks.append(f"{address} {' '.join(sorted(contract.keys, key=key_order))}"
                          + (f" on the storage of {', '.join(on)}" if on else ""))
            blocks += sorted(self.lines.get(address, ()))
        for storage, guests in sorted(self.guests.items()):
            for address in sorted(guests.keys() - self.contracts.keys()):
                blocks.append(f"{address} can write the storage of {storage}")
        return "\n".join(blocks) + "\n"


# ---------------------------------------------------------------------------------------- main

def add_source_lines(result: dict, lines: dict[int, str]):
    """Adds `source` to every record with a pc that comes from a line of the source."""
    sites = [site for read in result["reads"] for site in read["sites"]]
    for record in [*result["branches"], *sites, *result["calls"], *result["env"]]:
        if line := lines.get(int(record["pc"], 16)):
            record["source"] = line


def lines_of(chain: str, address: str, code: bytes) -> dict[int, str]:
    """The source lines of a contract, none when Sourcify does not have them."""
    try:
        return source_lines(fetch(int(rpc(rpc_url(chain), "eth_chainId", []), 16), address), code)
    except NoSource as e:
        print(f"analyse.py: no source lines for {address}: {e}", file=sys.stderr)
        return {}


def write_list(out: Path, result: dict):
    path = out / f"{result['contract']['chain']}-{result['contract']['address']}.json"
    path.write_text(json.dumps(result, indent=1) + "\n")
    print(path)


def write_code(out: Path, chain: str, address: str, analysis: Analysis):
    (out / f"{chain}-{address}.hex").write_text(f"0x{analysis.code.hex()}\n")
    (out / f"{chain}-{address}.tac").write_text(analysis.tac)


def main() -> None:
    parser = argparse.ArgumentParser(usage=__doc__.split("usage:")[1].split("\n\n")[0])
    parser.add_argument("--chain", required=True)
    parser.add_argument("--address", required=True)
    parser.add_argument("--block", type=int)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--code", type=Path)
    parser.add_argument("--declaration", type=Path)
    parser.add_argument("--coverage", type=Path)
    args = parser.parse_args()

    address = args.address.lower()
    if not ADDRESS.fullmatch(address):
        parser.error(f"--address: expected 0x and 40 hex digits, found {args.address}")
    if not re.fullmatch(r"[a-z0-9_]+", args.chain):
        parser.error(f"--chain: expected a lowercase chain name, found {args.chain}")
    router = json.loads(ROUTERS.read_text()).get(args.chain)
    if not router:
        fail(f"{ROUTERS} has no router on {args.chain}")

    examples, transactions, excluded = \
        read_declaration(args.declaration, args.chain) if args.declaration else ({}, [], set())
    executed, codes = read_coverage(args.coverage, args.chain) if args.coverage else ({}, {})
    for found in (executed, *(traced_calls(args.chain, transaction) for transaction in transactions)):
        for place, calls_made in found.items():
            examples[place] = examples.get(place, set()) | calls_made
    if args.code:
        codes[address] = parse_hex(args.code.read_text())
    block = args.block
    if block is None:
        block = int(rpc(rpc_url(args.chain), "eth_getBlockByNumber", ["finalized", False])["number"], 16)
    tree = CallTree(args.chain, block, address, codes, router.lower(), examples, excluded)
    if not tree.code(address):
        fail(f"{address} has no code on {args.chain} at block {block}")
    tree.build()
    args.out.mkdir(parents=True, exist_ok=True)
    for contract in sorted(tree.contracts):
        if contract not in tree.failed:
            result = tree.list_of(contract)
            add_source_lines(result, lines_of(args.chain, contract, tree.code(contract)))
            write_list(args.out, result)
    for contract in sorted({*tree.contracts, *(guest for guests in tree.guests.values() for guest in guests)}):
        if analysis := tree.analysis(contract):
            write_code(args.out, args.chain, contract, analysis)
    path = args.out / f"{args.chain}-call-tree.txt"
    path.write_text(tree.text())
    print(path)
    problems = [f"{contract}: {why}" for contract, why in sorted(tree.failed.items())]
    if tree.missing:
        problems.append("the targets of the calls below are not known. Add examples to the declaration file "
                        "(formats.md) and pass it with --declaration: under `transactions` real swaps of the venue, "
                        "through any router, and under `calls` each call that no such swap makes, such as the "
                        "executor's call to the pool.\n  "
                        + "\n  ".join(sorted(tree.missing)))
    if problems:
        fail("\n".join(problems))


if __name__ == "__main__":
    main()
