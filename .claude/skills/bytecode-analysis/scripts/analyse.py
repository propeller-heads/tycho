#!/usr/bin/env python3
"""Write the list file of one contract: what the given entry keys can reach in its runtime bytecode.

The bytecode is decompiled by Gigahorse in a container (image built by `gigahorse/build_image.sh`)
and queried by the Datalog client `gigahorse/rules/analysis.dl`. Every fact of the list file is derived
there; this script fetches the code, runs the toolchain, joins the client's output relations and
writes `<out>/<chain>-<address>.json` in the list-file format of `formats.md`.

usage:
  analyse.py --chain <chain> --address <0x…> [--block <n>] --out <dir> (--entry <key>... | --all-public)
             [--code <file with hex runtime bytecode>]

An entry key is a 4-byte selector (`0x1a019e37`) or `empty`. A selector the dispatcher does not
compare against is listed with what a call with an unknown selector reaches. `--all-public` lists
every selector the dispatcher compares the call data against, and `empty`. The code is read with `eth_getCode`
from the RPC in the environment variable `RPC_URL` for ethereum and `<CHAIN>_RPC_URL` for any
other chain, at `--block` or at the latest block; the URL is never printed. `--code` reads the code
from a file and needs no RPC.

Decompiler runs. The decompiler runs with its fallback configurations disabled, at its default
context depth first, then at depth 7, then at depth 6; a run that hits the memory limit or the
timeout is followed by the next. The first run that completes is used and `contract.gigahorse`
records its depth. When none completes, one more run allows the fallback configurations; its list
is marked `fallback mode` in `contract.partial`, and `memory limit` too when a run without
fallback died at the memory limit. Each run is reported on stderr with its outcome and duration.

The compiled client is kept in `.cache/` of the skill's directory. The first invocation, and the
first after a change to `gigahorse/rules/*.dl` or the image, compiles it, which takes minutes and has the
directory to itself. Analyses only read it and can run in parallel; each may use 8 GB.

What makes a list unusable, and what only qualifies it. The client reports every condition under
which its reachability could be wrong or wider than the code:

- exit 1, nothing written:
  - a reached statement uses a variable that has no possible value (`variable used without a
    value`), or a reached JUMPI has no feasible edge (`reached JUMPI with no feasible edge`):
    the fixpoint lost a value, so code behind it is missing from the list;
  - a constant that is not in canonical hex form reached a comparison (`non-canonical value`);
  - a reached JUMPI, call or environment read has no program counter (`reached JUMPI without a
    pc`, `reached call without a pc`, `reached environment read without a pc`);
  - a requested selector has a public function in the decompiler's output that is not entered
    under that selector (`listed public function not entered from the dispatcher`);
  - the toolchain failed: the image is missing, a run ended in an error, the client timed out, or
    every run failed.
- an entry of `contract.partial`; code may be missing from the list:
  - `fallback mode`, `memory limit`: see above;
  - `no public functions`: the code compares the call data against no selector;
  - `referenced unreachable block <pc>`: the decompiler found no path to the block, and a block
    reached under a listed key pushes its address;
  - `lost edge at <pc>`: the jump at `pc` has no successor in the decompiler's output (a JUMPI:
    lacks one of its two), and its target is not a constant that names a block. A JUMP among
    them is taken for a return of its function.
- an entry of `contract.diagnostics`; the list is complete but wider than the code at that point:
  - `dynamic internal call <pc>`: a jump through a function pointer, every private function is
    taken as its target;
  - `value lost by the decompiler <pc>`: a use that its definition does not dominate, the value is
    taken as unknown;
  - `selector comparison unresolved <pc>`: an operation on the selector that the analysis does
    not evaluate, its result is taken as unknown;
  - `no selector variable`: the code never reads the selector, every key reaches the same code;
  - `unmodelled storage write <pc>`: a storage write whose slot the decompiler does not name; it
    is taken as a write of every construct read;
  - `edge missing in the decompiler's graph <pc> -> <pc>`: a reached jump with a constant target
    that the decompiler's output has no successor for; the edge is added, to every copy the
    decompiler made of the target block;
  - `arguments unknown at jump into a function <pc>`: such an edge enters a function that takes
    arguments, which are taken as unknown;
  - `public function not entered from the dispatcher <selector>`: as the fatal case above, for a
    selector that was not requested.
"""

