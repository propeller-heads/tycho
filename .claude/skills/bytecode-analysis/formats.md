# File formats

Three files connect the parts of this skill. `analyse.py` writes one list file per contract,
the protocol-testing harness writes one coverage file per range run, and `check.py` reads them
together with the committed declaration file.

Conventions shared by all three:

- Addresses, selectors, slots and hashes are lowercase hex with `0x`.
- A `pc` is the byte offset of an opcode in the runtime bytecode, in hex with `0x`.
- An **entry key** names how a call enters a contract: the 4-byte selector of the call's input,
  or `empty` for a call with no input.
- An **edge** of a JUMPI is `taken` or `fallthrough`.
- The **skeleton** of a contract is the SHA-256 of its runtime bytecode with every PUSH32 operand
  replaced by zero bytes. Solidity compiles an immutable to a PUSH32, so deployments that differ
  only in immutables share a skeleton and with it every `pc`. They are **versions** of one code.

## List file

`<run>/bytecode/<chain>-<address>.json`, written by `analyse.py`, never committed. It describes
what the given entry keys can reach in one contract.

```json
{
  "contract": {
    "chain": "base",
    "address": "0x…",
    "block": 12345678,
    "code_hash": "0x…",
    "skeleton": "0x…",
    "constants": { "0x86": "0x…" },
    "gigahorse": { "commit": "e5a3a26a13bb6684bf66dad68a78546bbd623473", "patch": "42b86be",
                   "mode": "default", "context_depth": 20 },
    "partial": [],
    "ruled_out": { "0x1a019e37": 11, "empty": 1 },
    "unreferenced_unreachable_blocks": [],
    "diagnostics": []
  },
  "entrypoints": { "0x1a019e37": "swapExactIn(address,address,uint256,uint256,address,uint256)",
                   "empty": null },
  "branches": [
    { "pc": "0x919", "kind": "guard", "reverts_on": "fallthrough",
      "reason": "PSM3/invalid-amountIn",
      "feasible": { "0x1a019e37": ["taken", "fallthrough"] } },
    { "pc": "0x164d", "kind": "fork",
      "feasible": { "0x1a019e37": ["taken", "fallthrough"] } }
  ],
  "reads": [
    { "id": "read:slot(0x1)[0:19]", "kind": "slot",
      "sites": [ { "pc": "0x1651", "op": "SLOAD", "entrypoints": ["0x1a019e37"] } ],
      "writers": [ { "selector": "0x03fa0d0b" } ] }
  ],
  "calls": [
    { "id": "call:0x19d2", "pc": "0x19d2", "op": "STATICCALL", "entrypoints": ["0x1a019e37"],
      "targets": ["0x…"], "selector": "0xf36089ec", "signature": "getConversionRate()" },
    { "id": "call:0x1d7b", "pc": "0x1d7b", "op": "CALL", "entrypoints": ["0x1a019e37"],
      "targets": ["0x…", "unknown"], "selector": null, "signature": null }
  ],
  "env": [
    { "id": "env:ADDRESS@0x165b", "pc": "0x165b", "op": "ADDRESS", "entrypoints": ["0x1a019e37"],
      "flows_to": ["branch:0x1663 condition"] }
  ]
}
```

- `contract.block` is the block the code was read at, null when it was read from a file.
- `contract.gigahorse.mode` is `default`, `scalable` or `last resort`, the decompiler
  configuration of the run the list comes from, and `context_depth` its context depth.
- `contract.partial` lists the reasons the lists may be incomplete; empty means none was found.
  Each is an item of the check.
  The reasons are:
  - `fallback mode`: the decompiler ran in a fallback configuration;
  - `memory limit`: a run without fallback died at the memory limit;
  - `no public functions`: the code compares the call data against no selector, and is not a proxy
    that passes the call data on by DELEGATECALL;
  - `referenced unreachable block <pc>`: the decompiler found no path to the block at `pc`, and a
    block reached under a listed entry key pushes that address;
  - `<op> at <pc> reached under no entry key`: a storage write, or a call that runs other code on
    this storage, that neither the known selectors, `empty` nor `other` lead to. `other` is
    analysed with one selector the code does not know, so code that tells such selectors apart
    ends up here;
  - `<reason> in <address>`: the reason holds for code that runs on this storage by DELEGATECALL
    and has no list of its own;
  - `lost edge at <pc>`: the jump at `pc` lacks a successor in the decompiler's output, and its
    target is not a constant that names a block. A JUMP among them is taken for a return of its
    function. `block <id>` stands in for the pc of a jump in a
    block the decompiler inserted;
  - `writers behind DELEGATECALL at <pc> not listed`, with ` of <address>` for a call in another
    contract that runs on the same storage: the call runs code that can write what this contract
    reads, and not all of that code was analysed: the list was written without `--follow`, or the
    target is not a constant or a storage slot, or is excluded, or has no code;
  - `writers in <address> not listed`: the analysis failed for such code.
