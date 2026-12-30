---
name: bytecode-analysis
description: List what the contracts on the path of a swap can do, starting at our executor and following its calls (branches, storage reads and their writers, calls, environment reads), and check that a protocol-testing range run executed every branch or that what it left out is decided in the protocol's declaration file. Works on bytecode only, verified source or not. Use when integrating a venue (tycho-integrate calls it), or when asked what a swap on a contract depends on, which branches a test range misses, or to update protocols/testing/bytecode/<protocol_system>.yaml.
---

# bytecode-analysis

Two commands and one committed file:

- `scripts/analyse.py` starts at our executor and writes a **list file** for every contract its
  calls reach: every branch, storage read, call and environment read that a swap can reach, and the
  functions that write what it reads.
- `scripts/check.py` compares the list files with the **coverage file** of a protocol-testing
  range run and with the **declaration file** `protocols/testing/bytecode/<protocol_system>.yaml`,
  and fails while anything is neither executed nor decided.

`formats.md` defines the three files, the items and the decisions that close them. The docstring
of each script is its reference.

What this is and is not: the lists are an inventory, computed by a decompiler (Gigahorse) and
Datalog queries over its output, and coverage is a measurement. Together they show which code no
test executed. They do not prove that a quote executes.

## Setup

`analyse.py` runs the decompiler in a container. Build the image once (Docker, about 4 GB):

```bash
.claude/skills/bytecode-analysis/gigahorse/build_image.sh
```

The first analysis in a worktree, and the first after a change to the rules, compiles the rules
into `.cache/` of this directory, which takes minutes; later ones take seconds for most
contracts. Analyses can run in parallel; each may use 8 GB of memory, so start only as many as fit.

## Static lists

Start at our executor and follow its calls. Its runtime bytecode is in its fixture, which is built
for the address `EXECUTOR_ADDRESS` (`crates/tycho-test/src/execution/encoding.rs`). Use a fixture
built with the constructor arguments of the chain you analyse:

```bash
jq -r .runtimeBytecode protocols/testing/fixtures/<Name>.runtime.json > <run>/executor.hex
uv run --script .claude/skills/bytecode-analysis/scripts/analyse.py \
  --chain <chain> --address <EXECUTOR_ADDRESS> --code <run>/executor.hex --out <run>/bytecode
```

This writes one list per contract a call can reach, and `<chain>-call-tree.txt`. When the
command cannot find the target of a call, it does not analyse the called contract or anything that
contract calls. It then exits with 1 and prints the call. The first run normally ends this way,
because the executor takes the venue's address from the swap data. Add examples of the calls to the
declaration file (`formats.md` § Declaration file), pass it with `--declaration`, and repeat the
command until it exits with 0. Real swaps show the calls inside the venue. The call of our executor,
and any other that no past transaction makes, needs an entry of its own, with the code address and
pc the command printed:

```yaml
examples:
  base:
    transactions:
      - "0x<a swap of the venue, through any router>"
    calls:
      - code: "<EXECUTOR_ADDRESS>"
        call: 0x1d9
        target: "0x<pool>"
excluded:
  base:
    "0x<token>": traded token, the swap only needs its transfers
```

The examples decide what is analysed, and nothing reports a contract that none of them reaches.
Make sure that together they cover every contract the integration can swap through: each factory,
implementation, module or pool type that it supports, not only those the range test uses.

Every contract in which a swap executes code needs a list, except a traded token when neither the
quote nor the swap depends on more than the token moving the requested amounts. Show this once per
venue, from what the venue and our executor do with the results of their calls into the token.
Assume tokens that transfer the exact amount and don't rebase: supporting others is not
part of an integration, unless the venue is built around such a token.

Any other exclusion needs evidence and is a decision for the person. Name each contract left out,
tokens included, with its reason under `excluded` in the declaration file (`formats.md`), and pass
that with `--declaration`.

The lists cover the swap only. Code of the venue that only the simulation runs, for an amount, a
price or a limit, is not in them. The docstring of `analyse.py` describes every argument.

Read the result in this order:

1. `contract.partial`. A non-empty list means code may be missing from the lists; say so wherever
   the lists are used. The check fails until each reason is accepted, and refuses `constant` there.
   **Vyper is not supported**: the analysis loses the dispatcher of Vyper contracts, and with it
   most of a swap. Research such a contract from its source and traces, and tell the person that
   the check does not cover it.
