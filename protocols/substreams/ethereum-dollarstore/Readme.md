# ethereum-dollarstore

Indexes DollarStore, a singleton that swaps listed stablecoins 1:1 in normalized 6-decimal units,
with no fee, as the native protocol `dollarstore`. The simulation is
`tycho-simulation/src/evm/protocol/dollarstore`.

## Components

Assets sit in the hub pool (pool 0) or in spoke pools (one asset each). `getSwapQuote` and
`swapExactInput` route hub-hub and hub-spoke pairs; they refuse spoke-spoke, which only
`swapSpokeToSpoke` trades, so spoke-spoke pairs are not components. A component is one pair:

- id: `keccak256(store ++ token0 ++ token1)` with `token0 < token1`.
- tokens: the two assets, sorted.
- state attribute `balance_owner`: the store. This package emits it with the pair's other
  attributes in the transaction that creates the pair. The indexer reads a component's balance
  owner from it, and the balance lens reads the store's views.
- created by the `AssetListed` event that first pairs its two assets. An asset listed again (after
  its spoke pool is removed) in another kind of pool creates the pairs that kind adds; its earlier
  pairs stay, paused while they cannot trade, since Tycho cannot delete a component.

## What is indexed

Every module starts at the proxy's creation block, 26294489.

| Data | Source |
|---|---|
| Pair state (attributes below) | the proxy's storage writes, every slot, kept in `store_slots` and decoded per pair (`src/slots.rs`) |
| Price feed rounds | the `AnswerUpdated` events of the feed's aggregator (a feed with no `aggregator()` is refused; see Known limitations); a batched `eth_call` of `aggregator()`, `latestRoundData()` and `decimals()` when a store `AssetListed` or `PriceFeedUpdated` names the feed, when the feed writes storage (a proxy changing aggregator), and when the aggregator writes storage without emitting a round, at most once per feed and block (`src/chainlink.rs`) |
| Component balances | what the pair can pay out in each token, derived from the same storage as the attributes (`src/pair_state.rs`); see Balances below |

`map_protocol_changes` re-derives every pair after each transaction that can change it
(`changes_pairs` lists them) and emits the attributes and balances that changed since the pair
was last derived. The store's state comes from storage writes rather than events, so no writer
of it is missed.

Attributes, as the simulation reads them (`t0`/`t1` are the sorted tokens; `q01` is the line
offering token 0 for token 1, `q10` the reverse; values are big-endian integers):

| Attribute | Store state |
|---|---|
| `paused` | Tycho's pause model: `[1]` while the pair cannot trade at all (Tradability, below), deleted when it can |
| `store_paused` | the global pause (`PausableUpgradeable`) |
| `hub_paused` | `pools[0].paused` |
| `peg_tolerance`, `max_staleness` | `CoreStorage` |
| `impl_reviewed` | 1 while the proxy's ERC-1967 implementation is in the `reviewed_implementations` param |
| `t*_pool_id`, `t*_scaling`, `t*_listed`, `t*_deposit_paused`, `t*_feed` | `assetConfig[token]` |
| `t*_reserve` | `reserves[poolId][token]` |
| `t*_feed_round_id`, `t*_feed_answer`, `t*_feed_updated_at`, `t*_feed_answered_in_round`, `t*_feed_decimals` | the feed's latest round; absent while it cannot be read |
| `spoke_paused`, `spoke_status`, `spoke_dlrs_reserve`, `spoke_min_dlrs_reserve` | the spoke pool of a hub-spoke pair |
| `q*_head`, `q*_count`, `q*_depth` | the pair's two directed queues |
| `pos_<id>_amount`, `pos_<id>_next` | each position in those queues; deleted when it leaves them |

## Tradability

