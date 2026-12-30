#!/usr/bin/env python3
"""The skeleton of a contract: a hash of its runtime bytecode that ignores the 32-byte constants.

Every PUSH32 operand is replaced by zero bytes before hashing. Solidity compiles an immutable to a
PUSH32 whatever its type, so deployments of one contract with other immutables share a skeleton,
and with it every opcode and program counter. A 32-byte literal of the source (an event topic, a
role, a hashed slot) is a PUSH32 as well: contracts with one skeleton can differ in those too, and
`constants` names every value they can differ in. The bytes are read as one opcode stream from
offset 0, data sections included.

The metadata that solc puts behind the code holds a hash of the sources and settings, which a changed
comment changes. When the code ends in exactly one of the layouts of `METADATA`, that hash is a
constant too, and so is the compiler version next to it.

usage:
  skeleton.py <file with hex runtime bytecode>
"""

import hashlib
import re
import sys
from collections.abc import Iterator
from pathlib import Path

PUSH1 = 0x60
PUSH32 = 0x7F
# The end of the code: a CBOR map with the hash and the compiler version, which are the groups, and its length.
METADATA = re.compile(rb"\xa2(?:\x64ipfs\x58\x22\x12\x20|\x65bzzr1\x58\x20)(.{32})\x64solc\x43(.{3})\x00[\x32\x33]\Z",
                      re.DOTALL)


def pushes(code: bytes) -> Iterator[tuple[int, bytes]]:
    """The pc and the operand of every PUSH1 to PUSH32, the operand shorter where the code ends in it."""
    pc = 0
    while pc < len(code):
        operand_len = code[pc] - PUSH1 + 1 if PUSH1 <= code[pc] <= PUSH32 else 0
        if operand_len:
            yield pc, code[pc + 1:pc + 1 + operand_len]
        pc += 1 + operand_len


def constants(code: bytes) -> dict[int, bytes]:
    """The operand of every PUSH32 by the pc of its opcode, shorter where the code ends in it, and the hash and
    the compiler version in the metadata by the offset of the byte before each."""
    metadata = METADATA.search(code)
    found = {pc: operand for pc, operand in pushes(code[:metadata_start(code)]) if code[pc] == PUSH32}
    if metadata:
        found |= {metadata.start(group) - 1: metadata[group] for group in (1, 2)}
    return found


def metadata_start(code: bytes) -> int:
    """Where the metadata begins, the length of the code when it has none that is recognised."""
    metadata = METADATA.search(code)
    return metadata.start() if metadata else len(code)


def skeleton(code: bytes) -> str:
    masked = bytearray(code)
    for pc, operand in constants(code).items():
        masked[pc + 1:pc + 1 + len(operand)] = bytes(len(operand))
    return code_hash(bytes(masked))


def code_hash(code: bytes) -> str:
    return "0x" + hashlib.sha256(code).hexdigest()


def parse_hex(text: str) -> bytes:
    return bytes.fromhex(text.strip().removeprefix("0x"))


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    print(skeleton(parse_hex(Path(sys.argv[1]).read_text())))
