import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts"))

from skeleton import parse_hex, skeleton


class SkeletonTest(unittest.TestCase):
    def test_push_operands_are_masked(self):
        # PUSH1 01 PUSH1 02 ADD hashes as the bytes 60 00 60 00 01.
        self.assertEqual(
            skeleton(parse_hex("0x6001600201")),
            "0xe168059119bf196f24c8f42de0596d2d58bc44d767ae1dacb8d6665cf52d3c96",
        )

    def test_multi_byte_operand_is_not_read_as_opcodes(self):
        # STOP PUSH2 aabb JUMPDEST hashes as the bytes 00 61 00 00 5b.
        self.assertEqual(
            skeleton(parse_hex("0061aabb5b")),
            "0xc2faf0880f85f6e480fb12754409c6c0dd45c49e4de70eb877815fe0c19d0e68",
        )

    def test_push_cut_off_by_the_end_of_the_code(self):
        # PUSH1 01 PUSH32 with no operand bytes hashes as the bytes 60 00 7f.
        self.assertEqual(
            skeleton(parse_hex("60017f")),
            "0x748d322d9867b15f141ced70496f2c383fbf90bc1e30dc83d4957bdcb12f7489",
        )

    def test_only_operands_are_ignored(self):
        self.assertEqual(skeleton(parse_hex("6001600201")), skeleton(parse_hex("60ff60ee01")))
        self.assertNotEqual(skeleton(parse_hex("6001600201")), skeleton(parse_hex("6001600202")))


if __name__ == "__main__":
    unittest.main()
