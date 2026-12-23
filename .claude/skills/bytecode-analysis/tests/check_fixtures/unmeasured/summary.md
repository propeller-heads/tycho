# Bytecode check: example_system

- result: closed
- coverage: not measured, no harness test file

## executor

- skeleton `0x3937935f7dd581e89fd215d7fdfd237d057ffc92d9a4f3d0525a197b0e6461f7`, analysed at base `0xe1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1`
- branch edges: 2 feasible, 0 panic-exempt, 0 dominated, 0 accepted, 0 open, 2 not measured, 0 ruled out by a constant
- reads: 2 decided, 0 open
- calls: 2 decided, 0 open
- env: 0 decided, 0 open
- writers: 1 decided, 0 open

### Accepted

- `read:transient.array(0x5, 4)` (array keyed by unknown, read at pc 30, written by `0x01020304`): scratch values that the executor writes before it reads them
- `call:50` (CALL at pc 50, `swap(uint256)`, argument 0 from `read:transient.array(0x5, 4)`): the encoder only ever passes a pool of the component
- `call:60` (CALL at pc 60): callback path that the encoder never selects
- `writer:transient.array(0x5, 4)/0x01020304` (no caller check found): written and read within the same swap

### Not measured, for information

- `branch:10/taken` (fork)
- `branch:10/fallthrough` (fork)

## pool

- skeleton `0xc36335eb4d8a2306c63e20809ffb2c01291a86f23fddbd73ffede63b2ed9323e`, analysed at base `0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1`
- branch edges: 8 feasible, 1 panic-exempt, 1 dominated, 1 accepted, 0 open, 5 not measured, 4 ruled out by a constant
- reads: 4 decided, 0 open
- calls: 2 decided, 0 open
- env: 1 decided, 0 open
- writers: 4 decided, 0 open

### Accepted

- `branch:100/fallthrough` (guard, reverts on fallthrough with `Pool/zero-amount`): the simulation rejects a zero amount before a swap is encoded
- `read:mapping(0x2)` (mapping keyed by address, read at pc 160, written by `0x1a019e37`): the balances are indexed as storage
- `read:mapping(mapping(0x3))+1` (mapping keyed by address then unknown, read at pc 180, written by `empty`, `other`): an allowance that only a withdrawal spends
- `read:slot(0x1)[0:19]` (slot, read at pc 150, written by `0x03fa0d0b`): indexed as the attribute pocket
- `call:500` (STATICCALL at pc 500, constant target `0xd1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1`, `getConversionRate()`): the oracle returns a fixed rate
- `call:600` (CALL at pc 600, `transfer(address,uint256)`): transfers of the traded tokens
  - entered at pc 520: no constant target, `transfer(address,uint256)`, argument 1 from `read:mapping(0x2)`
  - entered at pc 540: constant target `0xc2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2`, `transfer(address,uint256)`
  - entered without a jump to the function's start: no constant target, `transfer(address,uint256)`
- `env:CALLER@140` (CALLER at pc 140, flows to call:600 argument 1): the caller is the router, which holds the input tokens
- `writer:mapping(0x2)/0x1a019e37` (no caller check found): the swap writes the balances, which the indexer tracks as storage
- `writer:mapping(mapping(0x3))+1/empty` (guarded by `CALLER == 0xf1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1`): only the router sends a call without input
- `writer:mapping(mapping(0x3))+1/other` (no caller check found): reached by no selector that the indexer has to follow
- `writer:slot(0x1)[0:19]/0x03fa0d0b` (guarded by `CALLER == slot(0x0)[0:19]`): indexed from the event the setter emits

### Dominated

- `branch:300/fallthrough` (guard, reverts on fallthrough with `Pool/amount-too-low`): dominated by the guard at pc 100, which reverts with `Pool/zero-amount`

### Not measured, for information

- `branch:100/taken` (guard, reverts on fallthrough with `Pool/zero-amount`)
- `branch:200/fallthrough` (panic guard, reverts on taken)
- `branch:300/taken` (guard, reverts on fallthrough with `Pool/amount-too-low`)
- `branch:400/taken` (fork)
- `branch:400/fallthrough` (fork)

## Excluded contracts

- base `0xc1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1` (traded token): not measured
