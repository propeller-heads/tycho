# Changelog

## v0.1.0

Initial UniPool V3 integration, Ethereum and Arbitrum (factory
`0x4bD8A625EcF080Ba815bAeC7107CCc0021A25b85` and pair beacon
`0xFB483815CE5c3eE47D5c0159c4949cB730db8560` on both, implementation
`0xe9a6bec51b484f5eb55b0528616e4378fa3080d7`). One component per pair the factory creates. Every
storage field a swap reads or writes is a state attribute, decoded from the pair's storage writes at
the compiler's layout; a write to the order, loan and cell mappings is traced to its tick through
the slots each named tick owns and the ticks the pair's logs name. Balances are the pair's
`balanceOf`, from `Transfer` logs and WETH's `Deposit`/`Withdrawal`. `paused` follows the
`PAUSE_SWAP` bit, `implementation` the beacon.
