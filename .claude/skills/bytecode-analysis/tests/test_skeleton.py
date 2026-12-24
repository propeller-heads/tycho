import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts"))

from skeleton import constants, parse_hex, skeleton

# The expected hashes are the output of `printf <hex> | xxd -r -p | sha256sum`.


class SkeletonTest(unittest.TestCase):
    def test_32_byte_operands_are_masked(self):
        # PUSH32 aa…aa ADD hashes as the bytes 7f, 32 zero bytes, 01.
        self.assertEqual(skeleton(parse_hex("0x7f" + "aa" * 32 + "01")),
                         "0xbcae8ee852fdf922af66a60925f1591672c128ca1db40815de73702885d44fdf")

    def test_shorter_operands_are_kept(self):
        # PUSH1 01 PUSH1 02 ADD hashes as it is.
        self.assertEqual(skeleton(parse_hex("6001600201")),
                         "0x1055a98d03597ccf20bed20e68f3fd4a86a978537cc62c1df96782625ff33c77")

    def test_push_cut_off_by_the_end_of_the_code(self):
        # PUSH1 01 PUSH32 with two operand bytes hashes as the bytes 60 01 7f 00 00.
        self.assertEqual(skeleton(parse_hex("60017faabb")),
                         "0x0f154d77bbff44862aaeb47fdb18a3d9b84f71ffaddac7738b2f755a338ee258")
        self.assertEqual(skeleton(parse_hex("60017f")),
                         "0xc2b9a8acac64c9453def32894478d62b54db12a28e926b8a924a2c1229aebd10")

    def test_contracts_that_read_different_slots_differ(self):
        # PUSH1 01 SLOAD and PUSH1 02 SLOAD.
        self.assertNotEqual(skeleton(parse_hex("600154")), skeleton(parse_hex("600254")))

    def test_constants_by_program_counter(self):
        # The 7f at offset 1 is the operand of a PUSH1, the PUSH32 is at offset 2.
        self.assertEqual(constants(parse_hex("607f7f" + "bb" * 32 + "00")), {2: b"\xbb" * 32})


if __name__ == "__main__":
    unittest.main()
