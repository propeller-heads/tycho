# ethereum-unipool-v3

Substreams package for UniPool V3 pairs. Emits protocol system `unipool_v3` with component type
`unipool_v3_pair`, one component per pair, its id the pair's address.

Two manifests share one wasm binary: the factory and the beacon have the same addresses on both
chains. The manifests differ in their package name (`ethereum_unipool_v3`, `arbitrum_unipool_v3`),
their network (`mainnet`, `arbitrum-one`) and their start block.

A `File.sol:line` below is a line of the pair implementation's source as verified on Sourcify
(the Arbitrum implementation, at the same address, has the same code hash):
https://repo.sourcify.dev/1/0xe9a6bec51b484f5eb55b0528616e4378fa3080d7.

At Ethereum block 26577325 and Arbitrum block 531056934, the factory
`0x4bD8A625EcF080Ba815bAeC7107CCc0021A25b85` is an ERC1967 proxy of the UUPS implementation
`0x8bfd631b32d66e1251d32670ceae5e0d66c805c7`, code hash
`0xee4ebb691e53be3b05430da5b57eca5f443edb6a0489ea18b50b8445e4779ac9` on both chains, whose source is
verified on Etherscan (https://etherscan.io/address/0x8bfd631b32d66e1251d32670ceae5e0d66c805c7#code)
and Arbiscan (https://arbiscan.io/address/0x8bfd631b32d66e1251d32670ceae5e0d66c805c7#code), and the
beacon `0xFB483815CE5c3eE47D5c0159c4949cB730db8560` has code hash
`0x6c086ffaf31221df592a0ff0b09e5f37677e500a1cf9d941f790d8ed11b67073` on both. What the package takes
from the factory is its interface as the pair implementation's verified source holds it,
`src/interfaces/IUniPoolFactory.sol`: `PairCreated` (`IUniPoolFactory.sol:57-68`),
`PAIR_CREATOR_ROLE` (`:546-549`), `pause` (`:511-517`) and `getPairBeacon`, the beacon of every pair
(`:566-569`). From the beacon it reads `Upgraded`, as `abi/UpgradeableBeacon.json` declares it.

| Manifest | Chain | initialBlock | What it is |
| --- | --- | --- | --- |
| `ethereum-unipool-v3.yaml` | Ethereum | 26508261 | the pair beacon's deployment (its `Upgraded`); the factory follows at 26508270 |
| `arbitrum-unipool-v3.yaml` | Arbitrum | 528023507 | the pair beacon's deployment; the factory follows at 528023545 |

## Components

The factory's `PairCreated(token0, token1, pair, tier, salt, totalPairs)` creates a component with
the tokens in the pair's own order, which is the creator's, not sorted by address (USD₮0 is token0
in front of WETH). No static attribute: nothing the simulation reads is immutable outside storage.
Pair creation is gated by the factory's `PAIR_CREATOR_ROLE` (`IUniPoolFactory.sol:546-549`).

## State attributes

The storage a swap of the pinned implementation reads or writes, each field under its Solidity name
in snake case and holding its bytes as stored: big-endian at the field's own width, two's complement
for a signed field.

| Entity | Attributes |
| --- | --- |
| pair | the scalars of `PAIR_FIELDS` (`src/layout.rs`) |
| token side `i` | `token{i}/{field}`, the scalars of `TOKEN_FIELDS` |
| order tick | `exec{i}/{tick}/populated` (the `execBitmap` bit), then `lent/` and `dead/` each with `version`, `tag` and the fields of the `ExecBucket` at that version |
| loan tick | `loans{i}/{tick}/populated` (the `tickBitmap` bit), `version` and the fields of the `TickData` at that version |
| liquidity cell | `cells/{tick}/{idle0,idle1}` |
| `implementation` | the implementation behind the beacon, 20 bytes |
| `paused` | present while `pausedMask` has its `PAUSE_SWAP` bit, which stops every swap |

A tick or a cell has attributes while it holds something: all of them are created when it starts to
and deleted when it stops. The transient storage a swap leaves to the next swap of its transaction
is not emitted: a transaction ends with it empty.

## How the state is read

`map_pair_txs` takes, per successful transaction and pair, the last value of every pair slot
written in a call that did not revert, and the ticks the pair's logs name. `store_pair_slots` keeps
every pair slot ever written, so `map_protocol_changes` reads the storage before a transaction at its
first ordinal and after it with the transaction's writes on top. The slot table is the compiler's
storage layout (`src/layout.rs`), as code constants.

A mapping slot is a hash: a write cannot be read back to its tick. When one of the pair's four
naming events (`ticks.rs`) names a tick, `store_pair_slots` records it, with the slots that are the
tick's own at every version (`owners.rs`): its cell's idle tokens and, for each token side, its
`tickVersion` and `execVersions` slots and its two bitmap words. The slots of an order bucket and of
a loan's tick data sit at a version, and every write of one logs an event naming its tick:
`OrderPlaced`, `OrderFilled`, `ExecBucketUpdated`, `ExecBucketPotUpdated`, `OutputOwedUpdated`,
`ClosedSlotSettled` or `TickDataUpdated`. `ticks.rs` lists each function of the implementation that
writes one, with the line of the event that follows the write in the same call. The pair's fallback
delegates its view selectors to a satellite outside the implementation's source, which
`UniPoolPair.sol:61-62` states implements only view and pure functions, so it writes none. After
each transaction of a pair, `map_protocol_changes` looks up the slots the transaction wrote, outside
the `Storage` struct's own. A cell or `tickVersion` slot brings in its tick, an `execVersions` slot
those of its two ticks that were named, a bitmap word the named ticks whose bit changed (a sweep
clears the bit of a sub-bucket worth nothing without a log, `UniPoolPairSweep.sol:995-998`, and a
liquidation bumps a loan tick's version and clears its bit, `UniPoolPairLiquidate.sol:1831-1832`).
The ticks the transaction's logs name are brought in when a naming event ever named them. Each tick
brought in is read before and after, and its attribute changes are emitted. A tick's storage becomes
nonzero only at an action that logs one of the four naming events: every write of the implementation
to a tick mapping either names its tick or needs state of that tick that such an action created. The
pairs' histories to 4 December 2026 hold no tick write before its tick was named.

A transaction reads, each once, the slots of the `Storage` struct it wrote that hold scalars, the
slot of `pausedMask`, the earlier value of each bitmap word it wrote and the slots of the ticks
brought in. It looks up the owner of each slot it wrote outside the `Storage` struct, and checks
whether a tick was named once per tick that its logs, a versions slot or a changed bitmap bit bring
in, unless the transaction names it itself. Over the pairs' histories to 4 December 2026, a
USDC/USDT swap that writes no tick reads 15 keys (Ethereum block 26541583), where a scan of every
tick ever named would read 89; its swap of block 26553108, which fills orders at two ticks, reads
171, where the scan would read 1681.

## Balances

The component balance of each token is the pair's `balanceOf`: the pair reads it in a swap (the
orders' delivery budgets, `UniPoolPairClaim.sol:32-33`). It follows every `Transfer` of the token
from or to the pair, and WETH's `Deposit` and `Withdrawal`, through
`tycho_substreams::balances::extract_balance_deltas_from_tx`. Every transaction of a block is read,
since a plain transfer to the pair moves its `balanceOf` without calling it. A log's token is
checked first, against the pairs' tokens (the `token:` keys of `store_pairs`), and only a log of
one of them looks its holders up as pairs; both lookups are cached per block. A transfer from the
pair to itself, which anyone can make with `transferFrom(pair, pair, 0)`, gives no delta: it leaves
the pair's `balanceOf` as it was, and `extract_balance_deltas_from_tx` skips it from
`tycho-substreams` 0.8.3 on.

The store reads per block, each a host call: on Ethereum, blocks 26527061 to 26529060, 333 on
average (51 tokens and 282 holders; median 323, at most 1536); on Arbitrum, blocks 529160823 to
529168822, 4.2 on average (at most 160).

What would move a balance without such a log, not handled: a token that rebases or charges a fee
on transfer (USDC, USDT, WETH, USD₮0 and EV did neither in the pairs' histories to 4 December
2026); Ethereum USDT's `destroyBlackFunds`, which empties a blacklisted address without a `Transfer`
(USDT then refuses the pair's transfers too); a transfer to the pair's address before its creation
(the pair is created with CREATE2 at a predictable address). Over those histories, to Ethereum
block 26553131 and Arbitrum block 529873165, the three pairs' balances match their `balanceOf` at
every block.

A transfer earlier in the creation block is counted, as the modules read the pair store as of the
end of the block; one in an earlier block is not, and the pair would then start with a balance under
its `balanceOf`: quotes that pay from that balance can then be lower than the pair's. The package
does not seed balances from `balanceOf` at creation: that is an RPC call from the module, which the
native tests cannot replay, and a seed read after the creation block would need that block's own
deltas of the pair dropped. Creating pairs is gated by the factory's `PAIR_CREATOR_ROLE`, whose
holder can check that the predicted address holds nothing.

## Pauses

`paused` follows the `PAUSE_SWAP` bit of `pausedMask`, the only bit that stops a swap; the whole
mask is also a state attribute. The factory pauses a pair with `pause(flags, pairs)`
(`IUniPoolFactory.sol:511-517`), which calls the pair's `setPaused`, open to the factory alone and
a write of `pausedMask` (`UniPoolPair.sol:550`, `UniPoolPairMarketSetters.sol:116-124`), so every
pause is a storage write the package reads.

## Upgrade boundary

| Dependency | How it is followed | What breaks |
| --- | --- | --- |
| The pairs' implementation (behind the beacon `0xFB483815CE5c3eE47D5c0159c4949cB730db8560`, code hash `0x6c086ffaf31221df592a0ff0b09e5f37677e500a1cf9d941f790d8ed11b67073`) | `map_upgrades` reads the beacon's `Upgraded` and sets `implementation` on every pair created before it | the slot table and the tick events (`ticks.rs`: the four naming events and the six of the buckets and tick data) are those of implementation `0xe9a6…80d7`; the simulation refuses a pair that runs another |
| The pairs' views satellite `0xc025299ccd0de9f7f5258137bc7a771187046abc`, to which the pair's fallback delegates | with the implementation, which holds its address as the immutable `VIEWS` (`UniPoolPair.sol:43`) | the package takes it to write no pair state (How the state is read); its dispatcher exposes only the view and pure selectors of `IUniPoolPairViews` and `supportsInterface` |
| The factory (`0x4bD8…5b85`, ERC1967 proxy of the UUPS implementation `0x8bfd631b32d66e1251d32670ceae5e0d66c805c7`, code hash `0xee4ebb691e53be3b05430da5b57eca5f443edb6a0489ea18b50b8445e4779ac9`, source verified on [Etherscan](https://etherscan.io/address/0x8bfd631b32d66e1251d32670ceae5e0d66c805c7#code) and [Arbiscan](https://arbiscan.io/address/0x8bfd631b32d66e1251d32670ceae5e0d66c805c7#code)) | not followed | `PairCreated`'s signature, the CREATE2 deployment of pairs through the beacon |
| The tokens | not followed | see Balances |

## Build

```bash
cd protocols/substreams
(cd ethereum-unipool-v3 && substreams protogen ethereum-unipool-v3.yaml --exclude-paths="sf,google,tycho")
cargo build --package ethereum-unipool-v3 --target wasm32-unknown-unknown --release
cargo test --package ethereum-unipool-v3
cd ethereum-unipool-v3
substreams run ethereum-unipool-v3.yaml map_protocol_changes -e mainnet.eth.streamingfast.io:443 -s 26527061 -t +100
substreams run arbitrum-unipool-v3.yaml map_protocol_changes -e arb-one.streamingfast.io:443 -s 529160823 -t +100
```

`cargo test` replays the three pairs' histories through every module and checks the attributes and
balances they end with against the pairs' states read on chain (`src/replay.rs`). It checks every
transaction against a scan of every named tick, on those histories and on synthetic blocks of
several transactions with version bumps, loans and liquidations.
