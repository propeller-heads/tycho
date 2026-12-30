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
  replaced by zero bytes, and so the source hash and the compiler version in the metadata of solc.
  Solidity compiles an immutable to a PUSH32, so deployments that differ only in immutables share a
  skeleton and with it every `pc`. They are **versions** of one code.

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
    { "id": "env:ADDRESS@0x165b", "pc": "0x165b", "op": "ADDRESS", "entrypoints": ["0x1a019e37"] }
  ]
}
```

- `contract.block` is the block that storage was read at, and any code that no file gave.
- `contract.partial` lists the reasons the lists may be incomplete; empty means none was found.
  Each is an item of the check.
  The reasons are:
  - `fallback mode`: the decompiler ran in a fallback configuration;
  - `memory limit`: a run without fallback died at the memory limit;
  - `no public functions`: the code compares the call data against no selector, and is not a proxy
    that passes the call data on by DELEGATECALL;
  - `referenced unreachable block <pc>`: the decompiler found no path to the block at `pc`, and a
    block reached under a listed entry key pushes that address and may still jump to it, because
    its function returns or a jump was lost;
  - `<op> at <pc> reached under no entry key`: a storage write, or a call that runs other code on
    this storage, that neither the known selectors, `empty` nor `other` lead to, in any of the
    copies the decompiler made of it;
  - `<reason> in <address>`: the reason holds for code that runs on this storage by DELEGATECALL
    and has no list of its own;
  - `lost edge at <pc>`: the jump at `pc` lacks a successor in the decompiler's output, and its
    target is not a constant that names a block. A JUMP among them is taken for a return of its
    function. `block <id>` stands in for the pc of a jump in a
    block the decompiler inserted;
  - `writers behind DELEGATECALL at <pc> not listed`, with ` of <address>` for a call in another
    contract that runs on the same storage: the call runs code that can write what this contract
    reads, and not all of that code was analysed: the target is not a constant or a storage slot, or
    is excluded, or has no code;
  - `writers in <address> not listed`: the analysis failed for such code;
  - `slot of unknown origin <slot>`: a hash that is a slot of a read or a write. It can be a value
    of a mapping under a constant key, or an element of an array, that other code accesses under a
    variable one. The analysis tried numbers below 256 and the constants of the code as keys. Look
    the slot up in the source: if it is such a value, `writers` can lack the functions that write
    it, or that write the mapping. It is harmless when it is a slot the source gives a name of its
    own, as proxies and namespaced storage do.
- `contract.code_hash` is the SHA-256 of the runtime bytecode. Contracts with one hash are the same
  version and need one list between them. `contract.constants` holds the operand of every PUSH32 by
  its `pc`, and the hash and the compiler version in the metadata by the position before each:
  versions with one skeleton differ in these values and in nothing else.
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
  the panic codes, `unknown` for one that is not a constant of the code. `reason` is given when the
  reverting edge ends in a single revert whose `Error(string)` is a constant of the code.
- `reads` holds one entry per storage construct read (SLOAD or TLOAD) from an entry key. A
  construct is a variable of the storage layout, and `id` names it, stable across runs of the
  same skeleton: a name and the bytes read (byte 0 the least significant). `slot(0x1)[0:19]` are
  bytes 0 to 19 of slot 1, `slot(0x1)[0:31]` is all of it. In place of `slot(0x1)`, `mapping(0x3)`
  names the values of the mapping at slot 3 whatever the key, `mapping(mapping(0x3))` the values of
  its inner mappings, `array(0x5)` the elements of the dynamic array at slot 5, `array(0x5, 4)` the
  elements of an array of 4, and `mapping(0x3)+1` the member one slot into a struct value.
  `array(0x5).length` is the length of the array, without a byte range, and
  `transient.` in front marks transient storage. `kind` is `slot`, `mapping`, `array` or
  `unmodelled` (the decompiler could not name the construct; one entry per site, `id`
  `read:unmodelled@<pc>`, or `read:transient.unmodelled@<pc>`).
  One location can have two names: element 3 of `array(0x5, 9)` is `slot(0x8)` where the code gives
  the index as a constant, and a value of a mapping under a constant key is `slot(<hash>)`. Such
  reads are separate entries, and `writers` goes by the location.
  `writers` lists every entry key under which a statement that writes bytes of the construct is
  reached, listed keys or not. `selector` is a selector, `empty`, or `other` for any other
  input: 1 to 3 bytes, or a selector the code compares against nothing. An unmodelled read has
  every key that reaches a write of the same storage, persistent or transient. `code` is given for
  a writer in another contract that runs on the same storage by DELEGATECALL, and names it. Who may
  call a writer is not listed.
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
- `source` is given for a branch, a site of a read, a call and an entry of `env` when the contract is
  verified on Sourcify: the file, the line and its text (`PSM3.sol:120 require(amountIn != 0, …);`).
  The line of a dispatcher or an ABI check is that of the contract. A helper has its own line, not
  that of its caller. The check groups open branches by it.
- `env` holds one entry per reachable read of the caller, the origin, the block, the gas left, the
  contract's own address or balance, or another account's code or balance: `op` is CALLER, ORIGIN,
  ADDRESS, BALANCE, SELFBALANCE, EXTCODESIZE, EXTCODEHASH, EXTCODECOPY, TIMESTAMP, NUMBER, COINBASE,
  PREVRANDAO, GASLIMIT, CHAINID, BASEFEE, GASPRICE, BLOCKHASH, BLOBHASH, BLOBBASEFEE or GAS, and
  `id` is `env:<op>@<pc>`. A GAS read whose only use is the gas operand of calls is left out.

## Code files

`<run>/bytecode/<chain>-<address>.hex` is the runtime bytecode that was analysed, and
`<chain>-<address>.tac` the decompiled code, as text, that the list was derived from. In the `.tac`
file a value is `v<name>(<constant>)` when the decompiler knows it, and the constant can be a guess
of its memory model. `// <pc>` ends the line of a statement that is an opcode of the bytecode; a
copied one has several lines. They are written for every contract that was analysed.

