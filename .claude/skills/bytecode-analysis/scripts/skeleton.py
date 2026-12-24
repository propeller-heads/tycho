#!/usr/bin/env python3
"""The skeleton of a contract: a hash of its runtime bytecode that ignores the 32-byte constants.

Every PUSH32 operand is replaced by zero bytes before hashing. Solidity compiles an immutable to a
PUSH32 whatever its type, so deployments of one contract with other immutables share a skeleton,
and with it every opcode and program counter. A 32-byte literal of the source (an event topic, a
role, a hashed slot) is a PUSH32 as well: contracts with one skeleton can differ in those too, and
`constants` names every value they can differ in. The bytes are read as one opcode stream from
offset 0, data sections included.

usage:
  skeleton.py <file with hex runtime bytecode>
"""

import hashlib
import sys
from pathlib import Path

PUSH1 = 0x60
PUSH32 = 0x7F


def constants(code: bytes) -> dict[int, bytes]:
    """The operand of every PUSH32 by the pc of its opcode, shorter where the code ends in it."""
    found = {}
    pc = 0
    while pc < len(code):
        opcode = code[pc]
        operand_len = opcode - PUSH1 + 1 if PUSH1 <= opcode <= PUSH32 else 0
        if opcode == PUSH32:
            found[pc] = code[pc + 1:pc + 1 + operand_len]
        pc += 1 + operand_len
    return found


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
