# Efficient Prop gas by size

For each direction, `swapSteps(tokenIn, tokenOut, 0)` supplies a step ceiling, the crossing
flag (bit 253) and the multiple-lender flag (bit 254). Each routed size must match that
direction's header. A missing or invalid header leaves direct custody available. Two
reverted probes select flat gas.

Loans and repayments count only live, unfenced lenders without bad debt. Each step must
name its lender by the original venue ID and kind. Two lenders offering loans on the same
credit pair require bit 254 in the direction using that pair.

## One lender step

| Operation | Morpho Blue | Venus |
|---|---:|---:|
| Repay part of a loan | 470,000 | 1,240,000 |
| Repay in full and release collateral | 495,000 | 1,300,000 |
| Release collateral with no debt | 420,000 | 1,240,000 |
| Take a first loan | 535,000 | 1,680,000 |
| Add to a loan | 545,000 | 1,480,000 |

Any other eligible lender's step is charged 420,000.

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

A release followed by a repayment, or a partial repayment followed by another step,
uses the upper charge of 2,410,000, as do a full repayment followed by a first loan on Venus
and every other eligible two-step combination. The gas limit addition is 3,500,000 for two Morpho
Blue steps. A two-step combination involving Venus or an unmeasured lender takes
4,000,000. The shared limit takes the larger of the two directions' limits.