## Call tree

`<run>/bytecode/<chain>-call-tree.txt`, written by `analyse.py`, for reading. One block per
contract with its entry keys, and one line per call: the pc, the opcode, the target, the entry key
the target is entered with, and where the target is known from (`constant`, the storage read,
`caller` for a call back to a contract that calls the function, `transaction`, `coverage`,
`example`). `router` marks a call to the router, which enters the executor's callback when another
contract makes it. `can write the storage of` names code that no listed function reaches and that was analysed for its
writers.

## Coverage file

Written by a range run of the protocol-testing harness with `--coverage <path>`. It holds what the
execution checks of the run executed, those whose call reverted included. The types in
`crates/tycho-test/src/execution/coverage/mod.rs` define every field. `analyse.py --coverage` reads
two of them:

```json
{
  "code": { "0x…": "0x6080…" },
  "calls": [ { "code": "0x…", "key": "0x1a019e37", "pc": "0x19d2", "op": "STATICCALL",
               "target": "0x…", "selector": "0xf36089ec", "count": 20 } ]
}
```

- `code` maps every address whose code ran to its runtime bytecode. Under DELEGATECALL that is the
  address of the code, not of the storage.
- `calls` lists the calls each of them made. `selector` is the entry key the call enters the target
  with; for an input of one to three bytes it is those bytes (`0x12ab`).

`check.py` refuses the file of a run that failed (`passed` is false).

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
    branches:
      - accepted: the executor encodes the call with abi.encodeCall
        items: [0x1dec/fallthrough, 0x1e61/fallthrough]
    state:
      slot(0x1):
        tracked: attribute:pocket
        writers:
          setPocket(address): indexed from the PocketSet event, tested at block 12345678
      slot(0x7):
        constant: true
    env:
      CALLER@0x15f3: the caller is the router, which holds the input tokens
  - name: rate-provider
    skeleton: "0x…"
    state:
      slot(0x1):
        tracked:
          "[0:11]": attribute:ssr
          "[12:26]": attribute:chi
        writers:
          setSUSDSData((uint96,uint120,uint40)): indexed from the SetSUSDSData event
excluded:
  base:
    "0x…": traded token, the swap only needs its transfers
```

`name` is free, `skeleton` is `contract.skeleton` of the list. Every other section of an entry is
optional and closes one kind of item:

| Section | Closes | With |
|---|---|---|
| `partial` | every entry of `contract.partial` | the reason why nothing the swap uses is missing |
| `branches` | a feasible edge, `<pc>/taken` or `<pc>/fallthrough`, that no traced call executed | one reason for all edges in `items` |
| `state` | the reads of a storage construct, and under `writers` each function that can write it | see below |
| `transient` | the reads of a construct of transient storage (`slot(0x0): <reason>`) | a reason, which says what can write it earlier in the transaction |
| `calls` | a call with a target that is not known, or is neither declared nor excluded (`"0x3c": <reason>`) | a reason |
| `env` | an environment read, `<op>@<pc>` | a reason |

A construct is named as in the `id` of the list, without `read:`, `transient.` and the byte range.
For its reads give one of these, for all of them or per byte range (`"[0:11]": <value>`):

- `tracked: attribute:<name>`: the name must be in the coverage file's `attributes`;
- `tracked: storage`: every account that executed the read must be in `indexed_contracts`;
- `constant: true`: the read must have no writers, and the list must not be partial;
- `accepted: <reason>`.

Code that changes a part of a slot reads all of it to write the rest back, and the list shows that as
a read of `"[0:31]"` next to those of single bytes. It can be accepted when at none of its sites the value goes anywhere but into that write:

```yaml
slot(0x6):
  tracked:
    "[0:19]": attribute:sqrt_price_x96
    "[20:22]": attribute:tick
  accepted:
    "[0:31]": only written back around the changed bytes
```

A key of `writers` is the function's signature, or its selector when the signature is not known, or
`empty` or `other`.

A call needs no entry when every target that the code fixes or a traced call reached is declared,
excluded or a contract of the harness, such as the router. The summary lists those targets.

Quote addresses, selectors and the pcs of `calls`: YAML reads them as numbers otherwise.

`examples` and `excluded` are the parts that `analyse.py --declaration` reads, so a file with these
two is enough for an analysis without a protocol system. An example is one address a call can have,
not all of them. Under `transactions` are hashes, and every call these made is an example. Under
`calls` are single ones, for what no transaction shows: `code` and `call` are the contract and the pc
of the call, as the command prints them. `key` is the entry key of the call's input, needed when the
list's `selector` is null. `target: none` says that the call is not made in what is analysed.

```yaml
examples:
  base:
    transactions:
      - "0x…"
    calls:
      - code: "0x…"
        call: 0x4d2
        target: "0x…"
        key: "0x022c0d9f"
      - code: "0x…"
        call: 0x162e
        target: none
```

A panic is exempt when it says nothing about the swap: memory allocation (0x41), enum conversion
(0x21), storage encoding (0x22), pop from an empty array (0x31), an uninitialised function pointer
(0x51) and the generic code 0x0. The summary lists them. An overflow (0x11), a division by zero
(0x12), an array index (0x32) or an assertion (0x1) can be a limit of the venue that a quote has to
respect, and needs a test or a decision like any other revert.

A decision for an item that does not exist, for a branch edge that a traced call executed or for a
call that needs none fails the check when that is so on every chain of the entry: the file holds
what is left over and nothing else.