- `contract.code_hash` is the SHA-256 of the runtime bytecode. Contracts with one hash are the same
  version and need one list between them. `contract.constants` holds the operand of every PUSH32 by
  its `pc`: versions with one skeleton differ in these values and in nothing else.
- `contract.ruled_out` gives, per listed entry key, the number of edges of the JUMPIs it reaches
  that are left out of `feasible`, because the condition is a constant under that key or an earlier
  test of the same value settles it.
- `contract.unreferenced_unreachable_blocks` lists the pcs of the other blocks the decompiler
  found no path to. It is information, the list is complete without them.
- `contract.diagnostics` lists the places where the list is complete but wider than the code:
  - `dynamic internal call <pc>`: a jump through a function pointer, taken to reach every private
    function;
  - `value lost by the decompiler <pc>`, `selector comparison unresolved <pc>`: the value is
    taken as unknown;
  - `no selector variable`: every entry key reaches the same code;
  - `unmodelled storage write <pc>`: a write whose slot the decompiler does not name, taken as a
    write of every construct read;
  - `edge missing in the decompiler's graph <pc> -> <pc>`: a jump with a constant target that the
    decompiler's output has no successor for; the edge is in the list's graph;
  - `arguments unknown at jump into a function <pc>`: such an edge enters a function that takes
    arguments, which are taken as unknown;
  - `public function not entered from the dispatcher <selector>`: the decompiler names a public
    function for a selector that is not listed, and no path reaches it under that selector.
- `entrypoints` maps each listed entry key to its signature, null when the decompiler's signature
  database has none or several for the selector. A selector the code does not compare against is
  listed with what a call with an unknown selector reaches.
- `branches` holds every JUMPI reachable from an entry key. `feasible` gives, per entry key, the
  edges the analysis could not rule out. `kind` is `guard` when exactly one edge always reverts
  (`reverts_on`), with the decoded revert string in `reason` when there is one; otherwise `fork`.
  `panic` is given when the edge only reverts with a compiler-inserted `Panic(uint256)`, and holds
  the panic codes, `unknown` for one that is not a constant of the code. `reason` is given when the reverting
  edge ends in a single revert whose `Error(string)` is a constant of the code.
- `reads` holds one entry per storage construct read (SLOAD or TLOAD) from an entry key. A
  construct is a variable of the storage layout, and `id` names it, stable across runs of the
  same skeleton: `slot(0x1)` is the variable that fills slot 1, `slot(0x1)[0:19]` bytes 0 to 19
  of that slot (byte 0 the least significant), `mapping(0x3)` the values of the mapping at slot 3
  whatever the key, `mapping(mapping(0x3))` the values of its inner mappings, `array(0x5)` the
  elements of the dynamic array at slot 5 and `array(0x5).length` its length, `array(0x5, 4)` the
  elements of an array of 4, `mapping(0x3)+1` the member one slot into a struct value, and
  `transient.` in front marks transient storage. `kind` is `slot`, `mapping`, `array` or
  `unmodelled` (the decompiler could not name the construct; one entry per site, `id`
  `read:unmodelled@<pc>`). `keys`, present for a mapping or array, has one entry per nesting
  level, outermost first: `address` when every access in the contract uses an address there, else
  null.
  `writers` lists every entry key under which a statement that writes bytes of the construct is
  reached, listed keys or not. `selector` is a selector, `empty`, or `other` for a call whose
  selector the code compares against nothing. An unmodelled read has every key that reaches a
  storage write. `code` is given for a writer in another contract that runs on the same storage by
  DELEGATECALL, and names it; `analyse.py --follow` finds those. Who may call a writer is not
  listed.
- `calls` holds one entry per CALL, STATICCALL, DELEGATECALL and CALLCODE reachable from an entry
  key, `id` `call:<pc>`. `targets` holds every constant address it can call, over all
  places a shared helper is called from, and `unknown` when it can call an address that is not a
  constant of the code. `unknown_from` then says where that address comes from: the id of the
  storage read, or the opcode that gives the value, such as `CALLDATALOAD` for an argument, `CALLER`
  or `MLOAD` for a value that went through memory; `unknown` means there may be more sources than
  those named. `forwards_input` is true when the call passes the call data on as it is, as a proxy
  does. `selector` is the first four bytes of the call's input when they are one
  constant of the code, and `signature` its name in the decompiler's signature database, null when
  the selector is null or the database has none or several names for it. A null `selector` says
  that the analysis found no single constant, not that the value varies. What the call passes, and
  which place passes what, is in the source or a trace.