import argparse
import collections
import contextlib
import csv
import fcntl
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
from pathlib import Path
from typing import NoReturn

sys.path.insert(0, str(Path(__file__).resolve().parent))
from skeleton import code_hash, constants, parse_hex, skeleton  # noqa: E402

GIGAHORSE_COMMIT = "e5a3a26a13bb6684bf66dad68a78546bbd623473"
IMAGE = f"tycho-gigahorse:{GIGAHORSE_COMMIT[:7]}"
CLIENT_DIR = Path(__file__).resolve().parents[1] / "gigahorse" / "rules"
TOOLCHAIN = "/opt/gigahorse/gigahorse-toolchain"  # where the image holds Gigahorse
IMAGE_PROGRAMS = f"{TOOLCHAIN}/cache"  # where gigahorse/Dockerfile puts Gigahorse's own compiled programs
CACHE_DIR = Path(__file__).resolve().parents[1] / ".cache"
COMPILED_CLIENT = "analysis.dl_compiled"  # Gigahorse's name for the compiled analysis.dl

DEFAULT_CONTEXT_DEPTH = 20  # Gigahorse's own default
CONTEXT_DEPTHS = (DEFAULT_CONTEXT_DEPTH, 7, 6)
MEMORY_LIMIT = "8g"
# Seconds Gigahorse gives the decompiler, and again the client, on one contract.
ANALYSIS_TIMEOUT = 300
# Seconds until a container is killed: both phases of a run and some slack.
CONTAINER_TIMEOUT = 2 * ANALYSIS_TIMEOUT + 60
COMPILE_TIMEOUT = 1800

KEY = re.compile(r"0x[0-9a-f]{8}|empty")
EDGES = ("taken", "fallthrough")
ERROR_STRING_LENGTH_OFFSET = 0x24  # of the length word, from the start of the revert data
ERROR_STRING_DATA_OFFSET = 0x44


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


def fetch_code(chain: str, address: str, block: int | None) -> tuple[bytes, int]:
    variable = "RPC_URL" if chain == "ethereum" else f"{chain.upper()}_RPC_URL"
    url = os.environ.get(variable)
    if not url:
        fail(f"the environment variable {variable} is not set; it holds the RPC URL of {chain}")
    if block is None:
        block = int(rpc(url, "eth_blockNumber", []), 16)
    return parse_hex(rpc(url, "eth_getCode", [address, hex(block)])), block


# ----------------------------------------------------------------------------------- toolchain

def docker(*args: str, timeout: int | None = None) -> subprocess.CompletedProcess:
    return subprocess.run(["docker", *args], capture_output=True, text=True, timeout=timeout)


def return_files(directory: Path):
    """Gives the files a container wrote as root to the owner of `directory`, who has to delete them.
    The owner is read inside a container, where rootless Docker shows the host user as root."""
    finished = docker("run", "--rm", "--network", "none", "-u", "0:0", "-v", f"{directory}:/files",
                      "--entrypoint", "chown", IMAGE, "-hR", "--reference=/files", "/files")
    if finished.returncode:
        fail(f"could not change the owner of the container's files in {directory}:\n{finished.stderr.strip()}")


