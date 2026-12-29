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

A charge is the least gas a first fill of its kind in a fresh block, alone in its transaction, was
measured to cost, on that chain or, where it says so, on any, rounded down to 5,000. It counts the
whole transaction, net of its refund, less 44,000 for the transaction's base and what surrounds the
front's call. A fill whose lender's market or tokens were already touched, in its block or by hops
of its route, can cost less. The fill behind each figure, with its chain, its block or fork and its
pool, stands beside the constant in `steps.rs` and `state.rs`. A charge ranks a route. Nothing in
this repository takes a gas limit from it: see [The gas limit](#the-gas-limit).

| Paid from the pool's own tokens | Ethereum | Base | BNB Chain, Arbitrum, Robinhood |
|---|---:|---:|---:|
| By the direct lane, on a listing without a credit mode | 91,000 | 91,000 | 91,000 |
| By the direct lane, on a listing with one | 110,000 | 160,000 | 105,000 |
| By way of the pool's own swap | 255,000 | 210,000 | 210,000 |

| One lender step | Morpho Blue, Ethereum | Morpho Blue, other chains | Aave V3 | Lista | Venus |
|---|---:|---:|---:|---:|---:|
| Repay part of a loan | 470,000 | 420,000 | 725,000 | 710,000 | 1,315,000 |
| Repay in full and release collateral | 475,000 | 420,000 | 690,000 | 670,000 | 1,250,000 |
| Release collateral with no debt | 420,000 | 390,000 | 695,000 | 655,000 | 1,260,000 |
| Take a first loan | 540,000 | 455,000 | 755,000 | 780,000 | 1,700,000 |
| Add to a loan | 550,000 | 455,000 | 675,000 | 730,000 | 1,475,000 |

Aave V4's steps are charged as Aave V3's and those of a lender this module doesn't know as Morpho
Blue's: neither was measured, and each reads at least as much. A pool that doesn't answer
`swapSteps` doesn't say which step a size takes, so a size its lender pays is charged the least of
that lender's column, and the least of theirs where several are open for the pair.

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

Two steps without a figure, among them any two at lenders of different kinds, are charged the
dearer step's own figure and 115,000. Every pair measured costs more than that.

On top of these:

- Safety hooks of the pool: 150,000 for the first by the direct lane and 60,000 through the pool's
  swap, 20,000 for each further one, measured with one hook and with three on a fork of Ethereum.
  Hooks the pool didn't answer are charged nothing.
- The fallback router: 150,000 where a lender step pays the fill, since the router asks the door
  for its quote ahead of it. A fill that only reads the lender isn't charged the quote's own read,
  which wasn't measured. By simulation on Base it added 173,262 more to a first loan at
  Morpho Blue than `tycho-execution`'s estimator counts. A payback and the other lenders weren't
  measured through it.
- A tokenized stock's checks aren't charged. None was measured in a pool.

Where a swap's output at the upper edge of the pool's price band would pass the pool's own tokens,
the pool reads its lender and then pays from its own tokens. `swapSteps` says so for each size
(path 2), so the feed holds no width of the band. Such a swap is charged 780,000 at Venus, 410,000
at Aave V3 and 420,000 at Lista, and at any other lender like every swap from the pool's own tokens.
The pool doesn't name the lender it read, so a pair of several is charged the dearest of theirs.
Where a pair has two markets of one lender the pool can read both, which may cost more than one such
charge: no such pair was measured. Where the pool can use no lender on that side (`maxPoolSteps` 0)
it reads none, and is charged as if by its own swap alone. After a loan was paid back and new loans
were shut the pool can name path 2 with a lender it doesn't read, and the fill then costs less than
its charge.

Morpho Blue's figures come from Ethereum's state and from Base's, Aave V3's from Base's, Venus's and
Lista's from copies of BNB Chain. Nothing was measured on Robinhood Chain: a swap there is charged
the least of the other chains'. A live fill that borrowed used 572,200 in all in Base's block
76,335,538. In Ethereum's block 26,730,221 one used 561,368 in the front's own call,
before refunds, behind a flash loan at the same Morpho Blue and a trade of the same wstETH. On a
copy of block 26,726,603, before the pool's upgrade in block 26,736,166, the same loan's front call
used 602,759 alone, a transaction of 585,795 after refunds, and 557,359 behind calls that touched
those two and Lido's rate.

## The gas limit

`gas_limit_addition` is what one swap adds to a transaction's gas limit: what the dearest call
measured needed in hand, and a tenth more.

| What a swap of the pool can do | Limit |
|---|---:|
| One lender step at most, or two at Morpho Blue | 3,600,000 |
| Two lender steps, one of them at another lender | 5,050,000 |
| Each lender on a pair beside its cheapest to read | 90,000 at Morpho Blue, 380,000 at Aave V3, 1,370,000 at Venus, 850,000 at any other |
| Safety hooks | 330,000 for the first, 1,100,000 at a pool with a Venus lender, and 110,000 for each further one |
| A tokenized stock | 160,000 |

A book names the sum of what applies to its pool, the larger of its two sides'. Four hooks are
counted where the pool didn't answer how many it has. What hooks add at a Venus pool, what a stock's
checks add and what a lender beside the first three adds are reckoned, not measured. A listing with
a credit mode names twice its figure through the fallback router, whose quote runs the listing's
route once more.

## Between two sampled sizes

- Where both take the same number of lender steps, a size between them is quoted along the line
  between them and charged the lower of their two figures.
- Nothing is quoted where the number of steps changes, or where a size between them was left out as
  its number of steps or its charge changed within the book's life.
- Lista's market leaves no loan under about 15 dollars. A pool can refuse a payback that would leave
  less: of a small loan, where the collateral left over doesn't cover the 15 dollars, or of any loan
  while the pool is stopped.
- With two lenders that lend on one pair a pool can split a loan, refuse a larger one, and give one
  larger still from the second alone. Those last sizes can stay unquoted, where no size the feed
  asks falls among them.
- On a pair with a Lista lender or two such lenders the sizes past a refused one are quoted where
  they take another step, and nothing between two sizes with a refused one between them or of which
  one takes another step. On any other pair a refused size ends the side.
- Nor is anything quoted between the end of the pool's own part and the first size past it.
- Each poll that asks the doors asks every such gap at its two ends and at two sizes between them.
  So within a few of them it narrows to about 1/128 of the size, or to at most three times the
  stretch the pool itself refuses there. The end of a side that borrows is found the same way, as
  the door names no such size. On Ethereum and BNB Chain a poll asks the doors once a block, and
  again when a maker updates.

## Contact

integrators@efficientdex.com, also where the protocol's API answers a feed with 429 for minutes on
end.