The simulation reproduces `getSwapQuote`: a direction is refused, with zero limits, while the store
is paused, an asset is unlisted, the spoke is paused, the spoke is winding down (spoke to hub), or
the offered asset fails the inflow check (deposits paused, its pool paused, or its feed missing,
stale against the block's timestamp, or off peg). Otherwise it fills from the opposite queue, then,
once up to eight earlier same-direction positions are settled from reserves, from reserves.

A swap's gas is a fixed amount, plus a further amount for each queued position it settles (a token
transfer to the position's owner and the queue writes). The simulation's `SWAP_GAS` and
`SETTLE_GAS` hold them. `testGasOfSettledPositions` in
`tycho-execution/contracts/test/protocols/DollarStore.t.sol` measures them as `RoutedSwapMeter`
describes, against `tycho-execution/contracts/test/assets/dollarstore_gas.json`, which a Rust test
ties to the constants.

Only a pair that cannot trade at all carries Tycho's `paused` attribute: the store is paused, the
implementation is not reviewed, or the store's own state refuses both directions. A direction is
refused by the route (either token unlisted, the spoke paused, or a spoke offered while it winds
down) or by the offered token's deposits or pool being paused. A paused hub pool, for instance,
pauses a hub-hub pair, but a hub-spoke pair only together with a gate on the spoke token's
direction (the spoke winding down, or the spoke token's deposits paused). The feed gates depend
on the block's time, so they are simulation state, as is every gate that leaves one direction
trading.

## Upgrade boundary

| Dependency | How the package follows it |
|---|---|
| Implementation behind the proxy | its ERC-1967 slot: on an upgrade to an implementation not in `reviewed_implementations`, `impl_reviewed` turns 0 and every pair refuses to trade until the native simulation is checked against the new implementation and the param updated |
| Swap library linked into the implementation | part of the implementation's code, so covered by the same check |
| Storage layout (`CoreStorage`, `RegistryStorage`, `QueueStorage`) | `src/slots.rs`; a new implementation that moves state needs a package change |
| Price feed per asset | `PriceFeedUpdated`, or listing the asset again, names the new feed; its aggregator changes are followed by `aggregator()` |
| Aggregator type behind each feed | not checked: the package takes a feed's latest round to be the last `AnswerUpdated` its aggregator emitted, which holds for `AccessControlledOCR2Aggregator 1.0.0`, the type behind all four listed feeds at block 26553623 (`typeAndVersion()`). A feed moved to an aggregator of another type needs this checked before its rounds can be trusted |
| Event `AssetListed` | component discovery |

DollarStore upgrades through a timelock, so there is notice before an upgrade lands: the store's
`upgrader()` is `0x9240F61f843276cF9d269eDB2C846DdE96184712`, whose `getMinDelay()` is 1,209,600
seconds (14 days), with no pending upgrader, at block 26553623. DollarStore
(contact@dollarstore.xyz) tells the Tycho team when an upgrade is queued, so the native simulation
can be checked against the new implementation before it executes.

## Balances

USDC and USDS are hub assets; USDG and PYUSD are spokes.

Each pair's balance of a token is what a swapper could get out of the pair in that token now:

- the escrow of queued positions on the other side of the same pair, which a swap fills first;
- plus the reserve the store pays from in that direction, once the swap has settled up to eight
  earlier positions queued in the same direction from it. If those positions do not clear (more
  than eight, or one larger than what is left), the swap gets nothing from the reserve, and
  neither does the balance.

That is what `getSwapQuote` returns for an unbounded swap, without the gates; `src/tests.rs`
(`test_balances_equal_the_unbounded_quote`) checks it against every recorded unbounded quote above
zero. The balance lens (`adapter-integration/evm/src/balance-lenses/DollarStoreBalances.sol`) reads
the same from the store's views. The store has no view of a queue's order, so the lens takes the
queued position ids from the pair's `q*_head` and `pos_<id>_next` attributes, reads each position
from the store, and reverts if the ids do not account for the queue's depth.

Balances leave out the gates: the pauses, deposits paused, the feeds, and a winding-down spoke
refusing spoke to hub swaps. A pair that cannot trade still reports what it would pay, and its
limits are zero. Both balances are zero while either token is unlisted.

**Shared reserves are counted in full by every pair that pays from them.** Several pairs can pay
from the same reserve. Each of them reports the whole reserve, because a swapper can take all of it
through any one of them. Dividing it between the pairs would understate what each pair can trade.
As a result, a token's balances summed across pairs can exceed what the store holds. One swap
lowers what every pair sharing that reserve can pay.

*Scenario 1: a hub ↔ hub pair and a hub ↔ spoke pair share the hub's USDC (block 26400200).* The
hub reserve holds 2,498,271.50 USDC.

- USDC/USDS (hub ↔ hub) reports 2,498,271.50 USDC: a USDS → USDC swap pays from the hub reserve
  with no other cap.
- USDC/USDG (hub ↔ spoke) reports 1,109,731.05 USDC: a USDG → USDC swap pays from the same hub
  reserve, but is also capped by the USDG spoke's DLRS reserve above its minimum, here
  1,109,731.05.
- Summed, the pairs report 3,608,002.55 USDC against 2,498,271.50 held.
- If a swapper takes 2,000,000 USDC through USDC/USDS, 498,271.50 is left. From then on, both pairs
  report at most 498,271.50.

*Scenario 2: two hub ↔ spoke pairs share the USDG spoke's reserve (block 26400200).* The USDG
spoke holds 890,317.63 USDG.

- USDC/USDG and USDS/USDG each report 890,317.63 USDG: a USDC → USDG or USDS → USDG swap pays from
  the spoke's reserve.
- Summed, that is 1,780,635.25 against 890,317.63 held.

*Scenario 3: queue escrow belongs to one pair (block 26299700).* The store holds 150 USDG: 49 in
the spoke reserve and 101 escrowed by a queued USDG → USDC position.

- USDC/USDG reports 150 USDG, because a USDC → USDG swap is paid from the escrow first, then from
  the reserve.
- USDS/USDG reports 49 USDG, because a USDS → USDG swap can't fill the USDG → USDC queue.
- Only the 49 of reserve is counted twice: the pairs report 199 against 150 held.

In general, a token's summed balance can exceed the store's holdings by up to its shared reserve
times one less than the number of pairs that pay from it. Escrow is never counted twice. The escrow
of a parked position (one whose payout the token refused) stays in the store but in no pair's
balance, since no swap pays from it. `src/tests.rs` (`test_balances_match_the_readme_scenarios`) and
`DollarStoreBalances.t.sol` check these numbers against the recorded and the on-chain state.

## Known limitations

- Pair balances count shared reserves in full in every pair that pays from them, so summed across
  pairs they overstate the store's holdings (Balances, above).
- USDC, PYUSD and USDG can be paused by their token contracts, and can freeze addresses. While a
  token is paused, or the store or a swap's recipient is frozen in it, swaps that move it revert on
  chain, but the simulation still quotes them: the package follows the store's state, not the
  tokens'.
- tycho-simulation assumes every payout to a queued counterparty succeeds. On chain, a payout the
  token refuses (a frozen owner) parks the position: it leaves the queue with its escrow, and the
  swap fills from the later positions or the reserve instead. The swap then succeeds with another
  state than simulated, or falls short and reverts.
- Pairs that pay out the same asset draw on one reserve, and each reports the whole reserve as its
  limit. A swap simulated on one pair does not lower the other's limit, so an order split across
  both can exceed the reserve and revert on chain.
- When a feed cannot be read (`aggregator()`, `latestRoundData()` or `decimals()` fails), the
  package stores an empty source and round for it, so the pairs that offer its asset refuse to
  trade. The package reads it again in a block where a store `AssetListed` or `PriceFeedUpdated`
  names it or it writes storage, and once its source is known, its next `AnswerUpdated` gives a
  round again. A feed that is not an `EACAggregatorProxy` is refused this way, since a bare
  aggregator may be access controlled. It stays followed. Each block in which it writes storage (for
  a bare aggregator, every round) costs one failing read, and each transaction that writes it
  re-derives every pair. None of the four listed feeds is one: all are proxies at block 26553623. A
  round read by `eth_call` is the round at the end of its block.
- The package reads feeds as an outside caller and does not follow a feed's access list: if a feed
  stops serving the store (an access change) while it still answers outside callers and keeps
  emitting rounds, the package keeps quoting the asset while the store refuses it.
- A removed spoke's asset stays in the package's asset list, so a hub asset listed later gets a pair
  with it. That pair is paused until the asset is listed again, and then trades with no new
  component.