def gigahorse_command(container: str, run_dir: Path, name: str, mounts: tuple[str, ...] = ()) -> list[str]:
    """The arguments of `docker` for Gigahorse on `contract.hex` in `run_dir`; options may follow.
    Gigahorse compiles the programs that are missing in the image's directory."""
    return ["run", "--name", container, "--network", "none", "--memory", MEMORY_LIMIT, "-u", "0:0",
            "-v", f"{run_dir}:/analysis", "-v", f"{CLIENT_DIR}:{TOOLCHAIN}/tycho:ro", *mounts,
            "-w", "/analysis", IMAGE, "/analysis/contract.hex",
            "--cache_dir", IMAGE_PROGRAMS, "-w", f"/analysis/{name}", "-r", f"/analysis/{name}.json",
            "--reuse_datalog_bin", "-j", "1", "-T", str(ANALYSIS_TIMEOUT), "-C", f"{TOOLCHAIN}/tycho/analysis.dl"]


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
            finished = docker(*gigahorse_command(container, run_dir, "compile"), timeout=COMPILE_TIMEOUT)
            copied = docker("cp", f"{container}:{IMAGE_PROGRAMS}/{COMPILED_CLIENT}", str(CACHE_DIR / COMPILED_CLIENT))
        except subprocess.TimeoutExpired:
            docker("kill", container)
            fail(f"compiling gigahorse/rules/analysis.dl took more than {COMPILE_TIMEOUT} s")
        finally:
            docker("rm", "--force", container)
            return_files(run_dir)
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
    command = [*gigahorse_command(container, run_dir, name, client), "-cd", str(depth)]
    if not fallback:
        command.append("--disable_scalable_fallback")
    try:
        finished = docker(*command, timeout=CONTAINER_TIMEOUT)
        # The kernel kills the Datalog process that exceeds the limit, not the container, so the
        # exit code does not show it.
        out_of_memory = docker("inspect", "--format", "{{.State.OOMKilled}}", container).stdout.strip() == "true"
    except subprocess.TimeoutExpired:
        docker("kill", container)
        fail(f"the Gigahorse container ({name}) was still running after {CONTAINER_TIMEOUT} s")
    finally:
        docker("rm", "--force", container)
        return_files(run_dir)
    log = "\n".join((finished.stdout + finished.stderr).strip().splitlines()[-30:])

    if out_of_memory:
        return "memory", None, None
    results_file = run_dir / f"{name}.json"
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
    return "ok", run_dir / name / "contract" / "out", mode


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
    with compiled_client():
        outcomes = []
        for depth in CONTEXT_DEPTHS:
            outcome, relations, mode = reported_run(run_dir, depth, fallback=False)
            if outcome == "ok":
                return relations, {"commit": GIGAHORSE_COMMIT, "mode": mode, "context_depth": depth}, []
            outcomes.append(outcome)
        outcome, relations, mode = reported_run(run_dir, DEFAULT_CONTEXT_DEPTH, fallback=True)
    if outcome != "ok":
        tried = ", ".join(f"depth {d}: {o}" for d, o in zip(CONTEXT_DEPTHS, outcomes))
        fail(f"no Gigahorse run completed ({tried}, with fallback: {outcome})")
    partial = [] if mode == "default" else ["fallback mode"]
    if "memory" in outcomes:
        partial.append("memory limit")
    return relations, {"commit": GIGAHORSE_COMMIT, "mode": mode, "context_depth": DEFAULT_CONTEXT_DEPTH}, partial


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
    for pc, key, edge in relations.rows("List_BranchEdge"):
        feasible[int(pc)][key].add(edge)
    reverts_on = {int(pc): edge for pc, edge in relations.rows("List_Guard")}
    panics = collections.defaultdict(set)
    for pc, code in relations.rows("List_PanicGuard"):
        panics[int(pc)].add(code)

    # A guard has one reverting edge per copy the decompiler made of it. The reason is given when
    # all of them revert with the same string.
    targets = collections.defaultdict(set)
    for pc, target in relations.rows("List_GuardRevertTarget"):
        targets[int(pc)].add(target)
    words: dict[tuple[int, str], dict[int, set[str]]] = collections.defaultdict(lambda: collections.defaultdict(set))
    for pc, target, offset, value in relations.rows("List_GuardReasonWord"):
        words[int(pc), target][int(offset)].add(value)

    records = []
    for pc in sorted(feasible):
        record: dict = {"pc": pc}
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


