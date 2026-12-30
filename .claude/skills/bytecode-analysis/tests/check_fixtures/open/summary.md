# Bytecode check: example_system

- result: open (1 alarm, 13 open items, 4 decision problems)
- coverage on base: 4 traces

## Alarms on base

- `0xc2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2`: executed code with skeleton `0x3b8a7942d32a39edca5f691d55bea0f989be52a720acda095906ca420b275284` is neither a declared code entry nor excluded on base, entered with `0xa9059cbb`

## executor on base

- skeleton `0xa53324f05bb72c36c43c6c3af7951c703ce0a576df8a073b7ad431edabd659da`, analysed at `0xe1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1`
- functions: `0x01020304` `swap(uint256,bytes)`
- executed at `0xe1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1`
- branch edges: 2 feasible, 2 executed, 0 panic-exempt, 0 accepted, 0 open, 0 ruled out
- reads: 0 decided, 0 open
- transient reads: 0 decided, 2 open
- calls: 1 decided, 1 open
- env: 0 decided, 0 open
- writers: 0 decided, 0 open

### Open

- `transient:array(0x5, 4)` (array, read at pc 0x1e, written by `0x01020304`): closes with a reason under `transient`
- `transient:unmodelled@0x14` (unmodelled, read at pc 0x14, no writers): closes with a reason under `transient`
- `call:0x3c` (CALL at pc 0x3c, not traced): the code does not fix the target, and no traced call shows one; closes with a declared or excluded target or a reason under `calls`

### Settled calls, for information

- `call:0x32` (CALL at pc 0x32, `swap(uint256)`): `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1` `pool`; `0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2` `pool`

## pool on base

- skeleton `0x1bcacc8e11afbf0ce76e1326b4fa40b7ad941917b652defe7bda194f95518e8f`, analysed at `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1`, `0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2`
- functions: `0x1a019e37` `swap(uint256)`, `0x2e1a7d4d` `withdraw(uint256)`
- executed at `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1`, `0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2`
- branch edges: 8 feasible, 5 executed, 1 panic-exempt, 1 accepted, 1 open, 2 ruled out
- reads: 0 decided, 4 open
- transient reads: 0 decided, 0 open
- calls: 1 decided, 1 open
- env: 1 decided, 0 open
- writers: 0 decided, 4 open

### Open

- `branch:0x64/fallthrough` (guard, reverts on fallthrough with `Pool/zero-amount`): closes with a traced call that executes it or `accepted: <reason>` under `branches`
- `read:mapping(0x2)[0:31]` (mapping, read at pc 0xa0, written by `0x1a019e37`): closes with `tracked: attribute:<name>`, `tracked: storage` or `accepted: <reason>`
  - traced mapping keys, as slot[key]: `0x2[0xc1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1]`, `0x2[0xc2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2]`
- `read:mapping(mapping(0x3))+1[0:31]` (mapping, read at pc 0xb4, written by `empty`, `other`): closes with `tracked: attribute:<name>`, `tracked: storage` or `accepted: <reason>`
- `read:slot(0x1)[0:19]` (slot, read at pc 0x96, written by `0x03fa0d0b`): `constant: true` fails: the read is written by `0x03fa0d0b`
- `read:slot(0x7)[0:31]` (slot, read at pc 0xaa, no writers): closes with `tracked: attribute:<name>`, `tracked: storage`, `constant: true` or `accepted: <reason>`
- `call:0x258` (CALL at pc 0x258, constant target `0xc2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2` or an unknown one, `transfer(address,uint256)`, traced to `0xc1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1`, `0xc2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2`): `0xc2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2` is neither declared nor excluded on base; closes with a declared or excluded target or a reason under `calls`
- `writer:mapping(0x2)[0:31]/0x1a019e37` (in the contract's own code): closes with a reason under the slot's `writers`
- `writer:mapping(mapping(0x3))+1[0:31]/empty` (in the contract's own code): closes with a reason under the slot's `writers`
- `writer:mapping(mapping(0x3))+1[0:31]/other` (in the contract's own code): closes with a reason under the slot's `writers`
- `writer:slot(0x1)[0:19]/0x03fa0d0b` (in the contract's own code): closes with a reason under the slot's `writers`

### Decision problems

- `branch:0x190/taken`: the decision is not needed, a traced call executed the edge
- `branch:0x3e7/taken`: the decision names an item that does not exist
- `branch:0x12c/fallthrough`: a second decision for the same item
- `call:0x1f4`: the decision is not needed, every target of the call is declared or excluded

### Accepted

- `branch:0x12c/fallthrough` (guard, reverts on fallthrough with `Pool/amount-too-low`): the executor passes a minimum of zero
- `env:CALLER@0x8c` (CALLER at pc 0x8c): the caller is the router, which holds the input tokens

### Settled calls, for information

- `call:0x1f4` (STATICCALL at pc 0x1f4, `getConversionRate()`): `0xd1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1` excluded, rate oracle with a fixed rate

### Exempt panics, for information

- `branch:0xc8/taken` (guard, reverts on taken with `Panic(0x41)` (memory allocation))

## Excluded contracts on base

- `0xc1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1` (traded token): entered with `0x70a08231`, `0xa9059cbb`; standard ERC-20 selectors only
- `0xd1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1` (rate oracle with a fixed rate): entered with `0xf36089ec`

## Constants that differ between contracts with one skeleton

- `pool`, pc 0x0: `0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa` at base `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1`; `0xcccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc` at base `0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2`
