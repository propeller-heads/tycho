#!/usr/bin/env python3
"""The skeleton of a contract: a hash of its runtime bytecode that ignores embedded constants.

Every PUSH operand is replaced by zero bytes before hashing, so deployments that differ only in
immutables or hard-coded addresses share a skeleton, and with it every program counter. The
bytes are read as one opcode stream from offset 0, data sections included.

usage:
  skeleton.py <file with hex runtime bytecode>
"""

import hashlib
import sys
from pathlib import Path

PUSH1 = 0x60
PUSH32 = 0x7F


def skeleton(code: bytes) -> str:
    masked = bytearray(code)
    pc = 0
    while pc < len(code):
        opcode = code[pc]
        pc += 1
        if PUSH1 <= opcode <= PUSH32:
            operand_len = opcode - PUSH1 + 1
            end = min(pc + operand_len, len(code))
            masked[pc:end] = bytes(end - pc)
            pc += operand_len
    return "0x" + hashlib.sha256(masked).hexdigest()


def parse_hex(text: str) -> bytes:
    return bytes.fromhex(text.strip().removeprefix("0x"))


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    print(skeleton(parse_hex(Path(sys.argv[1]).read_text())))