def reads(relations: Relations) -> list[dict]:
    kinds = {}
    sites: dict[str, dict[tuple[int, str], set[str]]] = collections.defaultdict(lambda: collections.defaultdict(set))
    for read, kind, pc, op, key in relations.rows("List_ReadSite"):
        kinds[read] = kind
        sites[read][int(pc), op].add(key)
    key_kinds: dict[str, dict[int, set[str]]] = collections.defaultdict(lambda: collections.defaultdict(set))
    for read, level, kind in relations.rows("List_ReadKeyKind"):
        key_kinds[read][int(level)].add(kind)

    stores: dict[str, dict[str, set[int]]] = collections.defaultdict(lambda: collections.defaultdict(set))
    for read, key, pc in relations.rows("List_WriterStore"):
        stores[read][key].add(int(pc))
    checks = collections.defaultdict(set)
    for read, key, pc, check in relations.rows("List_WriterStoreCheck"):
        checks[read, key, int(pc)].add(int(check))
    check_texts = collections.defaultdict(set)
    for check, text in relations.rows("List_CallerCheck"):
        check_texts[int(check)].add(text)

    records = []
    for read in sorted(sites):
        record: dict = {"id": read, "kind": kinds[read]}
        if read in key_kinds:
            # Per nesting level, outermost first; null where the accesses do not agree on a kind.
            record["keys"] = [kinds_.pop() if kinds_ == {"address"} else None
                              for _, kinds_ in sorted(key_kinds[read].items())]
        record["sites"] = [{"pc": pc, "op": op, "entrypoints": sorted(keys, key=key_order)}
                           for (pc, op), keys in sorted(sites[read].items())]
        record["writers"] = []
        for key in sorted(stores[read], key=key_order):
            # The checks that guard every statement with which the function writes the construct.
            common = set.intersection(*(checks[read, key, pc] for pc in stores[read][key]))
            guard = " and ".join(" or ".join(sorted(check_texts[check])) for check in sorted(common))
            record["writers"].append({"selector": key, "guard": guard or None})
        records.append(record)
    return records


def calls(relations: Relations) -> list[dict]:
    ops = {}
    keys = collections.defaultdict(set)
    for pc, op, key in relations.rows("List_Call"):
        ops[int(pc)] = op
        keys[int(pc)].add(key)
    targets = collections.defaultdict(set)
    for pc, target in relations.rows("List_CallTarget"):
        targets[int(pc)].add(target)
    selectors = {int(pc): selector for pc, selector in relations.rows("List_CallSelector")}
    signatures = collections.defaultdict(set)
    for selector, signature in relations.rows("List_SelectorSignature"):
        signatures[selector].add(signature)

    records = []
    for pc in sorted(ops):
        selector = selectors.get(pc)
        names = signatures[selector] if selector else set()
        records.append({
            "id": f"call:{pc}", "pc": pc, "op": ops[pc], "entrypoints": sorted(keys[pc], key=key_order),
            "targets": sorted(targets[pc]), "selector": selector,
            # A selector with several known signatures has none that can be named.
            "signature": next(iter(names)) if len(names) == 1 else None})
    return records


def flow_order(flow: str) -> tuple[str, int, str]:
    """Orders `call:7547 target` by kind, pc and operand."""
    kind, pc, operand = re.fullmatch(r"(\w+):(\d+) (\w+)", flow).groups()
    return kind, int(pc), operand


def env(relations: Relations) -> list[dict]:
    keys = collections.defaultdict(set)
    for pc, op, key in relations.rows("List_Env"):
        keys[int(pc), op].add(key)
    flows = collections.defaultdict(set)
    for pc, op, flow in relations.rows("List_EnvFlow"):
        flows[int(pc), op].add(flow)
    return [{"id": f"env:{op}@{pc}", "pc": pc, "op": op, "entrypoints": sorted(keys[pc, op], key=key_order),
             "flows_to": sorted(flows[pc, op], key=flow_order)}
            for pc, op in sorted(keys)]


