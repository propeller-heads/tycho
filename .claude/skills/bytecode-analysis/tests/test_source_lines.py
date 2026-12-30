import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts"))

from source_lines import NoSource, source_lines

# PUSH2 0x0102, ADD, STOP, with one entry of the source map each. `é` has two bytes, and offsets count bytes.
CODE = bytes.fromhex("6101020100")
VERIFIED = {
    "runtimeBytecode": {"onchainBytecode": "0x6101020100", "sourceMap": "19:5:4:-:0;30:3;:::i:1"},
    "sourceIds": {"src/Pool.sol": {"id": 4}},
    "sources": {"src/Pool.sol": {"content": "// é\ncontract A {\n  a = b;\n  return c;\n}\n"}},
}


class SourceLines(unittest.TestCase):
    def test_lines_by_program_counter(self):
        # The lines start at the bytes 0, 6, 19, 28 and 40. The operand of the PUSH2 moves ADD to pc 3. The third
        # entry repeats the place of the second.
        self.assertEqual(source_lines(VERIFIED, CODE),
                         {0: "Pool.sol:3 a = b;", 3: "Pool.sol:4 return c;", 4: "Pool.sol:4 return c;"})

    def test_generated_code_has_no_line(self):
        generated = VERIFIED["runtimeBytecode"] | {"sourceMap": "19:5:4;0:0:-1;19:5:9"}
        self.assertEqual(source_lines(VERIFIED | {"runtimeBytecode": generated}, CODE), {0: "Pool.sol:3 a = b;"})

    def test_other_bytecode_is_refused(self):
        with self.assertRaisesRegex(NoSource, "other bytecode"):
            source_lines(VERIFIED, bytes.fromhex("6101020101"))

    def test_a_contract_without_a_source_map(self):
        with self.assertRaisesRegex(NoSource, "no source map"):
            source_lines(VERIFIED | {"runtimeBytecode": {"sourceMap": None, "onchainBytecode": "0x00"}}, CODE)


if __name__ == "__main__":
    unittest.main()
