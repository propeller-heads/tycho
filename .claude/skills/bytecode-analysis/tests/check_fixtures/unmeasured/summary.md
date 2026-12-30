# Bytecode check: example_system

- result: closed
- coverage on base: not measured, no harness test file

## executor on base

- skeleton `0xa53324f05bb72c36c43c6c3af7951c703ce0a576df8a073b7ad431edabd659da`, analysed at `0xe1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1`
- functions: `0x01020304` `swap(uint256,bytes)`
- branch edges: 2 feasible, 0 panic-exempt, 0 accepted, 0 open, 2 not measured, 0 ruled out
- reads: 0 decided, 0 open
- transient reads: 2 decided, 0 open
- calls: 2 decided, 0 open
- env: 0 decided, 0 open
- writers: 0 decided, 0 open

### Accepted

- `transient:array(0x5, 4)` (array, read at pc 0x1e, written by `0x01020304`): scratch values that the executor writes before it reads them
- `transient:unmodelled@0x14` (unmodelled, read at pc 0x14, no writers): flag that the router sets and clears within one call
- `call:0x32` (CALL at pc 0x32, `swap(uint256)`): the encoder only ever passes a pool of the component
- `call:0x3c` (CALL at pc 0x3c): callback path that the encoder never selects

### Not measured, for information

- `branch:0xa/taken` (fork)
- `branch:0xa/fallthrough` (fork)

## pool on base

- skeleton `0x1bcacc8e11afbf0ce76e1326b4fa40b7ad941917b652defe7bda194f95518e8f`, analysed at `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1`, `0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2`
- functions: `0x1a019e37` `swap(uint256)`, `0x2e1a7d4d` `withdraw(uint256)`
- branch edges: 8 feasible, 1 panic-exempt, 2 accepted, 0 open, 5 not measured, 2 ruled out
- reads: 4 decided, 0 open
- transient reads: 0 decided, 0 open
- calls: 2 decided, 0 open
- env: 1 decided, 0 open
- writers: 4 decided, 0 open

### Accepted

- `branch:0x64/fallthrough` (guard, reverts on fallthrough with `Pool/zero-amount`): the simulation rejects a zero amount before a swap is encoded
- `branch:0x12c/fallthrough` (guard, reverts on fallthrough with `Pool/amount-too-low`): the executor passes a minimum of zero
- `read:mapping(0x2)[0:31]` (mapping, read at pc 0xa0, written by `0x1a019e37`): the balances are indexed as storage
- `read:mapping(mapping(0x3))+1[0:31]` (mapping, read at pc 0xb4, written by `empty`, `other`): an allowance that only a withdrawal spends
- `read:slot(0x1)[0:19]` (slot, read at pc 0x96, written by `0x03fa0d0b`): indexed as the attribute pocket
- `call:0x1f4` (STATICCALL at pc 0x1f4, constant target `0xd1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1`, `getConversionRate()`): the oracle returns a fixed rate
- `call:0x258` (CALL at pc 0x258, constant target `0xc2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2` or an unknown one, `transfer(address,uint256)`): transfers of the traded tokens
- `env:CALLER@0x8c` (CALLER at pc 0x8c): the caller is the router, which holds the input tokens
- `writer:mapping(0x2)[0:31]/0x1a019e37` (in the contract's own code): the swap writes the balances, which the indexer tracks as storage
- `writer:mapping(mapping(0x3))+1[0:31]/empty` (in the contract's own code): only the router sends a call without input
- `writer:mapping(mapping(0x3))+1[0:31]/other` (in the contract's own code): reached by no selector that the indexer has to follow
- `writer:slot(0x1)[0:19]/0x03fa0d0b` (`setPocket(address)`, in the contract's own code): indexed from the event the setter emits

### Exempt panics, for information

- `branch:0xc8/taken` (guard, reverts on taken with `Panic(0x41)` (memory allocation))

### Not measured, for information

- `branch:0x64/taken` (guard, reverts on fallthrough with `Pool/zero-amount`)
- `branch:0xc8/fallthrough` (guard, reverts on taken with `Panic(0x41)` (memory allocation))
- `branch:0x12c/taken` (guard, reverts on fallthrough with `Pool/amount-too-low`)
- `branch:0x190/taken` (fork)
- `branch:0x190/fallthrough` (fork)

## Excluded contracts on base

- `0xc1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1` (traded token): not measured

## Constants that differ between contracts with one skeleton

- `pool`, pc 0x0: `0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa` at base `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1`; `0xcccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc` at base `0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2`
