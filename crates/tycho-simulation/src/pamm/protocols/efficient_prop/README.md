# Efficient Prop gas by size

For each direction, `swapSteps(tokenIn, tokenOut, 0)` supplies a step ceiling, the crossing
flag (bit 253) and the multiple-lender flag (bit 254). Each routed size must match that
direction's header. A missing or invalid header leaves direct custody available. Two
reverted probes select flat gas.

Loans and repayments count only live, unfenced lenders without bad debt. Each step must
name its lender by the original venue ID and kind. Two loans in one swap, from two lenders of
one pair, require bit 254 in that direction. Without it such a pool gives each loan from one of
the two, and each size is quoted at the lender its plan names.

## One lender step

| Operation | Morpho Blue | Venus | Lista | Aave V3 |
|---|---:|---:|---:|---:|
| Repay part of a loan | 470,000 | 1,240,000 | 685,000 | 630,000 |
| Repay in full and release collateral | 495,000 | 1,300,000 | 650,000 | 630,000 |
| Release collateral with no debt | 420,000 | 1,240,000 | 630,000 | 420,000 |
| Take a first loan | 535,000 | 1,680,000 | 755,000 | 670,000 |
| Add to a loan | 545,000 | 1,480,000 | 705,000 | 670,000 |

Any other eligible lender's step is charged 420,000. The charge ranks a route, and nothing in this
repository takes a gas limit from it. `gas_limit_addition` is stated apart, 3,500,000 or 4,500,000
whatever the lender (twice that through the fallback router), and is what a transaction's limit
needs for the swap.

Morpho Blue's figures stand under the least first fill measured of their kind on Ethereum. Venus's
are estimates from fewer fills on BNB Chain. Lista's come from swaps at a new BTCB pool on a copy
of BNB Chain and Aave V3's from swaps at the pool on Base's state, both without the front, plus
what the front adds. On Base's live pool the first loan at Morpho Blue cost about 528,000, 1% less
than its charge, and in simulations there a later first loan and a full repayment cost 13 to 15%
less.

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

## Two Morpho Blue steps

Read the operations in execution order.

| First step | Second step | Net gas |
|---|---|---:|
| Repay in full | Repay in part | 645,000 |
| Repay in full | Repay in full | 650,000 |
| Repay in full | Release collateral | 610,000 |
| Release collateral | Release collateral | 585,000 |
| First loan | First loan | 890,000 |
| Add to a loan | Add to a loan | 890,000 |
| First loan | Add to a loan | 915,000 |
| Add to a loan | First loan | 870,000 |
| Repay in full | First loan | 760,000 |
| Release collateral | First loan | 775,000 |
| Release collateral | Add to a loan | 785,000 |
| Repay in full | Add to a loan | 715,000 |

A full repayment followed by a first loan on Venus is charged 2,410,000. No other two steps were
measured together, among them a release followed by a repayment on Morpho Blue. They are charged the
larger of the two steps' own figures, which a swap that does both costs at least.

The gas limit addition is 3,500,000 for two Morpho Blue steps. A two-step combination involving
Venus or an unmeasured lender takes 4,500,000. The shared limit takes the larger of the two
directions' limits.