- `env` holds one entry per reachable read of the caller, the origin, the block, the gas left, the
  contract's own address or balance, or another account's code or balance: `op` is CALLER, ORIGIN,
  ADDRESS, BALANCE, SELFBALANCE, EXTCODESIZE, EXTCODEHASH, EXTCODECOPY, TIMESTAMP, NUMBER,
  COINBASE, PREVRANDAO, GASLIMIT, CHAINID, BASEFEE, GASPRICE, BLOCKHASH, BLOBHASH, BLOBBASEFEE or
  GAS, and `id` is `env:<op>@<pc>`. `flows_to` names what the value read, or a value computed from
  it, reaches under the listed keys: `branch:<pc> condition` (the condition of the JUMPI at `pc`),
  `call:<pc> target`, `call:<pc> value`, `call:<pc> gas`, `write:<pc> value` (the value an
  SSTORE or TSTORE stores) and `write:<pc> key` (a mapping key or array index of the construct it
  writes). A value is followed through arithmetic and through the arguments and results of
  internal functions, not through memory, storage or hashing, so a missing entry does not show
  that the value stays away. A GAS read whose only use is the gas operand of calls is left out.

## Code files

`<run>/bytecode/<chain>-<address>.hex` is the runtime bytecode that was analysed, and
`<chain>-<address>.tac` the decompiled code, as text, that the list was derived from. In the `.tac`
file a value is `v<name>(<constant>)` when the decompiler knows it, and the constant can be a guess
of its memory model. `// <pc>` ends the line of a statement that is an opcode of the bytecode; a
copied one has several lines. `--follow` writes them for every contract it analysed.

## Call tree

`<run>/bytecode/<chain>-call-tree.txt`, written by `analyse.py --follow`, for reading. One block per
contract with its entry keys, and one line per call: the pc, the opcode, the target, the entry key
the target is entered with, and where the target is known from (`constant`, the storage read,
`transaction`, `example`). `can write the storage of` names code that no listed function reaches
and that was analysed for its writers.

## Coverage file

Written by the protocol-testing harness when a range run is started with `--coverage <path>`.
It records what the traced execution checks of that run executed.

```json
{
  "chain": "base",
  "protocol_system": "…",
  "passed": true,
  "traces": 34,
  "harness_contracts": { "0x…": "router", "0x…": "executor" },
  "code": { "0x…": "0x6080…" },
  "frames": [ { "code": "0x…", "key": "0x1a019e37", "count": 34 } ],
  "edges": [ { "code": "0x…", "key": "0x1a019e37", "pc": "0x164d", "edge": "taken", "count": 34 } ],
  "reads": [ { "code": "0x…", "storage": "0x…", "key": "0x1a019e37", "pc": "0x1651",
               "op": "SLOAD", "slot": "0x…", "count": 34 } ],
  "calls": [ { "code": "0x…", "key": "0x1a019e37", "pc": "0x1d7b", "op": "CALL",
               "target": "0x…", "selector": "0xa9059cbb", "count": 34 } ],
  "hashes": [ { "hash": "0x…", "input": "0x…" } ],
  "attributes": ["…"],
  "indexed_contracts": ["0x…"]
}
```

- `passed` is the result of the whole run. `check.py` refuses a coverage file of a failed run.
- `traces` is the number of execution checks traced for the file. A check whose call reverted is
  traced and counted; one the node returned an error for is not.
- `code` maps every address whose code executed to its runtime bytecode: the planted bytecode for
  a harness contract, otherwise the account's code at the traced block. The tests of a run are
  traced at different blocks, and a run in which an address holds different code at two of them
  fails, so its file has `passed` false. `code` in the other records is the address whose
  bytecode ran, which under DELEGATECALL differs from `storage`, the account whose storage the
  frame used.
- `key` is the entry key of the frame the record was executed in. A frame entered with one to
  three bytes of input has those bytes as its key (`0x12ab`).
- `frames` holds one record per code address and entry key that executed at least one opcode. A
  call to a precompile or to an account without code, and the initcode of a contract creation,
  leave no record in any list and no entry in `code`.
- `count` is how often the record occurred, summed over all traced calls: frames entered for
  `frames`, executions of the opcode at `pc` with the record's other fields for `edges`, `reads`
  and `calls`.
- A record of `calls` is made when the call opcode executes, whatever the call then does, unless
  the opcode itself runs out of gas.
  `target` is the address operand, and `selector` the entry key of the call's input, so `empty`
  for a call without input.
