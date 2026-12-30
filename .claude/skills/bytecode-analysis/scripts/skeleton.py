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
constant too. The compiler version next to it stays part of the skeleton.

usage:
  skeleton.py <file with hex runtime bytecode>
"""

import hashlib
import re
import sys
from pathlib import Path

PUSH1 = 0x60
PUSH32 = 0x7F
# The end of the code: a CBOR map with the hash, which is the group, and the compiler version, and its length.
METADATA = re.compile(rb"\xa2\x64ipfs\x58\x22\x12\x20(.{32})\x64solc\x43.{3}\x00\x33\Z"
                      rb"|\xa2\x65bzzr1\x58\x20(.{32})\x64solc\x43.{3}\x00\x32\Z", re.DOTALL)


def constants(code: bytes) -> dict[int, bytes]:
    """The operand of every PUSH32 by the pc of its opcode, shorter where the code ends in it, and the hash in
    the metadata by the offset of the byte before it."""
    found = {}
    metadata = METADATA.search(code)
    end = metadata_start(code)
    pc = 0
    while pc < end:
        opcode = code[pc]
        operand_len = opcode - PUSH1 + 1 if PUSH1 <= opcode <= PUSH32 else 0
        if opcode == PUSH32:
            found[pc] = code[pc + 1:min(pc + 1 + operand_len, end)]
        pc += 1 + operand_len
    if metadata:
        found[metadata.start(metadata.lastindex) - 1] = metadata[metadata.lastindex]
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
