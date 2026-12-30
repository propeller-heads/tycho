# Bytecode check: example_system

- result: closed
- coverage on base: 4 traces

## executor on base

- skeleton `0xa53324f05bb72c36c43c6c3af7951c703ce0a576df8a073b7ad431edabd659da`, analysed at `0xe1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1`
- functions: `0x01020304` `swap(uint256,bytes)`
- executed at `0xe1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1`
- branch edges: 2 feasible, 2 executed, 0 panic-exempt, 0 accepted, 0 open, 0 ruled out
- reads: 0 decided, 0 open
- transient reads: 2 decided, 0 open
- calls: 2 decided, 0 open
- env: 0 decided, 0 open
- writers: 0 decided, 0 open

### Accepted

- `transient:array(0x5, 4)` (array, read at pc 0x1e, written by `0x01020304`): scratch values that the executor writes before it reads them
- `transient:unmodelled@0x14` (unmodelled, read at pc 0x14, no writers): flag that the router sets and clears within one call
- `call:0x3c` (CALL at pc 0x3c, not traced): callback path that the encoder never selects

### Settled calls, for information

- `call:0x32` (CALL at pc 0x32, `swap(uint256)`): `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1` `pool`; `0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2` `pool`

## pool on base

- skeleton `0x1bcacc8e11afbf0ce76e1326b4fa40b7ad941917b652defe7bda194f95518e8f`, analysed at `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1`, `0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2`
- functions: `0x1a019e37` `swap(uint256)`, `0x2e1a7d4d` `withdraw(uint256)`
- executed at `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1`, `0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2`
- branch edges: 8 feasible, 5 executed, 1 panic-exempt, 2 accepted, 0 open, 2 ruled out
- reads: 4 decided, 0 open
- transient reads: 0 decided, 0 open
- calls: 2 decided, 0 open
- env: 1 decided, 0 open
- writers: 4 decided, 0 open

### Accepted

- `branch:0x64/fallthrough` (guard, reverts on fallthrough with `Pool/zero-amount`): the simulation rejects a zero amount before a swap is encoded
- `branch:0x12c/fallthrough` (guard, reverts on fallthrough with `Pool/amount-too-low`): the executor passes a minimum of zero
- `read:mapping(mapping(0x3))+1[0:31]` (mapping, read at pc 0xb4, written by `empty`, `other`): an allowance that only a withdrawal spends
- `env:CALLER@0x8c` (CALLER at pc 0x8c): the caller is the router, which holds the input tokens
- `writer:mapping(0x2)[0:31]/0x1a019e37` (in the contract's own code): the swap writes the balances, which the indexer tracks as storage
- `writer:mapping(mapping(0x3))+1[0:31]/empty` (in the contract's own code): only the router sends a call without input
- `writer:mapping(mapping(0x3))+1[0:31]/other` (in the contract's own code): reached by no selector that the indexer has to follow
- `writer:slot(0x1)[0:19]/0x03fa0d0b` (`setPocket(address)`, in the contract's own code): indexed from the event the setter emits

### Settled calls, for information

- `call:0x1f4` (STATICCALL at pc 0x1f4, `getConversionRate()`): `0xd1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1` excluded, rate oracle with a fixed rate
- `call:0x258` (CALL at pc 0x258, `transfer(address,uint256)`): `0xc1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1` excluded, traded token; `0xc2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2` excluded, traded token

### Exempt panics, for information

- `branch:0xc8/taken` (guard, reverts on taken with `Panic(0x41)` (memory allocation))

## Excluded contracts on base

- `0xc1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1` (traded token): entered with `0x70a08231`, `0xa9059cbb`; standard ERC-20 selectors only
- `0xc2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2` (traded token): entered with `0xa9059cbb`; standard ERC-20 selectors only
- `0xc3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3` (traded token): not entered in the run
- `0xd1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1` (rate oracle with a fixed rate): entered with `0xf36089ec`

## Excluded contracts on ethereum

- `0xc4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4` (traded token): not measured

## Constants that differ between contracts with one skeleton

- `pool`, pc 0x0: `0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa` at base `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1`; `0xcccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc` at base `0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2`