- `harness_contracts` names the contracts the harness plants by state override, each as `router`,
  `executor` or `fee_calculator`.
- `hashes` holds the KECCAK256 results over 64 bytes that the hashing frame wrote as two words
  with MSTORE, which is how the slot of a mapping entry is computed, so that a `slot` of `reads`
  can be shown as the mapping key it was derived from. Other hashes are left out.
- `attributes` is the set of attribute names (static and state) of the protocol's components in
  the run, and `indexed_contracts` the accounts whose storage the indexer returned with the
  snapshots the run read.
- The lists and maps are written in a fixed order, so two runs that executed the same write the
  same file.

## Declaration file

`protocols/testing/bytecode/<protocol_system>.yaml`, committed. It holds one entry per skeleton
that is in scope and one per contract that is left out, and under each skeleton the decisions for
what the runs did not measure.

An entry covers every version of its code on every chain; the list files say which ones were
analysed, and each version that a run executed needs one. On one chain, an item that any version
lists has to be executed on one of them or decided. A run closes nothing on another chain. A
decision applies to all versions and chains of its entry, and its condition has to hold on each
chain. The check prints every constant the versions differ in: the lists do not show what a fee or
a limit is, so read those values before accepting anything for all versions.

```yaml
code:
  - name: pool
    skeleton: "0x…"
    entrypoints: ["0x1a019e37"]
    decisions:
      - item: branch:0x1e61/taken
        accepted: the executor encodes the call with abi.encodeCall
      - item: branch:0x1353/taken
        accepted: the executor encodes only the PSM's own three tokens
      - item: read:slot(0x1)[0:19]
        tracked: attribute:pocket
      - item: read:slot(0x7)
        constant: true
      - item: call:0x19d2
        target: rate-provider
      - item: env:CALLER@0x15f3
        accepted: the caller is the router, which holds the input tokens
      - item: writer:slot(0x1)[0:19]/0x03fa0d0b
        accepted: indexed from the PocketSet event, tested at block 12345678
  - name: rate-provider
    skeleton: "0x…"
    entrypoints: ["0xf36089ec"]
    decisions: []
excluded:
  - { chain: base, address: "0x…", reason: "traded token, standard ERC-20 selectors only" }
```

`examples` is optional and gives `analyse.py --examples` the targets of calls that the code and the
storage do not determine. `code` and `call` are the contract and the pc of the call, as the command
prints them. `key` is the entry key of the call's input, needed when the list's `selector` is null.
`target: none` says that the call is not made in what is analysed. An example is one address the call
can have, not all of them:

```yaml
examples:
  - { chain: base, code: "0x…", call: 0x4d2, target: "0x…", key: "0x022c0d9f" }
  - { chain: base, code: "0x…", call: 0x162e, target: none }
```

`analyse.py --examples` reads `examples` and `excluded` only, so a file with these two serves an
analysis that has no protocol system.

Items and the decisions that close them:

| Item | Closed without a decision when | Decisions |
|---|---|---|
| `partial:<reason>`, for every entry of `contract.partial` | never | `accepted: <reason>`: why nothing the swap uses is missing |
| `branch:<pc>/<edge>`, for every feasible edge | a traced call executed the edge, or it is the reverting edge of a guard whose panics are all exempt | `accepted: <reason>` |
| `read:…` | never | `tracked: attribute:<name>` (the name must be in the coverage file's `attributes`), `tracked: storage` (every account that executed the read must be in `indexed_contracts`), `constant: true` (the read must have no writers, and the list must not be partial), `accepted: <reason>` |
| `call:<pc>` | never | `target: <name of a code entry>`, `target: [<name>, …]` for a call that reaches several, such as one per chain, or `target: excluded` (every target the traced calls reached from this site, and the constant target when there is one, must have the skeleton of a named entry or be an excluded address), `accepted: <reason>` |
| `env:<op>@<pc>` | never | `accepted: <reason>` |
| `writer:<read id>/<selector>` | never | `accepted: <reason>` |

A panic is exempt when it says nothing about the swap: memory allocation (0x41), enum conversion
(0x21), storage encoding (0x22), pop from an empty array (0x31), an uninitialised function pointer
(0x51) and the generic code 0x0. The summary lists them. An overflow (0x11), a division by zero
(0x12), an array index (0x32) or an assertion (0x1) can be a limit of the venue that a quote has to
respect, and needs a test or a decision like any other revert.

A decision for an item that does not exist, or for a branch edge that a traced call executed,
fails the check when that is so on every chain of the entry: the file holds what is left over and nothing else.
