# Bytecode check: example_system

- result: open (0 alarms, 17 open items, 3 decision problems)
- coverage on base: 4 traces

## executor on base

- skeleton `0xa53324f05bb72c36c43c6c3af7951c703ce0a576df8a073b7ad431edabd659da`, analysed at `0xe1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1`
- executed at `0xe1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1`
- branch edges: 2 feasible, 2 executed, 0 panic-exempt, 0 accepted, 0 open, 0 ruled out by a constant
- reads: 0 decided, 2 open
- calls: 0 decided, 2 open
- env: 0 decided, 0 open
- writers: 0 decided, 1 open

### Open

- `read:transient.array(0x5, 4)` (array keyed by unknown, read at pc 30, written by `0x01020304`): closes with `tracked: attribute:<name>`, `tracked: storage` or `accepted: <reason>`
- `read:unmodelled@20` (unmodelled, read at pc 20, no writers): closes with `tracked: attribute:<name>`, `tracked: storage`, `constant: true` or `accepted: <reason>`
- `call:50` (CALL at pc 50, `swap(uint256)`, argument 0 from `read:transient.array(0x5, 4)`, traced to `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1`, `0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2`): closes with `target: <code entry>`, `target: excluded` or `accepted: <reason>`
- `call:60` (CALL at pc 60, not traced): closes with `accepted: <reason>`
- `writer:transient.array(0x5, 4)/0x01020304` (no caller check found): closes with `accepted: <reason>`

## pool on base

- skeleton `0x1bcacc8e11afbf0ce76e1326b4fa40b7ad941917b652defe7bda194f95518e8f`, analysed at `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1`, `0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2`
- executed at `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1`, `0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2`
- branch edges: 8 feasible, 5 executed, 1 panic-exempt, 0 accepted, 2 open, 2 ruled out by a constant
- reads: 0 decided, 4 open
- calls: 0 decided, 2 open
- env: 1 decided, 0 open
- writers: 0 decided, 4 open

### Open

- `branch:100/fallthrough` (guard, reverts on fallthrough with `Pool/zero-amount`): closes with a traced call that executes it or `accepted: <reason>`
- `branch:300/fallthrough` (guard, reverts on fallthrough with `Pool/amount-too-low`): `tracked` does not apply; an item of kind `branch` takes `accepted`
- `read:mapping(0x2)` (mapping keyed by address, read at pc 160, written by `0x1a019e37`): closes with `tracked: attribute:<name>`, `tracked: storage` or `accepted: <reason>`
  - traced mapping keys, as slot[key]: `0x2[0xc1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1]`, `0x2[0xc2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2]`
- `read:mapping(mapping(0x3))+1` (mapping keyed by address then unknown, read at pc 180, written by `empty`, `other`): closes with `tracked: attribute:<name>`, `tracked: storage` or `accepted: <reason>`
- `read:slot(0x1)[0:19]` (slot, read at pc 150, written by `0x03fa0d0b`): `constant: true` fails: the read is written by `0x03fa0d0b`
- `read:slot(0x7)` (slot, read at pc 170, no writers): closes with `tracked: attribute:<name>`, `tracked: storage`, `constant: true` or `accepted: <reason>`
- `call:500` (STATICCALL at pc 500, constant target `0xd1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1`, `getConversionRate()`, traced to `0xd1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1`): closes with `target: <code entry>`, `target: excluded` or `accepted: <reason>`
- `call:600` (CALL at pc 600, `transfer(address,uint256)`, traced to `0xc1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1`, `0xc2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2`): `target: pool` fails: the traced target `0xc1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1` has the skeleton of no code entry
  - entered at pc 520: no constant target, `transfer(address,uint256)`, argument 1 from `read:mapping(0x2)`
  - entered at pc 540: constant target `0xc2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2`, `transfer(address,uint256)`
  - entered without a jump to the function's start: no constant target, `transfer(address,uint256)`
- `writer:mapping(0x2)/0x1a019e37` (no caller check found): closes with `accepted: <reason>`
- `writer:mapping(mapping(0x3))+1/empty` (guarded by `CALLER == 0xf1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1`): closes with `accepted: <reason>`
- `writer:mapping(mapping(0x3))+1/other` (no caller check found): closes with `accepted: <reason>`
- `writer:slot(0x1)[0:19]/0x03fa0d0b` (guarded by `CALLER == slot(0x0)[0:19]`): closes with `accepted: <reason>`

### Decision problems

- `branch:400/taken`: the decision is not needed, a traced call executed the edge
- `branch:999/taken`: the decision names an item that does not exist
- `env:CALLER@140`: a second decision for the same item

### Accepted

- `env:CALLER@140` (CALLER at pc 140, flows to call:600 argument 1): the caller is the router, which holds the input tokens

### Exempt panics, for information

- `branch:200/taken` (guard, reverts on taken with `Panic(0x41)` (memory allocation))

## Excluded contracts on base

- `0xc1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1` (traded token): entered with `0x70a08231`, `0xa9059cbb`; standard ERC-20 selectors only
- `0xc2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2` (traded token): entered with `0xa9059cbb`; standard ERC-20 selectors only
- `0xd1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1` (rate oracle with a fixed rate): entered with `0xf36089ec`

## Constants that differ between contracts with one skeleton

- `pool`, pc 0: `0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa` at base `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1`; `0xcccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc` at base `0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2`
