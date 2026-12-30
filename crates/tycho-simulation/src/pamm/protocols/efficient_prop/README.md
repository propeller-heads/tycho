# Efficient Prop gas by size

For each direction, `swapSteps(tokenIn, tokenOut, 0)` supplies a step ceiling, the crossing
flag (bit 253) and the multiple-lender flag (bit 254). Each routed size must match that
direction's header. A missing or invalid header leaves direct custody available. Two
reverted probes select flat gas.

Loans and repayments count only live, unfenced lenders without bad debt. Each step must
name its lender by the original venue ID and kind. Two loans in one swap, from two lenders of
one pair, require bit 254 in that direction. Without it such a pool gives each loan from one of
the two, and each size is quoted at the lender its plan names.

## What a swap is charged

A charge is the least gas a fill of its kind was measured to cost in a fresh block, alone in its
transaction, rounded down to 5,000: on that chain where one was measured there, else on the chain
named below. It counts the whole transaction, net of its refund, less 44,000 for the transaction's
base and what surrounds the front's call. A fill whose lender's market or tokens were already
touched, in its block or by hops of its route, can cost less. So can one at a lender its pool has
used before: up to about a seventh less, on a copy of Base. The very first loan at a lender costs
up to about a sixth more. The fill behind each figure, with its chain, its block or fork and its pool,
stands beside the constant in `steps.rs` and `state.rs`. A charge ranks a route. Nothing in this
repository takes a gas limit from it: see [The gas limit](#the-gas-limit).

| Paid from the pool's own tokens | Ethereum | Base | BNB Chain, Arbitrum, Robinhood |
|---|---:|---:|---:|
| By the direct lane, on a listing without a credit mode | 91,000 | 91,000 | 91,000 |
| By the direct lane, on a listing with one | 110,000 | 130,000 | 105,000 |
| By way of the pool's own swap | 255,000 | 210,000 | 210,000 |

The 91,000 comes from a fork of Ethereum alone, the 105,000 and the 210,000 from BNB Chain alone,
and the 130,000 from a test pool by simulation on Base's state. The direct lane's figures with a
credit mode are the least fill measured less the 4,800 that one saves which takes all the pool
holds.

| One lender step | Morpho Blue, Ethereum | Morpho Blue, other chains | Aave V3 | Aave V4 | Lista | Venus |
|---|---:|---:|---:|---:|---:|---:|
| Repay part of a loan | 470,000 | 420,000 | 725,000 | 805,000 | 710,000 | 1,315,000 |
| Repay in full and release collateral | 475,000 | 420,000 | 690,000 | 785,000 | 670,000 | 1,250,000 |
| Release collateral with no debt | 420,000 | 390,000 | 695,000 | 735,000 | 655,000 | 1,260,000 |
| Take a first loan | 540,000 | 455,000 | 755,000 | 940,000 | 780,000 | 1,700,000 |
| Add to a loan | 550,000 | 455,000 | 675,000 | 865,000 | 730,000 | 1,475,000 |

A lender not measured is charged as the one it is built like: Morpho Blue with proofs as Morpho
Blue, the forks of Aave V3 as Aave V3, the forks of Venus and Compound as Venus. Two steps at Aave
V4 weren't measured: they are charged Aave V3's figure, or the dearer step and 115,000 where that is
more. One of a kind this module doesn't know is charged as Venus, the dearest measured. A pool that
doesn't answer `swapSteps` doesn't say which step a size takes, so a size its lender pays is charged
the least of that lender's column, and the least of theirs where several are open for the pair.

| Two lender steps, in the order made | Morpho Blue, Ethereum | Morpho Blue, other chains | Aave V3 | Venus |
|---|---:|---:|---:|---:|
| Repay in full, first loan | 770,000 | 775,000 | 1,175,000 | 2,410,000 |
| Release collateral, first loan | 785,000 | 815,000 | 1,320,000 | 2,555,000 |
| Release collateral, add to a loan | 795,000 | | | 2,445,000 |
| Repay in full, add to a loan | 725,000 | | | 2,100,000 |
| Repay in full, repay in part | 650,000 | | | |
| Repay in full, repay in full | 660,000 | | | |
| Repay in full, release collateral | 615,000 | | | |
| Release collateral, release collateral | 595,000 | | | |
| First loan, first loan | 900,000 | | | |
| Add to a loan, add to a loan | 900,000 | | | |
| First loan, add to a loan | 920,000 | | | |
| Add to a loan, first loan | 875,000 | | | |

| Two lender steps, one at Morpho Blue and one at Aave V3 | Morpho Blue first | Aave V3 first |
|---|---:|---:|
| Repay in full, first loan | 1,000,000 | 925,000 |
| Release collateral, first loan | 1,090,000 | 930,000 |
| First loan, first loan | 1,135,000 | 1,195,000 |
| Repay in full, repay in full | 850,000 | 860,000 |

Two steps without a figure, among them any other two at lenders of different kinds, are charged the
dearer step's own figure and 115,000. Every pair measured costs more than that.

A lender that a step reads beside its own is in the limit and not in the charge, so a swap on a pair
with several lenders can cost more than it is charged.

On top of these:

- Safety hooks of the pool: 150,000 for the first by the direct lane and 60,000 through the pool's
  swap, 20,000 for each further one, measured with one hook and with three on a fork of Ethereum, at
  a pool without a lender. Beside a lender step the charge is the same, and a pool with safety hooks
  is charged as one that reads its lender. Hooks the pool didn't answer are charged nothing.
- The fallback router: 150,000 where a lender step pays the fill, since the router asks the door for
  its quote ahead of it. A fill from the pool's own tokens is charged nothing more. By the direct
  lane the router took a little more beside a Uniswap V2 pair than `tycho-execution` counts (50,484
  on Base, against 48,000). By the pool's own swap the quote runs that swap's preview once more,
  with its lender's read where it has one, which wasn't measured. By simulation on Base it added
  173,262 more to a first loan at Morpho Blue than `tycho-execution`'s estimator counts. A payback
  and the other lenders weren't measured through it.
- A tokenized stock's checks aren't charged. No real stock was measured in a pool. With a stand-in
  for one, on a copy of Ethereum, they added about 20,000 to a swap from the pool's own tokens.

Where a swap's output at the upper edge of the pool's price band would pass the pool's own tokens,
the pool reads its lender and then pays from its own tokens. `swapSteps` says so for each size (path
2), so the feed holds no width of the band. Such a swap is charged 780,000 at Venus, 370,000 at Aave
V3 and V4, 420,000 at Lista and 270,000 at Morpho Blue. On Ethereum Morpho Blue's read wasn't
measured, so there it is charged 255,000, like every swap from the pool's own tokens. Venus's leaves
room beyond the rounding: 794,376 was measured. Behind Aave V3's read two kinds of fill were
measured: 370,740 with a payback as the next larger size, and 441,428 with a small rest of a pledge
left and new loans shut. No answer of the pool tells them apart, so the lesser is charged.

The pool doesn't name the lender it read, but the next larger size that takes a step does. Where
that one first pays back a loan or releases collateral, it does so at the lender that was read, and
that lender's figure is charged. Where it first takes a loan, its lender's figure is charged too, as
soon as the two sizes are within 1/128, if no other lender of that pair lends. Some sizes stay
charged too low there: until the two are that near, where two lenders of a pair lend, and before a
loan at a pool with safety hooks or one that didn't say whether it has any, the least of the
lenders' figures is charged, and Venus's where one of them is of a kind not known or didn't answer.
That can be up to 187,000 too little at a pool with Morpho Blue and Aave V3, and up to 540,000 with
Venus beside Morpho Blue.

A size within 1/128 under a loan can also be charged too much, where the pool read another lender of
the pair that still holds collateral and is owed nothing: up to about 100,000 at a pool with Morpho
Blue and Aave V3, and 510,000 with Venus beside Morpho Blue. No answer of the pool shows that.

Where a pair has two markets of one lender the pool can read both, which may cost more than one such
charge: no such pair was measured. Where the pool can use no lender on that side (`maxPoolSteps` 0)
it reads none, and is charged as if by its own swap alone. After a loan was paid back and new loans
were shut the pool can name path 2 with a lender it doesn't read, and the fill then costs less than
its charge.

Morpho Blue's figures come from Ethereum's state and from Base's, Aave V3's from Base's, Aave V4's
from Ethereum's (the cheapest of four pairs), Venus's and Lista's from copies of BNB Chain. Morpho
Blue's on Ethereum are those of one pool, wstETH/WETH, whose price costs more to read than a plain
feed: another pair there can cost less. Venus's are the fills measured less 62,000 to 65,105
(105,198 for two steps), so they lie a little under today's cost. Nothing was measured on Robinhood
Chain: a swap there is charged the least of the other chains'. A live fill that borrowed used
572,200 in all in Base's block 76,335,538. In Ethereum's block 26,730,221 one used 561,368 in the
front's own call, before refunds, behind a flash loan at the same Morpho Blue and a trade of the
same wstETH. On a copy of block 26,726,603, before the pool's upgrade in block 26,736,166, the same
loan's front call used 602,759 alone, a transaction of 585,795 after refunds, and 557,359 behind
calls that touched those two and Lido's rate.

## The gas limit

`gas_limit_addition` is what one swap adds to a transaction's gas limit: what the dearest call needs
in hand with the lenders open on the listing's pairs, and more. The dearest of them sets it, by how
many lender steps the pool takes in one swap (`maxPoolSteps`, the larger of the two sides). A pool
that doesn't say counts two.

| Dearest lender open to a swap | One step at most | Two steps |
|---|---:|---:|
| None | 550,000 | 550,000 |
| Morpho Blue | 1,650,000 | 2,500,000 |
| Aave V3 | 2,500,000 | 2,900,000 |
| Lista, Aave V4 | 2,500,000 | 4,500,000 |
| Venus, Morpho Blue read through proofs, any other | 4,200,000 | 5,650,000 |

| On top of that | |
|---|---:|
| Each lender on a pair beside its cheapest to read, one fenced off or in bad debt too | 165,000 at Morpho Blue, 600,000 at Aave V3, 850,000 at Lista and Aave V4, 1,370,000 at Venus and any other |
| Such a second lender on any pair of the listing, once | 600,000 |
| Safety hooks | 330,000 for the first and 110,000 for each further one |
| Each token past the second of a pool with safety hooks, for one that reads what the pool holds | 35,000 |
| Each lender of a pool with safety hooks, for one that reads what the pool holds there | 70,000 at Morpho Blue, 165,000 at Aave V3, 850,000 at Lista and Aave V4, 1,370,000 at Venus and any other |
| A tokenized stock: its checks, which a routed fill runs twice, and dearer transfers | 500,000 |

The needs behind the rows are reckoned from the dearest fills measured, with room for a loan whose
size the pool looks for twice and for what reading a lender's account can take. At the door's call
they are 402,590 with no lender, 1,384,128 for one step and 2,188,349 for two at Morpho Blue,
2,070,403 and 2,486,802 at Aave V3, and 3,429,374 and 4,947,852 at Venus, where 3,262,683 and
4,572,851 were measured. No two steps at Lista or Aave V4 were. The calls above the door each keep a
64th of the gas. With them a tenth or more is left with one kind of lender open, and at least 4 %
with a second lender on a pair. With two kinds, one each way, less can be: 3 % for two steps at
Morpho Blue and Aave V4, and 5 % or more otherwise. A token whose price is read over another token's
takes a second price source: about 28,000 measured, 34,200 reckoned. The rows hold that for both
tokens of a listing.

A pair's debt cap counts what is owed at each of its lenders, so a loan at one reads the others too,
those fenced off or in bad debt among them. A lender that didn't answer is counted as one of a kind
not known.

The limit counts the lenders that the pool had when the book was read. One added or opened again
before the swap lands can take more than the limit holds: the swap then runs out of gas and reverts,
at the cost of that gas, until the next poll has read it. A first lender at Morpho Blue still fits a
swap that the pool pays from its own tokens.

A book names the sum of what applies to its pool. Four hooks and 64 tokens are counted where the
pool didn't answer how many it has. What a stock's checks add, what hooks add for a token and at a
lender other than Morpho Blue and Aave V3, and what a second lender adds are reckoned, not measured.
A listing without a credit mode takes no lender step, so it counts lenders for the hooks alone. A
listing with a credit mode names twice its figure through the fallback router, whose quote runs the
listing's route once more. The Tycho Router's own transfer of the input and its checks are not in
it.

One transaction may have at most 16,777,216 on Ethereum, Base and BNB Chain. On a pool of two tokens
with a safety hook the figure alone passes that with nine lenders at Venus or of a kind not known,
eight where a swap can take two steps, and through the fallback router with three and two. It does
sooner where several are the pair's own, since each of those beside the cheapest adds its read too,
one fenced off or that didn't answer included. One that didn't answer counts twice on a pool with a
safety hook: as the pair's and for the hook.
If a limit is above what the chain lets one transaction use, leave that route out. Don't lower the
limit: with less gas the swap can fail.

## Between two sampled sizes

- Where both take the same number of lender steps, a size between them is quoted along the line
  between them and charged the lower of their two figures.
- Nothing is quoted where the number of steps changes, or where a size between them was left out as
  its number of steps or its charge changed within the book's life, or, on a pair with a Lista
  lender, one of an unknown kind or two that lend, the lender of a step, and at Lista the step
  itself.
- Lista's market leaves no loan under about 15 dollars. A pool can refuse a payback that would leave
  less: of a small loan, where the collateral left over doesn't cover the 15 dollars, or of any loan
  while the pool is stopped.
- With two lenders that lend on one pair a pool can split a loan, refuse a larger one, and give one
  larger still from the second alone. Those last sizes can stay unquoted, where no size the feed
  asks falls among them.
- On a pair with a Lista lender, one of an unknown kind or two lenders that lend, the sizes past a
  refused one are quoted where they take another step, and nothing between two sizes with a refused
  one between them or of which one takes another step. On any other pair a refused size ends the
  side.
- Nor is anything quoted between the end of the pool's own part and the first size past it.
- Each poll that asks the doors asks up to 16 sizes in such gaps: of a wide gap its two ends and two
  sizes between them, of a narrow one two about its middle. The end of a side that borrows is one,
  as the door names no such size, and is asked first. So within a few polls a gap narrows to about
  1/128 of the size, or to at most three times the stretch the pool itself refuses there. On
  Ethereum and BNB Chain a poll asks the doors once a block, and again when a maker updates.

## What a listing that borrows asks of the node

- Each of its quotes runs the pool's lenders, so its calls go out in several HTTP requests at once.
  Where the node refuses one of them, that listing alone is left out of the poll, on Ethereum and
  BNB Chain after its calls were asked once more.
- On Base, Arbitrum One and Robinhood Chain most polls don't ask the doors. A poll's first request
  looks at what their quotes are made from: each listing's whole `doorView`, the front's
  implementation, the stops of the front, the pools and the router the lenders sit at, and every 250
  ms what each lender can lend and give back of a pledge. For a listing with one lender each way
  that's 15 calls in one `eth_call`, and every 250 ms 2 more in one of their own. Where none of it
  moved, that is the whole poll. Where any did, the same poll goes on to ask the doors. They are
  asked all the same 500 ms after the last poll that looked for new listings too, or half of
  `request_timeout` where that is less, and after 250 ms where a listing reads a price print or the
  node left out an answer.
- What no such look sees waits that long: a new listing, a limit or the price source of a listing,
  any other change to a pool's tokens, settings or lenders, a price or rate that the pool or a
  lender reads, a stock's halt, a print. Until then the book can show a size that the door refuses
  or the pool can't pay, and a swap of it reverts.
- A second of it, counted on this module's test node with 25 ms a request. In the busy one a maker
  posts every 200 ms. The listings that borrow have one lender each way. A longer `poll_interval`
  (`feed_config`, 50 ms by default on these chains) asks for less.

  | Listings | HTTP requests, quiet | busy | `eth_call`s and storage reads, quiet | busy |
  |---|---:|---:|---:|---:|
  | One that doesn't borrow | 22 | 27 | 39 | 80 |
  | One that borrows | 24 | 32 | 46 | 88 |
  | Three that borrow | 34 | 68 | 89 | 232 |

- What a lender can lend, or give back, counts as moved only where it falls under what the sizes
  quoted need of it, or moves there.
- The read of a lender is given 1,000,000 gas, in an `eth_call` of the lenders alone. 48 of them go
  into one, at 49M gas with the call's own part, under the 50M a node grants by default. A pool with
  more, 64 at the most, takes a second one. Where they take more than that, or the node refuses such
  a call, the lenders in it go unread and wait for the next poll that asks the doors. The stops are
  read all the same.
- Every poll that asks the doors asks each size's price anew, at its own block: the front's plan of
  the size (`quoteFrom` with `PLAN_ONLY`), which walks the maker's quote without the pool. What
  neighbouring sizes share it asks at a few of them: whether the pool pays all of that (the door's
  `quote`), a size's lender steps, and its quote at the later moments of the book's life.
  Those few are the ends of each run of sizes that the last poll saw paid in the same steps, and
  every size it saw in no run. Where two lenders of one pair lend, only the door's `quote` is asked
  at the few: the pool can refuse a size between two that it fills, so the plan and the lender steps
  are asked at every size and moment. Where an answer differs from what that rests on, or the door
  names another amount than the plan, the poll asks every size everything after them. Such a poll
  costs both, about 145M gas at one moment and 250M at two by the reckoning below, as it doesn't
  search.
- Every size is asked everything on a listing's first poll, on the one after a poll that had to ask
  every size after all without a search, and at the latest 10 s after the last poll that did. Such a
  poll first searches how far each side reaches. On the others the last poll's end stands for the
  search, and the sizes around it are asked. A side with no route is searched each time, unless its
  door reports the maker's whole depth.
- On every such poll every size is asked everything for a listing that reads a price print or trades
  a tokenized stock, for a pool with a safety hook, a Lista lender, a lender of an unknown kind or
  one that didn't answer, or no `swapSteps`, and where a side's route ends more than a quarter under
  the next size refused.
- A listing that doesn't borrow is asked the door's `quote` at each size at the poll's block, and at
  the later moments at the ends alone.
- What a poll that asks every size everything makes, by how many moments it asks each size at:

| Chain and price source | Moments | Requests, one listing | Requests, each further listing of the pool | Gas, one listing |
|---|---:|---:|---:|---:|
| BNB Chain | 1 | 21 | | 138M |
| BNB Chain, where its quotes carry to the block after | 2 | 32 | | 230M |
| Ethereum | 1 | 9 | | 140M |
| Base, Arbitrum One and Robinhood Chain, without a price print | 2 | 9 | 8 | 230M |
| The same with a price print | 2 | 13 | 12 | 230M |
| The same where the print's source holds a replaced price | 4 | 19 or 20 | 18 or 19 | 420M |
| That, where the print also lapses within the book's life and the front's clock steps a second | 5 | 22 | 21 | 510M |
| That, where the clock steps 200 ms | up to 9 | 35 | 34 | 890M |

- Only the 138M was measured, on a copy of BNB Chain, for a listing with two lenders at Venus: 42M
  to find how far each side reaches and 94M for its sizes at one moment. The rest is reckoned from
  it, for a source that holds a price for 400 ms, or for 2 s where the front's clock steps a second.
  Where the clock steps 200 ms, one that holds it for 2 s, or doesn't say how long, is asked at up
  to 17 moments, about 1.6 billion. With a price print it's about a tenth more. On Ethereum quotes
  that carry to the block after are asked at two moments too, about 230M. A side whose maker's depth
  goes past about 950,000 whole tokens is asked up to ten sizes more. The requests were counted on
  this module's test node.
- The other polls that ask the doors ask less. On the test node a listing with one lender each way
  made 148 calls in 4 requests in place of 585 in 9 with two moments (Base, Arbitrum One and
  Robinhood Chain). On BNB Chain it made about half the requests, or fewer where its quotes carry to
  the block after. By the same reckoning that is about 50M gas at one moment and 60M at two. With
  two lenders each way it made 334 calls in 6 requests, with two moments.
- Each further listing of a pool takes the same gas again. A poll that takes longer than
  `poll_interval` is followed by the next one at once.
- Beside others a listing is given half of `request_timeout`, a second by default, and all are asked
  side by side. No node's speed was measured. One that ran 300M gas a second, an assumption, would
  need 1.4 s of computing time for 420M, shared among the requests it runs at once.
- So several such listings need a node with that much computing time free at once, or a longer
  `request_timeout`. On Base, Arbitrum One and Robinhood Chain don't set more than about 6 s: a poll
  that ends more than 4 s after its block's second fails as a whole there, and no listing is quoted.
  A slower poll also quotes fewer sides, since a maker's quote has to outlive it by
  `landing_allowance` and 200 ms, 2.2 s by default. The builder refuses `request_timeout`,
  `max_snapshot_age` and `landing_allowance` that come to 30 s or more together.
- On BNB Chain a listing beside others is given 225 ms, in which up to four round trips have to fit:
  two on a poll that doesn't search, three on one that does, and one more where a poll asks every
  size after all. A longer `request_timeout` doesn't lengthen the 225 ms, but it does lengthen how
  long a book has to hold. Run the feed near its node.

## Contact

integrators@efficientdex.com, also where the protocol's API answers a feed with 429 for minutes on
end.
