"""Compiles Gigahorse's own Datalog programs into the directory given as the argument.

The Dockerfile copies it into Gigahorse's directory and runs it there. The programs are compiled
one after another, because each compiler process takes several GB of memory.
"""

import sys
from pathlib import Path

from src.runners import compile_datalog

PROGRAMS = [
    "logic/main.dl",  # the decompiler, runs on every contract
    "clientlib/function_inliner.dl",  # inlines small functions in the decompiler's output, runs on every contract
    "logic/fallback_scalable.dl",  # a less precise decompiler, for contracts on which main.dl does not complete
    "logic/last_resort.dl",  # the least precise decompiler, for when fallback_scalable.dl does not complete either
]
# What gigahorse.py passes when no option changes the macros.
MACROS = f"GIGAHORSE_DIR={Path.cwd()}/src/.. BULK_ANALYSIS="

directory = Path(sys.argv[1])
for program in PROGRAMS:
    print(f"compiling {program}", flush=True)
    compile_datalog(program, "souffle", str(directory), False, MACROS)
    if not (directory / f"{Path(program).stem}.dl_compiled").is_file():
        sys.exit(f"compiling {program} failed")
for path in directory.iterdir():
    if path.suffix != ".dl_compiled":
        path.unlink()
