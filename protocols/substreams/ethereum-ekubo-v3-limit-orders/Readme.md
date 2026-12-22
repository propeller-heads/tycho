# ethereum-ekubo-v3-limit-orders

Indexes the Ekubo v3 `LimitOrders` contract, an on-chain limit order book whose orders are
saved balances in Ekubo's Core, as the native protocol `ekubo_v3_limit_orders`. The simulation is
`tycho-simulation/src/evm/protocol/ekubo_v3_limit_orders` and the executor is
`tycho-execution/contracts/src/executors/ekubo_v3/EkuboV3LimitOrdersExecutor.sol`.

## The book

A book is a pair `token0 < token1`, the native token being the zero address. Its asks sell token0
for token1 and its bids sell token1 for token0, each at a level: a level is 100 ticks, so adjacent
levels are a basis point apart, and levels run from -887228 to 887228. An ask at level `L` sells
token0 at `1.000001^(100 * L)` token1 each, and a bid at level `L` sells token1 at
`1.000001^(-100 * L)` token0 each. The book charges takers no fee.

A level holds two sizes, both in the token its side sells: what takers have not filled of its
head cohort, and the size of the cohort queued behind it, which later makers join once the head
is partly filled. A take fills the head, then the queued cohort, which becomes the head.

A take (`LimitOrders._take`) names a window of levels and walks the live levels of one side from
the best price on, filling at each level's price: what the rest of the input pays for, rounded
down, charged rounded up. It finds the live levels in bitmaps, one word for every 256 levels.

## Components

A component is one band: the 256 levels of one bitmap word of one book, on both sides, about 2.6%
of price. A swap through a band is a take over exactly that word, so it reads one bitmap word and
its state is bounded. A book's other bands are other components.

- id: `keccak256(abi.encode(limitOrders, token0, token1, word))`, where `word` is
  `(level + 0x800000) >> 8` for the band's levels. The contract address keeps the bands of
  another deployment apart.
- tokens: the book's two, sorted.
- static attributes: `limit_orders`, the contract; `min_level` and `max_level`, the band's lowest
  and highest level, big-endian `int32`. The two bands the range of levels ends in hold fewer
  than 256.
- created by the first transaction that writes a size of one of its levels. A band whose orders
  are all filled or withdrawn stays, with no level and zero limits, since Tycho cannot delete a
  component.

## What is indexed

Every module starts at the contract's creation block, 26666613, and reads only the block's traces:
there is no `eth_call`, so a block is indexed the same whenever it is read.

| Data | Source |
|---|---|
| Level sizes (attributes below) | the contract's storage writes, in calls that did not revert. `forwarded_2374103877` is its only function that writes storage, and the book is the pair in the second and third words of its arguments, whatever the action. A written slot is matched against the book's layout (`LimitOrdersStorageLayout`, `src/book.rs`); bitmap words and order slots are left out |
| Component balances | each write's size after it less its size before it, in the token its side sells; see Balances below |

The sizes come from storage writes rather than from the contract's logs, so no path that changes
a level is missed: placing, taking, withdrawing, and whatever the contract's logs do not name.

Attributes, as the simulation reads them, 32-byte big-endian integers:

| Attribute | Book state |
|---|---|
| `asks/<level>/remaining`, `bids/<level>/remaining` | `remaining` of the level's head word, its low 112 bits: what takers have not filled of the head cohort. The level's bit in the bitmap is set exactly while this is not zero |
| `asks/<level>/queued`, `bids/<level>/queued` | the slot after the head word: the size of the queued cohort |

A size that becomes zero is deleted, so a band's attributes are those of the levels that hold
something. A transaction reports each size it changed once, with its value after the transaction.

## Swaps

The simulation reproduces `_take` for an exact input the book consumes in full (`consumeAll`),
which is how the executor encodes a swap: what is left of the input once it pays for no more whole
unit at the level the take ends in stays with the book, so the take charges exactly the input. A
swap of token1 for token0 takes the asks from the lowest level, and one of token0 for token1 the
bids from the highest. The simulator refuses inputs below the cost of one output unit at the
best level. If the book changes after a quote and the take fills nothing, the executor reverts
that swap even when the rest of a split could meet the route minimum.

`get_limits` reports the largest input a take uses up: the cost of every level of the side, plus
what is less than the last level's price of one unit. One unit more is left unspent, and the swap
reverts, because the executor has paid Core more than the take owes. The amount of a take is an
`int128`, which caps the input. If even the maximum input cannot buy one unit at the best
level, the side has zero limits and refuses every amount, just like an empty side.

A swap's gas is a fixed amount, plus a further amount for each level it exhausts and for each
queued cohort it promotes to the head of its level. The simulation's `BASE_GAS`,
`EXHAUSTED_LEVEL_GAS` and `PROMOTED_COHORT_GAS` hold them. `testGasOfTakes` in
`tycho-execution/contracts/test/protocols/EkuboV3LimitOrders.t.sol` measures them as `TakeMeter`
describes, against `tycho-execution/contracts/test/assets/ekubo_v3_limit_orders_gas.json`, which a
Rust test ties to the constants.

## Balances

A band's balance of a token is what its levels sell of it: the sum, over the levels of the side
that sells the token, of `remaining` and the queued size. That is what a taker can get out of the
band in that token.

Core holds the tokens of every book in one saved balance of the contract, together with the
proceeds makers have not collected, so no token balance on chain is a band's. The balance lens
(`adapter-integration/evm/src/balance-lenses/EkuboV3LimitOrdersBalances.sol`) reads the same sizes
from the contract's storage through its `sload`, and checks the component's id against the
contract, the tokens and the levels it is given.

## Upgrade boundary

| Dependency | How the package follows it |
|---|---|
| The `LimitOrders` contract | the `limit_orders` param. The contract is not a proxy and has no owner; another deployment is another param, and its bands have other ids |
| Storage layout (`LimitOrdersStorageLayout`, `types/levelHead.sol`) | `src/book.rs`; a deployment that moves state needs a package change |
| Core | not read: the package indexes the contract's own storage. The executor takes through the Core `EkuboV3Executor` names |

## Known limitations

- Each band needs a separate swap. A solver that fills multiple bands should allocate only the
  cost of the levels it exhausts in each earlier band. Allocating the full input limit can leave
  dust in each band and reduce total output compared with one take across the whole book.
- Only the sizes a take reads are indexed. Orders, their owners and their proceeds are not, so the
  package does not say whose order a level holds.
- Exact-output takes, and takes that leave part of their input unspent, are not simulated: a swap
  is an exact input the book consumes in full.
- Only Ethereum is configured. The encoder checks each band's `limit_orders` address against
  `protocol_specific_addresses.json`, which must match the executor's constructor argument.

## Tests

`src/tests.rs` decodes the storage writes of the first mainnet order, its partial take and its
withdrawal (blocks 26673776, 26674533 and 26674817), and `integration_test.tycho.yaml` lists the
same three states for the range harness.
