import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts"))

from skeleton import constants, metadata_start, parse_hex, skeleton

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

    def test_the_hash_in_the_metadata_is_masked(self):
        # STOP, INVALID and the metadata of solc 0.8.20 (ipfs) and 0.5.16 (bzzr1), hashed with 32 zero bytes for the hash.
        # A 7f in the hash is no PUSH32.
        ipfs = "00fea2646970667358221220" + "7f" * 32 + "64736f6c63430008140033"
        self.assertEqual(skeleton(parse_hex(ipfs)),
                         "0x6dcd4a4c93368929bb6e85ffb311a91e46cb80aa3c29d455c99ea680a9afd657")
        self.assertEqual(constants(parse_hex(ipfs)), {11: b"\x7f" * 32})
        self.assertEqual(metadata_start(parse_hex(ipfs)), 2)
        self.assertEqual(skeleton(parse_hex("00fea265627a7a72315820" + "bb" * 32 + "64736f6c63430005100032")),
                         "0xcffb4b54ab64b7259ade2118aa00af665f41d62b4471ea589c3931a2195016a1")

    def test_metadata_of_other_compiler_versions_differs(self):
        metadata = "00fea2646970667358221220" + "aa" * 32 + "64736f6c6343000814"
        self.assertNotEqual(skeleton(parse_hex(metadata + "0033")),
                            skeleton(parse_hex(metadata.removesuffix("14") + "150033")))

    def test_what_only_resembles_metadata_is_kept(self):
        # The same bytes with another length at the end, and with a byte behind them.
        code = "00fea2646970667358221220" + "aa" * 32 + "64736f6c63430008140033"
        self.assertEqual(skeleton(parse_hex(code[:-2] + "34")),
                         "0x907ded6eab7501d34181a2a4c41538f8985b0430855f3f0628c0ec67e0834e04")
        self.assertEqual(skeleton(parse_hex(code + "00")),
                         "0x7cbf377952ebbd86f205a181ef64ef8d5264a54b561572eb313bf9b7bdd6de0d")
        self.assertEqual(metadata_start(parse_hex(code + "00")), 56)


if __name__ == "__main__":
    unittest.main()
