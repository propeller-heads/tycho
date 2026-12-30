"""The source line behind every program counter of a contract that is verified on Sourcify.

Sourcify gives the sources and the compiler's source map, which has one entry per opcode of the runtime bytecode.
"""

import json
import urllib.error
import urllib.request

PUSH1 = 0x60
PUSH32 = 0x7F
SOURCIFY = "https://sourcify.dev/server/v2/contract/{chain_id}/{address}?fields=" \
           "runtimeBytecode.sourceMap,runtimeBytecode.onchainBytecode,sources,sourceIds"
SHOWN_CHARACTERS = 100


class NoSource(Exception):
    """There are no source lines for a contract."""


def fetch(chain_id: int, address: str) -> dict:
    try:
        with urllib.request.urlopen(SOURCIFY.format(chain_id=chain_id, address=address), timeout=60) as response:
            return json.load(response)
    except urllib.error.HTTPError as e:
        raise NoSource("not verified on Sourcify" if e.code == 404 else f"Sourcify answered with status {e.code}") from e
    except (urllib.error.URLError, TimeoutError, json.JSONDecodeError) as e:
        raise NoSource(f"Sourcify did not answer: {type(e).__name__}") from e


def source_lines(verified: dict, code: bytes) -> dict[int, str]:
    """`<file>:<line> <text of the line>` by pc, for the opcodes that come from a source file."""
    runtime = verified["runtimeBytecode"] or {}
    if not runtime.get("sourceMap"):
        raise NoSource("Sourcify has no source map of it")
    if runtime["onchainBytecode"].lower() != "0x" + code.hex():
        raise NoSource("Sourcify has other bytecode at this address")
    paths = {source["id"]: path for path, source in verified["sourceIds"].items()}
    contents = {path: source["content"].encode() for path, source in verified["sources"].items()}

    lines = {}
    pc = 0
    current = ["0", "0", "-1"]  # start, length and file; an empty or missing field repeats the previous entry's
    for entry in runtime["sourceMap"].split(";"):
        if pc >= len(code):
            break
        for position, value in enumerate(entry.split(":")[:3]):
            current[position] = value or current[position]
        start, file = int(current[0]), int(current[2])
        if file in paths:  # code that the compiler generates has no file, or one that is not a source
            content = contents[paths[file]]
            begin = content.rfind(b"\n", 0, start) + 1
            text = content[begin:].partition(b"\n")[0].decode().strip()[:SHOWN_CHARACTERS]
            lines[pc] = f"{paths[file].rpartition('/')[2]}:{content.count(b'\n', 0, start) + 1} {text}"
        opcode = code[pc]
        pc += 1 + (opcode - PUSH1 + 1 if PUSH1 <= opcode <= PUSH32 else 0)
    return lines
