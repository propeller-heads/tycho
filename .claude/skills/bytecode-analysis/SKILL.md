---
name: bytecode-analysis
description: List what the contracts on the path of a swap can do, starting at our executor and following its calls (branches, storage reads and their writers, calls, environment reads), and check that a protocol-testing range run executed every branch or that what it left out is decided in the protocol's declaration file. Works on bytecode only, verified source or not. Use when integrating a venue (tycho-integrate calls it), or when asked what a swap on a contract depends on, which branches a test range misses, or to update protocols/testing/bytecode/<protocol_system>.yaml.
---

# bytecode-analysis

Two commands and one committed file:

- `scripts/analyse.py` writes a **list file** per contract: every branch, storage read, call and
  environment read that a call with the given entry keys can reach, and the functions that write
  what it reads.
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

Start at the executor and follow its calls:

```bash
mise exec -- uv run --with pyyaml python -I .claude/skills/bytecode-analysis/scripts/analyse.py \
  --chain <chain> --address <0x…> [--code <hex file>] --block <n> \
  --follow [--transaction <hash>]... [--examples <file>] --out <run>/bytecode
```

The command enters the executor as the router does: `swap` runs on the router's storage, and a call
back to the router enters `handleCallback`. The router's own code is not analysed. An executor that
is not deployed needs `--code` with its runtime bytecode, which its fixture in
`protocols/testing/fixtures/` holds. The fixture is built for `EXECUTOR_ADDRESS`
(`crates/tycho-test/src/execution/encoding.rs`), so pass that as `--address`. Use a fixture built
with the constructor arguments of the chain you analyse:

```bash
jq -r .runtimeBytecode protocols/testing/fixtures/<Name>.runtime.json > <run>/executor.hex
```

The command analyses every contract a call can reach, reads the targets that are in storage at the
block, and writes one list per contract and `<chain>-call-tree.txt`. It also finds the code that a
contract runs on its own storage by DELEGATECALL, and adds what writes the storage there to the
lists.

- A target that comes from the input or from memory needs an example. Give transactions of real
  swaps with `--transaction` first: every call they made is an example. The command prints the calls
  that still lack one and exits with 1. Add those to `examples` in the declaration file, with
  `target: none` for a call that the venue does not make, and pass the file with `--examples`.
- The executor's call to a pool that comes from the swap data needs an entry in `examples` unless a
  given transaction went through this executor. Swaps through any router give the venue's own calls.
- `excluded` in the same file stops the command at a contract, such as a traded token.
- An example is one target the call can have. Another pool can run other code: the check reports code
  that a test executed and no list describes.

With `--entry` or `--all-public` in place of `--follow` the command lists one contract, any other
than an executor included.

- An **entry key** is the selector a call enters the contract with, or `empty` for a call
  without input. `--follow` finds the keys of the contracts it reaches. Compare them with traces of
  real swaps and quotes: the selector of every frame that enters a contract, callbacks included.
  `--all-public` lists every selector instead.
- Without `--follow`, analyse the code that runs: for a proxy, the implementation's address. For
  bytecode that is not on chain, pass `--code <hex file>` with the
  address it will be analysed under.
- Which contracts: every contract in which a swap or a quote executes code, except a traded token
  that the swap calls only through the standard ERC-20 selectors. Any other exclusion needs
  evidence and is a decision for the person.

Read the result in this order:

1. `contract.partial`. A non-empty list means code may be missing from the lists; say so wherever
   the lists are used. The check fails until each reason is accepted, and refuses `constant` there.
   **Vyper is not supported**: the analysis loses the dispatcher of Vyper contracts, and with it
   most of a swap. Research such a contract from its source and traces, and tell the person that
   the check does not cover it.
2. `contract.diagnostics`. The list is complete there, but wider than the code.
3. `reads` with their `writers`, `calls` (one entry for a shared helper, with the
   constant targets of all its callers), `env`, then `branches`.

To look behind an entry of a list, take the first of these that answers the question:

1. The verified source.
2. `<chain>-<address>.tac`, the code as the decompiler sees it: blocks of single steps with named
   values, and the blocks before and after each. The `pc` of the lists stands at the end of a line,
   as the decompiler renumbers what it copies or moves. Search for it, do not read the file from
   the top: `grep -n '// 0x1663$' <file>.tac`. Before a write, look for a comparison with `CALLER`
   to see who may make it.
3. `<chain>-<address>.hex`, the bytecode itself, for code the decompiler lost (`lost edge`,
   `referenced unreachable block`) or a statement of the `.tac` file that looks wrong:
   `cast disassemble "$(cat <file>.hex)"`.

`--follow` writes both also for code that has no list because only its writers matter.

## Coverage and the check

1. Run the protocol's range test with coverage, once per chain it has a test file for
   (`protocols/testing/README.md` § Coverage file):

   ```bash
   cargo run --release -- range --package <package> --chain <chain> --coverage <run>/<chain>.coverage.json
   ```

2. Write the lists again with the keys the run entered (`frames` in the coverage file), one for
   every contract in its `code` map that is in scope; contracts with the same bytecode need one
   between them, and the check names what is missing. `code` holds the bytecode for `--code`, the
   executor's included: `jq -r '.code["<address>"]' <run>/<chain>.coverage.json > executor.hex`.
3. Write `protocols/testing/bytecode/<protocol_system>.yaml`: one `code` entry per skeleton in
   scope and one `excluded` entry per contract left out.
4. Run the check with the coverage file of every chain and close what it lists:

   ```bash
   mise exec -- uv run --script .claude/skills/bytecode-analysis/scripts/check.py \
     --declaration protocols/testing/bytecode/<protocol_system>.yaml \
     --lists <run>/bytecode --coverage <run>/<chain>.coverage.json [--coverage …]
   ```

   - An **alarm** means the run executed something the lists do not have: an entry key that was
     not analysed (write the list again with it), code that is neither declared nor excluded, or
     an edge, read or call missing from a list. The last kind is a defect of the analysis: report
     it, do not decide around it.
   - A **writer** names a function that can change what a swap reads. Look up in the source who may
     call it and which event it emits, before deciding how the integration follows the change.
     Without verified source, take both from the `.tac` file and past transactions.
   - An **open item** closes, in this order of preference: by a test case that executes it (the
     reverting edge of a guard is executed by a case the harness expects to fail); by a decision
     the check verifies (`tracked`, `constant`, `target`); by `accepted` with a
     reason. An `accepted` decision and an `excluded` entry are shown to the person like a
     relaxed test.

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
mise exec -- uv run --with pyyaml python -I -m unittest discover -s tests -t tests
```

The tests of `analyse.py` run the decompiler on committed bytecode and compare the lists with
recorded executions of the same contracts; they are skipped when the image is absent.