def list_file(relations: Relations, contract: dict) -> dict:
    """Joins the client's relations into the list file."""
    fatal = relations.rows("Fatal")
    if fatal:
        fail("the analysis is unusable for this contract:\n" + "\n".join(f"  {what}: {detail}" for what, detail in fatal))

    keys = sorted((key for key, in relations.rows("List_Key")), key=key_order)
    signatures = collections.defaultdict(set)
    for key, signature in relations.rows("List_KeySignature"):
        signatures[key].add(signature)

    if relations.rows("Partial_NoPublicFunctions"):
        contract["partial"].append("no public functions")
    contract["partial"] += [f"referenced unreachable block {pc}" for pc in
                            sorted(int(pc) for pc, in relations.rows("Partial_ReferencedUnreachableBlock"))]
    # A lost edge is named by the pc of its jump, or by `block <id>`; pcs first, in order.
    lost = sorted((where for where, in relations.rows("Partial_LostEdge")),
                  key=lambda where: (not where.isdigit(), int(where) if where.isdigit() else 0, where))
    contract["partial"] += [f"lost edge at {where}" for where in lost]
    contract["ruled_out"] = {key: int(edges) for key, edges in
                             sorted(relations.rows("List_RuledOut"), key=lambda row: key_order(row[0]))}
    contract["unreferenced_unreachable_blocks"] = sorted(
        int(pc) for pc, in relations.rows("List_UnreferencedUnreachableBlock"))
    contract["diagnostics"] = sorted({f"{name} {detail}".strip() for name, detail in relations.rows("List_Diagnostic")})

    return {
        "contract": contract,
        # A selector with several known signatures has none that can be named.
        "entrypoints": {key: next(iter(signatures[key])) if len(signatures[key]) == 1 else None for key in keys},
        "branches": branches(relations),
        "reads": reads(relations),
        "calls": calls(relations),
        "env": env(relations),
    }


# ---------------------------------------------------------------------------------------- main

def main() -> None:
    parser = argparse.ArgumentParser(usage=__doc__.split("usage:")[1].split("\n\n")[0])
    parser.add_argument("--chain", required=True)
    parser.add_argument("--address", required=True)
    parser.add_argument("--block", type=int)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--code", type=Path)
    keys = parser.add_mutually_exclusive_group(required=True)
    keys.add_argument("--entry", nargs="+", action="extend", metavar="KEY")
    keys.add_argument("--all-public", action="store_true")
    args = parser.parse_args()

    address = args.address.lower()
    if not re.fullmatch(r"0x[0-9a-f]{40}", address):
        parser.error(f"--address: expected 0x and 40 hex digits, found {args.address}")
    if not re.fullmatch(r"[a-z0-9_]+", args.chain):
        parser.error(f"--chain: expected a lowercase chain name, found {args.chain}")
    requested = None if args.all_public else sorted({key.lower() for key in args.entry}, key=key_order)
    for key in requested or []:
        if not KEY.fullmatch(key):
            parser.error(f"--entry: expected a selector (0x and 8 hex digits) or `empty`, found {key}")

    if args.code:
        code, block = parse_hex(args.code.read_text()), args.block
    else:
        code, block = fetch_code(args.chain, address, args.block)
    if not code:
        fail(f"{address} has no code on {args.chain}" + (f" at block {block}" if block is not None else ""))

    with tempfile.TemporaryDirectory(prefix="tycho-bytecode-analysis-") as directory:
        run_dir = Path(directory)
        (run_dir / "contract.hex").write_text(code.hex())
        # Read by gigahorse/rules/reach.dl, which names this path.
        (run_dir / "entry_keys.facts").write_text("".join(f"{key}\n" for key in requested or ["all-public"]))
        relations_dir, gigahorse, partial = decompile(run_dir)
        contract = {"chain": args.chain, "address": address, "block": block, "code_hash": code_hash(code),
                    "skeleton": skeleton(code),
                    "constants": {pc: "0x" + value.hex() for pc, value in constants(code).items()},
                    "gigahorse": gigahorse, "partial": partial}
        result = list_file(Relations(relations_dir), contract)

    args.out.mkdir(parents=True, exist_ok=True)
    path = args.out / f"{args.chain}-{address}.json"
    path.write_text(json.dumps(result, indent=1) + "\n")
    print(path)


if __name__ == "__main__":
    main()