2. `contract.diagnostics`. The list is complete there, but wider than the code. Only a `slot of
   unknown origin` can mean that writers are missing: look it up (`formats.md`).
3. `reads` with their `writers`, `calls` (one entry for a shared helper, with the
   constant targets of all its callers), `env`, then `branches`.

To look behind an entry of a list, take the first of these that answers the question:

1. The verified source. `source` of an entry names the line when the contract is verified on
   Sourcify. For one that is verified elsewhere, compile it with the same compiler and settings and
   follow the source map of the runtime bytecode.
2. `<chain>-<address>.tac`, the code as the decompiler sees it: blocks of single steps with named
   values, and the blocks before and after each. The `pc` of the lists stands at the end of a line,
   as the decompiler renumbers what it copies or moves. Search for it, do not read the file from
   the top: `grep -n '// 0x1663$' <file>.tac`. Before a write, look for a comparison with `CALLER`
   to see who may make it.
3. `<chain>-<address>.hex`, the bytecode itself, for code the decompiler lost (`lost edge`,
   `referenced unreachable block`) or a statement of the `.tac` file that looks wrong:
   `cast disassemble "$(cat <file>.hex)"`.

Both are written also for code that has no list because only its writers matter.

## Coverage and the check

1. Run the protocol's range test with coverage, once per chain it has a test file for.
   `protocols/testing/README.md` § How to Run Locally says what the run needs (database, RPC,
   Substreams key), § Coverage file what it records. `tycho-indexer` has to be on the `PATH`:

   ```bash
   cargo run --release --bin protocol-testing -- range --package <package> --chain <chain> --coverage <run>/<chain>.coverage.json
   ```

2. Empty the directory of the lists, then write them again, once per chain with its coverage file:

   ```bash
   uv run --script .claude/skills/bytecode-analysis/scripts/analyse.py \
     --chain <chain> --address <EXECUTOR_ADDRESS> --coverage <run>/<chain>.coverage.json \
     --declaration <file> --out <run>/bytecode
   ```

   The calls of the run are examples, so every pool it swapped on gets a list, and the code comes
   from the file, the executor's included. A function that a swap can call and no test entered is
   listed too: its branches are open in the check. A path that no test took can hold a call without
   a known target: the command then exits with 1, and needs an entry in `examples` as above.
3. Write `protocols/testing/bytecode/<protocol_system>.yaml` (`formats.md` § Declaration file): one
   `code` entry per skeleton in scope and, by chain, one `excluded` entry per contract left out.
4. Run the check with the coverage file of every chain and close what it lists:

   ```bash
   uv run --script .claude/skills/bytecode-analysis/scripts/check.py \
     --declaration protocols/testing/bytecode/<protocol_system>.yaml \
     --lists <run>/bytecode --coverage <run>/<chain>.coverage.json [--coverage …]
   ```

   - An **alarm** means the run executed something the lists do not have: an entry key that was not
     analysed (write the lists again with this coverage file), code that is neither declared nor
     excluded, or an edge, read or call missing from a list. The last kind is a defect of the
     analysis: report it, do not decide around it.
   - A **writer** names a function that can change what a swap reads. Look up in the source who may
     call it and which event it emits, before deciding how the integration follows the change.
     Without verified source, take both from the `.tac` file and past transactions.
   - An **open item** closes, in this order of preference: by a test case that executes it; by a
     decision the check verifies (`tracked`, `constant`); by `accepted` with a reason. The
     only swap the harness expects to fail is the one past a `hard` limit in strict mode, so the
     reverting edge of any other guard usually needs an `accepted` reason. An `accepted` decision
     and an `excluded` entry are shown to the person like a relaxed test.

A run on one chain closes nothing on another, also where the skeleton is the same. On one chain,
contracts with one skeleton are checked together: what any of them can do has to be executed on one
of them or decided. The summary ends with the constants they differ in. Read them: a fee or a limit
that differs changes the quote and shows in no list.

A chain without a harness test file has no coverage: the check prints `not measured, no harness
test file`, lists its branches for information, and still requires a
decision for every read, call, environment read and writer.

## Tests

```bash
cd .claude/skills/bytecode-analysis
uv run --with pyyaml --with pycryptodome python -I -m unittest discover -s tests -t tests
```

The tests of `analyse.py` run the decompiler on committed bytecode and compare the lists with
recorded executions of the same contracts; they are skipped when the image is absent.
