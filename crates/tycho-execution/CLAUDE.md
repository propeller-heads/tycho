# Tycho Execution

DeFi swap execution framework: Solidity smart contracts (TychoRouterV3) + Rust encoding library. Multi-protocol token
swaps with fee-taking, vault-based accounting, and 20+ DEX integrations.

**Docs**: https://docs.propellerheads.xyz/tycho
**License**: Fynd License 1.1 (Solidity and Rust). See [LICENSING.md](../../LICENSING.md).

## Solidity Architecture

```
TychoRouterV3 (entry point)
  inherits AccessControl           -- role-based admin (add executors, set fees)
  inherits Dispatcher              -- executor dispatch via delegatecall
    inherits TransferManager       -- input/output transfers, Permit2/ERC20/Vault funding
      inherits Vault (ERC6909)     -- multi-token vault, transient storage deltas
  inherits EIP712                  -- client fee signature verification

FeeCalculator (separate contract, called via staticcall -- read only)
```

### Swap Flow (end-to-end)

```
Entry (e.g. splitSwap)
  → input transfer (_transfer)
  → for each swap hop:
      balance snapshot (balanceOf before)
      → delegatecall executor.swap()
      balance snapshot (balanceOf after)
      → amountOut = diff (single source of truth)
      → if outputToRouter: forward to receiver via _transferOut
  → _takeFees (deduct client fee + router fees, credit vault balances)
  → _maybeAddClientContribution (cap slippage contribution)
  → _settleOutput (transfer/credit final amount to receiver or vault)
  → _finalizeBalances (verify all transient deltas settled)
```

### Core Contracts (`contracts/src/`)

| Contract                       | Purpose                                                                                                                                                                                                                                                        |
|--------------------------------|----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `TychoRouterV3.sol`              | Entry point. 3 swap strategies (single/sequential/split) x 3 funding modes (transferFrom/Permit2/vault) = 9 public methods. `_takeFees()` deducts fees, `_settleOutput()` transfers/credits final output to receiver or vault                                  |
| `Vault.sol`                    | ERC6909 multi-token vault (see subsection below)                                                                                                                                                                                                               |
| `Dispatcher.sol`               | Executor dispatch. Executors passed to the router constructor are active at deployment; ones added later with `setExecutors` wait 1 day. Balance-diff verification of swap outputs. Queries transfer data via staticcall, executes swaps via delegatecall                                                                                           |
| `TransferManager.sol`          | Caps transferFrom to the declared input amount. `_transferOut` for output transfers (handles FoT/rebasing tokens via balance-diff). 6 transfer scenarios depending on context                                                                                  |
| `FeeCalculator.sol`            | Dual fee system: router fee on output + router fee on client fee. Per-client custom rates. Upgradeable without redeploying router                                                                                                                              |
| `SubsidyPayer.sol`             | Holds the subsidy budget (ERC20 and native ETH) and pays one EIP-712-signed `Subsidy` per nonce (unordered bitmap). Only the router may call `pay`; `ROUTER_SETTER_ROLE` changes it with `setRouter` after a router redeploy. Any other failed check emits `SubsidySkipped` with a `SkipReason` and returns false. `boundTo` must be the router's caller or `tx.origin`. ETH goes out with a capped gas stipend |
| `fallback/TychoFallbackRouter.sol` | Abstract standalone contract (not an executor, never delegatecalled). Holds `tokenIn` for one leg, quotes a primary venue against the caller's chosen fallback protocol and runs whichever quotes more; a primary that wins the quote but fails still falls through. `fallback/PropAMMFallbackRouter.sol` is the pAMM primary. See "Protocol fallback" below. |
| `uniswap_x/UniswapXFiller.sol` | Filler contract for UniswapX V2DutchOrder Reactor. Wraps TychoRouterV3: receives an order via `reactorCallback`, approves TychoRouterV3 to pull input tokens, calls TychoRouterV3, then approves the reactor to pull output. Single-order only; AccessControl-gated. |

Interfaces (`contracts/interfaces/`): `IExecutor` (swap [void],
getTransferData [returns transferType, receiver, tokenIn, tokenOut, outputToRouter],
fundsExpectedAddress), `ICallback` (handleCallback, verifyCallback, getCallbackTransferData), `IFeeCalculator` (
calculateFee [takes FeeInput → FeeRecipient[]], mustOutputThroughRouter [takes clientFeeBps, client → bool],
getAllClientFees [takes start, count → (address[] clients, CustomFees[] fees)], getEffectiveRouterFees [takes
client, tokenIn, tokenOut → (routerFeeOnOutputBps, routerFeeOnClientFeeBps)]). Also
`IPropAMM` (the pAMM standard), `IUniversalRouter` and `ISubsidyPayer` (`pay`, the `Subsidy` struct, `SkipReason`).

### Vault (`Vault.sol`)

ERC6909 multi-token vault with dual storage:

**Transient storage** (tload/tstore, ~100 gas per op): Tracks per-token deltas (credits/debits) during a swap. Positive
delta when tokens arrive at the router, negative when they leave. `nonZeroDeltaCount` tracks unsettled deltas.

**Persistent storage** (ERC6909 balances): User token balances for deposits, withdrawals, and fee credits.

**Settlement** (`_finalizeBalances`): Called at the end of every swap. Validates:

- Non-vault swaps: all deltas must be zero (`nonZeroDeltaCount == 0`)
- Vault-funded swaps: at most one negative delta (the input token), which gets burned from the user's vault balance

**External methods**: `deposit(token, amount)` and `withdraw(token, amount)`. Supports native ETH via `address(0)`.

**Delta casts**: every `uint256` amount enters the deltas through `SafeCast.toInt256`, which reverts above
`type(int256).max`. A raw cast would turn an amount near 2^256 into a credit for a token the router never received.

**Vault pause**: `pauseVault` (`PAUSER_ROLE`) and `unpauseVault` (`UNPAUSER_ROLE`) on TychoRouterV3 block `deposit`
and the three `*UsingVault` entry points with `Vault__Paused`; `vaultPaused()` reads the flag. Other swaps and
withdrawals keep working, and so do vault credits and debits inside them (fees, outputs to the router, client
contributions). `pause()` still stops everything but `withdraw`.

**Fee accounting**: Fees credited directly to fee receivers' vault balances via `_creditVault()` -- persistent storage
writes (~22k gas each) but no ERC20 transfers.

**Why transient storage is kept** (even with balance-diff verification): The delta system is a cheap (~100 gas per op)
safety guardrail that catches routing logic bugs and exploits. Example: a malicious encoder inserts a third split
through a compromised protocol whose callback tells TransferManager to transfer PEPE instead of the expected token. The
router would lose PEPE, but transient storage detects the negative PEPE delta and reverts. It also prevents overpayment
in vault-funded split swaps where split percentages don't sum to 100%.

### Fee System (`FeeCalculator.sol`)

Three fee layers, deducted from swap output:

1. **Client fee** (EIP-712 signed): Passed per-swap via `ClientFeeParams` struct
   containing `clientFeeBps`, `clientFeeReceiver`, `maxClientContribution`, `deadline`, and `clientSignature`. The
   client signs a `ClientFee` typehash that covers both the fee params **and** the full swap
   intent (`amountIn`, `tokenIn`, `tokenOut`, `expectedAmountOut`, `minAmountOut`, `receiver`, `swap`); the router verifies the EIP-712
   signature on-chain before applying any fee. Binding the signature to swap data (including the encoded swap bytes)
   prevents cross-swap replay attacks. `_isValidClientSignature` accepts two signature kinds: a 65-byte ECDSA signature
   recovering to `clientFeeReceiver`, or — when that fails — an ERC-1271 signature of any length that the
   `clientFeeReceiver` contract validates itself (`isValidSignature`, staticcalled via OpenZeppelin's
   `SignatureChecker`). ECDSA runs first so an EOA carrying delegated code (EIP-7702) keeps signing with its own key.
   Contract signatures are revocable — one that verifies in a given block may stop verifying later.
   The `clientFeeReceiver` address doubles as the client
   identifier. `maxClientContribution` caps how much the client contributes from their vault balance to cover a
   shortfall below `minAmountOut`. Passing zero `ClientFeeParams` is allowed (no fee, no client tracking).
2. **Router fee on output** (stored): `_routerFeeOnOutputBps` -- Tycho's cut of the swap output amount.
3. **Router fee on client fee** (stored): `_routerFeeOnClientFeeBps` -- Tycho's cut of the client fee (deducted from the
   client's portion, not from the user).

**Fee receiver**: `FeeCalculator(routerFeeSetter, routerFeeReceiver)` takes the receiver as a constructor argument
and emits `RouterFeeReceiverUpdated(address(0), routerFeeReceiver)` at deployment; `setRouterFeeReceiver` changes it
later. It is explicit rather than defaulted to `msg.sender` because deployment goes through the CREATE2 factory
(`0x4e59b448…`), which can never call `withdraw` on the router — fees credited to it are lost.

**Per-client overrides**: Both router fees can be overridden per client address via `_customRouterFees`
mapping (`CustomFees` struct, single storage slot). If set, the custom rate replaces the default for that client. Can be
removed to revert to defaults. `getEffectiveRouterFees(client, tokenIn, tokenOut)` returns the pair of rates `calculateFee`
applies to a client and token pair, pair fee included, so integrators can model the user's net output without reading every override.

**Token pair fees** (`_tokenPairFees`, set via `setTokenPairFee`, removed via `removeTokenPairFee`, read via
`getTokenPairFee`): a router fee on output for swaps between two tokens, in both directions. A set pair fee replaces
the default router fee on output, so it can raise or lower it, and zero removes it for the pair. For a client with a
custom fee on output, the lower of the custom fee and the pair fee applies. The router does not pass the swap tokens
to `mustOutputThroughRouter`, so it returns true while any pair fee is set (`_tokenPairFeeCount > 0`).

**Client resolution** (`_resolveClient`): When `client == address(0)` (no EIP-712 signature supplied),
`calculateFee`, `mustOutputThroughRouter` and `getEffectiveRouterFees` fall back to `tx.origin` for the custom fee
lookup. This lets unsigned calls still benefit from a custom rate when the originating EOA is a registered client.

**Fee scale**: Fees use 8-decimal-BPS units (1 unit = 0.0001 BPS; 100% = 100 000 000). Two public constants are
queryable via RPC:
- `MAX_BPS = 100_000_000` — 100% expressed in fee units
- `MAX_BPS_SQUARED = 10_000_000_000_000_000` — `MAX_BPS²`; the combined denominator when both fees use the
  sub-BPS scale

**Positive slippage** (`_routerPositiveSlippageBps`, 100% from the constructor — which emits
`RouterPositiveSlippageBpsUpdated(0, MAX_BPS)` — and changed afterwards via `setRouterPositiveSlippageBps`): the
router captures that part of the surplus (`actualAmountOut - expectedAmountOut`) before fees, and the remaining fees
compute on the output minus the captured amount. The rest of the surplus stays in the swap output. A router positive slippage bps above
zero forces `mustOutputThroughRouter` to return true, since slippage direction is unknown before the swap. Per-client
router positive slippage bps (`setCustomRouterPositiveSlippageBps`, `removeCustomRouterPositiveSlippageBps`,
`_customRouterPositiveSlippageBps` mapping) replace the global router positive slippage bps for a resolved client. There is no switch
that stops capture for every client: a global router positive slippage bps of zero leaves each custom router positive slippage bps in effect. A capture
bps of zero leaves the surplus in the swap output, fees compute on `actualAmountOut`, and a client with no fees skips
the forced router hop.
Per-client shares (`setClientPositiveSlippageShare`, `_clientPositiveSlippageShareBps` mapping, fee units) give the
resolved client part of the captured surplus, credited with its client fee; the router keeps the rest, rounded in its
favour. The default share of zero leaves the full surplus to the router.
Per-client caps (`setPositiveSlippageCap`, `_positiveSlippageCaps` mapping of `{isSet, capBps}`, fee units of
`actualAmountOut`) limit the captured surplus of the resolved client's swaps, after the router positive slippage bps,
to `actualAmountOut * capBps / MAX_BPS`. The surplus above the cap stays in the swap output and fees compute on it. A client without a cap is uncapped, and
`getPositiveSlippageCap` reports `MAX_BPS` for it; setting `MAX_BPS` uncaps a client again.

**Deduction order**: client fee calculated first, then router's cut of client fee subtracted from it, then router fee on
output. `amountOut = amountIn - clientPortion - totalRouterFee`.

**Accounting**: FeeCalculator only computes amounts (called via staticcall). Actual distribution happens in
TychoRouterV3's `_takeFees()`, which credits fee receivers' vault balances via `_creditVault()`. `_settleOutput()` then
handles the remaining output (transfer to receiver or vault credit).

### Executors (`contracts/src/executors/`)

Each executor implements `IExecutor` (`swap` [void], `getTransferData`, `fundsExpectedAddress`). Transfer types,
receivers, and `outputToRouter` are hardcoded per-executor -- not encodable in calldata. Executors are intentionally
simple: they just call the protocol. All balance tracking, output verification, and transfer logic lives in the
Dispatcher/TransferManager.

Supported: UniswapV2, UniswapV3, UniswapV4, PancakeswapInfinity, BalancerV2, BalancerV3, Curve, Ekubo, EkuboV3,
Slipstreams, MaverickV2, AerodromeV1, LiquidityParty, BopAMM, FermiSwap, LunarBase, BaiBai, ElFomoFi, Hanji,
RingSwapV2, Sky, Bebop (RFQ), Hashflow (RFQ), Liquorice (RFQ), Euclid (RFQ), Metric (RFQ), Kipseli (pAMM, signed
quotes), FluidV1, Rocketpool, ERC4626, Etherfi, NativeWrap (ETH↔WETH and other native wrappers), PropAMM (a single
generic executor shared by all pAMMs implementing the standard `IPropAMM` interface; the pAMM address travels in the
swap data), Fallback (runs one leg through `TychoFallbackRouter` -- see "Protocol fallback"), and TychoSubsidizing
(runs one hop through an inner executor and pays a signed subsidy -- see "Subsidies").

Hanji's orderbook fills whole shares and pulls only what it fills, and `HanjiExecutor` runs by delegatecall, so the
input it does not spend stays at TychoRouter and is lost to the user: less than one share of a sell's input, and less
than two shares' cost at the fill's average price of a buy's (`_MAX_UNSPENT_SHARES`). A fill short of that reverts
`HanjiExecutor__PartialFill`.

### Protocol fallback (`fallback/TychoFallbackRouter.sol`, `fallback/*FallbackRouter.sol`, `executors/*FallbackExecutor.sol`)

An executor cannot fall back on its own. The Dispatcher performs a leg's input transfer *before* it delegatecalls
`swap()`, and `getTransferData()` fixes the transfer type per executor. A pAMM leg therefore has its tokens sitting at
the pAMM by the time the pAMM reverts, and a Uniswap V3 retry -- which pays inside `uniswapV3SwapCallback` -- can no
longer be funded.

`TychoFallbackRouter` owns the tokens for the leg instead:

```
TychoRouterV3 --TransferType.Transfer--> TychoFallbackRouter --> pAMM     (reverts, rolled back)
                                                             --> fallback (fills, pays receiver)
```

`TychoFallbackRouter` is abstract. It holds the fallback protocols, their callbacks and the internal `_swap`, which
runs the quote-then-fallback sequence below. A concrete router names the primary venue: it implements
`_quotePrimary` (zero means the primary cannot fill) and `_swapPrimary` (pays the primary and delivers to the
receiver), and exposes an external `swap` that calls `_swap(swap_, primary, primaryData, fallbackSwap)`.
Each concrete router has its own executor, and each executor holds one router address:

| Router | Executor | Primary quote | Executor swap data |
|---|---|---|---|
| `PropAMMFallbackRouter` | `PropAMMFallbackExecutor` | `IPropAMM.quote` | `[tokenIn: 20][tokenOut: 20][pamm: 20][fallback]` |
| `MetricFallbackRouter` | `MetricFallbackExecutor` | Simulated swap through `simulatePrimary` | `[tokenIn: 20][tokenOut: 20][pool: 20][zeroForOne: 1][fallback]` |
| `BebopFallbackRouter` | `BebopFallbackExecutor` | none: runs first | `[tokenIn: 20][tokenOut: 20][target: 20][bebopDataLength: 4][bebopData][fallback]` |
| `HashflowFallbackRouter` | `HashflowFallbackExecutor` | none: runs first | `[tokenIn: 20][tokenOut: 20][quote: 345][fallback]` |
| `NativeFallbackRouter` | `NativeFallbackExecutor` | none: runs first | `[tokenIn: 20][tokenOut: 20][nativeDataLength: 4][nativeData][fallback]` |
| `LiquoriceFallbackRouter` | `LiquoriceFallbackExecutor` | none: runs first | `[tokenIn: 20][tokenOut: 20][calldataLength: 4][settlement calldata][fallback]` |
| `BaibaiFallbackRouter` | `BaibaiFallbackExecutor` | `quoteFor` with the router as taker | `[tokenIn: 20][tokenOut: 20][fallback]` |
| `HanjiFallbackRouter` | `HanjiFallbackExecutor` | none: runs first | `[tokenIn: 20][tokenOut: 20][orderbook: 20][fallback]` |
| `ElfomofiFallbackRouter` | `ElfomofiFallbackExecutor` | ElFomoFi router's `getAmountOut` | `[tokenIn: 20][tokenOut: 20][fallback]` |

A router whose `_runsPrimaryFirst()` is true runs the primary first, quotes neither side, and runs the fallback only
when the primary fails: the signed-quote routers, whose price is signed off-chain, and `HanjiFallbackRouter`, whose
primary has no quote a contract caller can trust.

`MetricFallbackRouter` quotes the pool by simulation: `simulatePrimary` runs the pool's swap and reverts with the
amount the receiver got. A pool revert (a stale oracle, say) quotes zero. Metric's quoters do not fit: the v1
`MetricOmmSwapQuoter` reverts inside a transaction, because the v1 oracle returns a price only to a pool in a swap or
to an `eth_call` from `address(0)`. The previous-version quoter still quotes the v1 pools, but Metric lists it as
retired. The router pays the pool's `metricOmmSwapCallback` through the
catch-all `fallback`, which sends the full `amountIn` to the pool the swap called, as the Dispatcher does for
`MetricExecutor`.

`BebopFallbackRouter` runs a signed Bebop order. `bebopData` is `[partialFillOffset: 1][originalFilledTakerAmount: 32]
[calldata]`, the same fields `BebopExecutor` takes. The order MUST name the fallback router as taker and receiver.
`swap` checks the target and selector against the immutable `bebopSettlement` and `bebopRouter` before anything runs.
The router approves the target for the fill amount, calls it, revokes the approval, and forwards the output to the
receiver. The order fills at most `originalFilledTakerAmount`; the rest of `amountIn` goes back to the caller, as
`BebopExecutor` leaves it in the TychoRouter.

`HashflowFallbackRouter` runs a signed Hashflow RFQ-T quote through the immutable `hashflowRouter`. The quote is the
345 bytes `HashflowExecutor` takes, and it MUST name the fallback router as trader. The router fills at most the quote's
`baseTokenAmount`, approves the Hashflow router for the fill, calls `tradeRFQT`, revokes the approval, and forwards the
output to the receiver. The rest of `amountIn` goes back to the caller, as for Bebop. The quote's pool is the primary
in `FallbackSwap`.

`NativeFallbackRouter` runs a signed Native RFQ-T quote. `nativeData` is `[signedAmountIn: 32][tradeRFQT calldata]`, the
same fields `NativeExecutor` takes after its target. The quote MUST name the fallback router as recipient. The router
calls its immutable `nativeRouterV6`. `swap` checks the `tradeRFQT` selector, non-zero amounts and zero
`actualSellerAmount`/`actualMinOutputAmount` before anything runs. The router trades all of `amountIn`: when `amountIn`
differs from the signed amount, the router writes `amountIn` as `actualSellerAmount`, and Native scales the signed
minimum output to `amountIn`. Native reverts an input too far from the signed amount, and the fallback then fills the
leg. The router approves the Native router for `amountIn`, calls it, revokes the approval and forwards the output. Any
input Native did not pull goes back to the caller.

`LiquoriceFallbackRouter` runs a signed Liquorice quote through the immutable `liquoriceSettlement`. It takes the
settlement calldata alone: Liquorice quotes do not partially fill, so the router carries none of `LiquoriceExecutor`'s
partial-fill fields. The quote MUST name the fallback router as trader and receiver, and Liquorice MUST allow the router
as a solver. `swap` checks the `settle`/`settleSingle` selector before anything runs. The router approves the
`liquoriceBalanceManager` for `amountIn`, calls the settlement, revokes the approval and forwards the output. The
settlement pulls the signed amount, so the rest of `amountIn` goes back to the caller, as for Bebop. An `amountIn` below
the signed amount makes the pull revert, and the fallback fills the whole leg.

`BaibaiFallbackRouter` runs one BaiBai entrypoint, an immutable together with the `quoteToken` it reads from it at
construction. Every BaiBai pair trades a base token against that quote token, so the swap's tokens name the pair and
the swap data carries no primary. The quote is a low-level `staticcall` to `quoteFor(base, tokenIn, amountIn, router)`:
BaiBai charges each taker its own fee, and the router is the taker, so BaiBai must set the router's fee (whitelist it)
for its quotes to match the direct executor's. A revert, fewer than two words returned, or tokens that are not a base
and the quote token quote zero. The router approves the entrypoint for `amountIn`, calls `swapExactAmountIn` with a
zero minimum and the receiver as recipient, and revokes the approval. Input the entrypoint does not pull goes back
to the caller, as for Bebop.

`HanjiFallbackRouter` runs one Hanji proxy orderbook, the caller-chosen address in the swap data, first and unquoted.
Hanji's quoter helper reads only the book whitelisted callers get, a simulated fill costs as much as the fill, and the
book's usual failure is going empty a few seconds after its keepers stop pushing prices, which running it first
catches. The swap is in ERC20s: where a market trades native ETH, the swap names the router's immutable `weth`, and the
router unwraps an input before the fill and wraps a native output (and a buy's native refund) after it. `swap` reads
the orderbook's `getConfig` and requires the swap's pair, with `weth` on the native side. The fill checks are
`HanjiExecutor`'s: a sell must fill every share, and a buy must leave unspent less than the cost of two more shares; a
fill that fails them reverts inside `executePrimary`, so the fallback gets the whole input. The router approves an ERC20
input for the whole units the orderbook takes and revokes it, forwards the output to the receiver, and returns input
the orderbook did not take to the caller, as for Bebop. Hanji fills a contract off its whitelist against a wider
book, so Hanji should whitelist the router.

`ElfomofiFallbackRouter` runs ElFomoFi's router, an immutable. The swap's tokens name the pair, so the swap data
carries no primary. The quote is a low-level `staticcall` to the router's `getAmountOut`, which prices the swap as
`swapWithContractBalance` fills it, for any caller and to the wei on a Base fork. A stale book quotes zero, and an
input past the book's end quotes the book's last output, so the fallback wins whenever it pays more. A revert, or
fewer than 32 bytes returned, quotes zero. The router transfers `amountIn` to ElFomoFi's router and calls
`swapWithContractBalance` with a one-unit minimum (`ELFOMOFI_MIN_AMOUNT_OUT`, shared with `ElfomofiExecutor`) and the
partner id (`ELFOMOFI_PARTNER_ID`, which covers every Tycho caller). The venue swaps its whole balance of the input, so
nothing is returned to the caller. The quote warms the venue's pricing state for the fill, so it adds about half an
ElFomoFi swap's gas (`ELFOMOFI_QUOTE_GAS_PERCENT`) on top of `FALLBACK_ROUTER_OVERHEAD_GAS` and the fallback quote.

The sections below describe `PropAMMFallbackRouter`; "pAMM" is the primary there.

A natively indexed `IPropAMM` venue uses the same pAMM lane: tycho-simulation publishes its
components as `fallback:{protocol}` (`via_fallback_router`), the family `fallback` entry resolves
the executor, and the encoder reads the component's `pamm_address`.

`FallbackExecutor` is the abstract executor for a fallback router: it declares `TransferType.Transfer` with the
fallback router as receiver and `outputToRouter = false`. `PropAMMFallbackExecutor` decodes the pAMM swap data and
calls `PropAMMFallbackRouter.swap()`.

**One pAMM and one caller-chosen fallback.** `swap` quotes both first and runs the fallback directly when it quotes
more `tokenOut` than the pAMM. Otherwise the pAMM runs inside `executePrimary`, an external self-call wrapped in
try/catch, so its transfer reverts with it and the fallback starts from the same balance. The fallback then runs in
the outer frame: it gets no try/catch, so its revert is the swap's revert and there is no third attempt. The contract
never picks a protocol itself -- the encoder decides which fallback to use and supplies its pool address.

**Quotes.** The pAMM quote is `IPropAMM.quote`. The fallback quote depends on the protocol: Uniswap V2 is computed
from the pair's reserves, Uniswap V3 asks the static quoter (Eden Network's `view` reimplementation of the tick walk,
`uniswapV3StaticQuoter` immutable, `IUniswapV3StaticQuoter`), Curve asks `get_dy`, Fluid asks the dex to price a
swap paid to `0xdEaD`, which reverts `FluidDexSwapResult(amountOut)` before moving any token, Aerodrome V1 asks the
pool's `getAmountOut`. Uniswap V4 has no quote function, so `simulateFallback` runs the real swap and reverts
`TychoFallbackRouter__SimulatedAmountOut` with the receiver's balance diff, rolling it back; Uniswap V3 on a chain
without a static quoter is simulated the same way, at the cost of a real swap's gas per quote, so deploying Eden's
quoter there is the cheaper option. The pAMM quote is a low-level call whose return data counts only when it
is at least 32 bytes; the fallback quote runs in the self-only external `quoteFallback` under try/catch. A fallback
quote that reverts, returns nothing decodable or gets malformed protocol data counts as zero, and equal quotes keep
the pAMM. A pAMM that quotes zero skips the fallback quote and its own swap, so the fallback runs straight away. The
fallback quote costs gas on every other leg, including the ones the pAMM fills; `fallback_quote_gas` in
`gas_estimator.rs` gives the measured cost and the budget per protocol.

`FallbackSwap(primary, tokenIn, tokenOut, amountIn, protocol, reason)` is emitted when the fallback runs. `reason` is
`FallbackQuotedHigher` (the fallback quote beat the pAMM quote, a pAMM that cannot quote included) or
`PrimaryFailed` (the pAMM won the quote, then reverted or delivered nothing). A filled leg without the event was
served by the pAMM, so counting the event against filled legs gives the pAMM fill rate. The pAMM's revert reason is
not carried: reading caller-controlled returndata of any size costs gas.

A pAMM that reports success but delivers nothing reverts `TychoFallbackRouter__NoOutput`, so a silent fill still falls
through to the fallback. The fallback slot measures nothing: the Dispatcher's balance-diff at the receiver is the
single source of truth there, and a fallback that pays nothing fails the route-level `minAmountOut`.

**The fallback can never be a pAMM.** A pAMM is the thing the pAMM slot exists to retry, so retrying it with another
one defeats the purpose. This needs no runtime check: pAMM is not one of the enumerated fallback protocols.

Swap encoding -- `PropAMMFallbackExecutor` swap data is `[tokenIn: 20][tokenOut: 20][pamm: 20][fallback]`. The pAMM is a
bare address, so no length prefix is needed to find where the fallback starts. The fallback is
`[protocol: uint8][protocol data]`:

| Protocol byte | Protocol | Protocol data |
|---|---|---|
| 0 | Uniswap V2 | `[pair: 20][feeBps: 1]`, `feeBps <= 30` |
| 1 | Uniswap V3 | `[pool: 20]` |
| 2 | Uniswap V4 | `[fee: 3][tickSpacing: 3][hook: 20][hookData: rest]` |
| 3 | Curve | `[pool: 20][poolType: 1][i: 1][j: 1]` |
| 4 | Fluid V1 | `[dex: 20][zero2one: 1]` |
| 5 | Aerodrome V1 | `[pool: 20]` |
| 6 | Slipstreams | `[pool: 20]` |

`feeBps` above 30 reverts `TychoFallbackRouter__InvalidUniswapV2Fee`. The fee is per-call here so that one
protocol byte serves fee-divergent V2 forks; `UniswapV2Executor` takes the same number as a deploy-time immutable and needs one
deployment per fork.

The protocol data always occupies the tail of the swap data, so any protocol can be variable-length. Uniswap V4 is the only
one that is today.

Aerodrome V1 is Solidly-style: the pool prices the trade itself through `getAmountOut`, fee and stable curve included,
so it cannot share byte 0's constant-fee V2 formula and has its own byte.

Slipstreams swaps like Uniswap V3 but always quotes by simulation. Eden's static quoter decodes `slot0()` as Uniswap
V3's seven words, and Aerodrome Slipstreams, Velodrome Slipstreams and AERO CL pools return six, so byte 1 cannot quote
them on a chain with a static quoter. `SLIPSTREAMS_FALLBACK_FORKS` maps those three forks to byte 6. Ethereum, Base,
Arbitrum, Robinhood and Elysium list it.

Byte 1 (Uniswap V3) serves every V3-style fork, not just canonical Uniswap V3. A V3 pool pulls its input through a
callback whose name it picks itself, and forks rename it (`pancakeV3SwapCallback`, `algebraSwapCallback`). The router
answers all of them through a catch-all `fallback` -- the same selector-agnostic trick `TychoRouterV3.fallback` uses --
guarded by the transient callback context so only the pool the swap called can be paid. So the solver may map any V3
fork to byte 1.

Swap direction for Uniswap V2/V3/V4 and Aerodrome V1 comes from the sort order of `tokenIn` and `tokenOut`, so it is not encoded. Fluid's
`zero2one` is the dex's own token order, which is not the address sort order, so it is. A `zero2one` that contradicts
the leg reverts either `TychoFallbackRouter__CallbackTokenMismatch`, when the dex asks `dexCallback` for the other
token, or `FluidDexError`, when the dex prices `amountIn` against the other side's reserves first.

Constraints:

- **Native ETH is not supported.** Routes use the wrapped token; `TychoRouterEncoder` already inserts the WETH wrap and
  unwrap legs around a swap that needs them.
- **Fee-on-transfer and rebasing tokens are not supported.** This contract transfers to the protocol itself, and that
  hop is outside the Dispatcher's balance-diff, so each protocol is told more than it receives.
- **Every protocol gets `minAmountOut = 0`.** A binding per-protocol value would revert the routes the fallback exists
  to rescue. The TychoRouter's route-level `minAmountOut` is the price check, so the caller must set it low enough for
  the fallback to clear.
- **Uniswap V4 routes are single-pool.** A route names one pool, never a path.
- **One build serves every chain.** Only Uniswap V4, Fluid V1 and the Uniswap V3 quote call a per-chain singleton
  (the PoolManager, the liquidity layer, the static quoter); all three are constructor immutables and any may be
  `address(0)`. A zero PoolManager or liquidity layer makes that protocol byte revert
  `TychoFallbackRouter__ProtocolUnavailable` (checked in `_decodeFallback`, so it quotes as zero and reverts by name
  on execution); a zero quoter quotes Uniswap V3 by simulation. Every other protocol is addressed per swap, so no chain
  needs a variant of the contract -- a protocol a chain needs is a new byte in the shared enum.
- `scripts/deploy-fallback-router.js` deploys the router `FALLBACK_ROUTER` names (`propamm`, the default, `metric`,
  `bebop`, `hashflow`, `native`, `liquorice`, `baibai`, `hanji` or `elfomofi`) through the CREATE2 factory, reading `poolManager` and
  `fluidLiquidity` from the chain's `uniswap_v4` and `fluid_v1` entries in `config/executor_deployments.json` and the static quoter from the script's own
  `STATIC_QUOTERS` map (Eden Network's deployments), zeroing whichever is missing. Bebop adds the `rfq:bebop` settlement and router; Hashflow adds
  the `rfq:hashflow` router; Native adds the `rfq:native` router; Liquorice adds the `rfq:liquorice` settlement
  and balance manager; BaiBai adds the `pamm:baibai` entrypoint; Hanji adds the `native_wrapper` wrapped native token;
  ElFomoFi adds the `pamm:elfomofi` router.
- The executor then goes through `deploy-executors.js` like any executor: add an entry with the printed router address
  to `executor_deployments.json` and list it under the chain (`fallback` for `PropAMMFallbackExecutor`,
  `fallback:rfq:metric` for `MetricFallbackExecutor`, `fallback:rfq:bebop` for `BebopFallbackExecutor`,
  `fallback:rfq:hashflow` for `HashflowFallbackExecutor`, `fallback:rfq:native` for `NativeFallbackExecutor`,
  `fallback:rfq:liquorice` for `LiquoriceFallbackExecutor`, `fallback:pamm:baibai` for `BaibaiFallbackExecutor`,
  `fallback:pamm:hanji` for `HanjiFallbackExecutor`, `fallback:pamm:elfomofi` for `ElfomofiFallbackExecutor`). An entry holds the zero address until its router is
  deployed; the executor constructor rejects it. A Bebop, Hashflow, Native or Liquorice router also needs its
  address as `fallback_router` under its protocol in `protocol_specific_addresses.json`; the Native entry also needs
  `router_v6`, and the Liquorice entry `settlement_address` and `balance_manager_address`. Liquorice must allow a
  deployed `LiquoriceFallbackRouter` as a solver before it can settle.
- The pAMM router and executor are deployed on Ethereum (router `0x614c3e943dD8D3B907F99506d1c28a63117d4D11`,
  executor `0x71990c2e2124e6A50283A2F906B3D2E7B9141804`) and Base (router
  `0x096905c28C2FE0C78A120dC0B1dE723E678A324C`, executor `0xf4F3Bea9B64A9AC846a95607354B4911255db129`).
- The contract holds no funds between transactions. A balance that does end up here (Curve rounding dust, a mistaken
  transfer) is claimable by anyone through the permissionless `swap` and is considered lost. A Curve exchange leaves its
  approval in place; the same reasoning covers it, since there is nothing here to take.

### Subsidies (`executors/TychoSubsidizingExecutor.sol`)

`TychoSubsidizingExecutor` wraps one hop: it runs the hop through an inner executor named in its swap data, then calls
`ISubsidyPayer.pay` to pay a signed subsidy in the hop's output token.

Swap data: `[boundTo: 20][amount: 32][minAmountIn: 32][nonce: 32][deadline: 6][signature: 65][innerExecutor: 20]
[innerData]`. The subsidy's `innerSwapHash` is `keccak256` over `innerExecutor ‖ innerData`, so the signature covers the
pool and the hop. Data shorter than 207 bytes reverts `TychoSubsidizingExecutor__InvalidDataLength`.

- The inner executor must be approved on the router with its timelock passed, and may not be the wrapper itself;
  otherwise `TychoSubsidizingExecutor__UnapprovedInnerExecutor`. `getTransferData` and `fundsExpectedAddress` forward to
  it and map the wrapper's own address back to the router, so every transfer type and sequential hops work unchanged.
- Before the inner swap, the wrapper writes the inner executor into `CURRENTLY_SWAPPING_EXECUTOR_SLOT`, so the
  router's fallback sends pool callbacks straight to it. It clears the slot before calling the payer, so a contract
  the payer sends funds to cannot reach the inner executor through the fallback.
- The payer pays into the Dispatcher's `measureAt` (`outputToRouter ? router : receiver`), inside `swap()`, so the
  Dispatcher counts the subsidy as hop output. Fees, slippage capture, `minAmountOut`, vault credits and later hops
  then see it like any other output. The quote's `expectedAmountOut` has to include the subsidy, or positive slippage
  capture takes it.
- `pay` runs in `try/catch`. A payer revert emits `SubsidyPayerReverted(nonce, reason)` from the router, with `nonce`
  indexed like in the payer's events, and the swap fills without the subsidy. A payer that returns malformed data would
  still revert; the constructor rejects a payer address with no code.
- The payer, a separate contract, holds the budget, the signer and the nonces. The wrapper writes no storage and moves
  no tokens. Tokens already held by the router would not raise the balance at `measureAt`, so a payment from them
  would not count as output.

Encoding (`src/encoding/evm/subsidy.rs`): `Solution::with_subsidy(SubsidyTerms)` makes the strategy encoders wrap one
swap group in the subsidizing executor. Any group but a wrap/unwrap can carry the subsidy; on a group that does not
pay `token_out` the later swaps convert it. Encoding does not check that `min_amount_out` excludes the subsidy; the
caller keeps it there. `EncodedSolution::write_subsidy_signature` documents the signing order.

- The encoder does not sign. It writes a 65-byte zero signature, which the payer skips as `InvalidSignature`.
- The executor address is the `subsidy` entry of `config/executor_addresses.json`; the payer is `payer_address` under
  `subsidy` in `config/protocol_specific_addresses.json`. No chain lists them until they are deployed.
  `SwapEncoderRegistry::register_subsidy_contracts` sets both, for tests and forks.
- `tests/subsidy_integration_tests.rs` signs with a test key and writes `<name>` and `<name>_unsigned` calldata;
  `contracts/test/protocols/TychoSubsidizingEncoder.t.sol` deploys the payer and the executor at the addresses the
  Rust tests name and checks the exact output of both.

### Executor Flow, Callbacks & Output Verification

**Balance-diff verification**: The Dispatcher independently verifies every swap output. It
measures `balanceOf(measureAt, tokenOut)` before and after every `swap()` delegatecall. The measured diff becomes the
single source of truth for fees, delta accounting, and sequential chaining. This eliminates trust in protocol-reported
amounts and handles fee-on-transfer/rebasing tokens for every executor the Dispatcher pays directly. `FallbackExecutor`
is the exception: `TychoFallbackRouter` transfers to the protocol itself, outside this measurement.

**Two output categories** (via `outputToRouter` flag from `getTransferData()`):

| Category                   | Executors                                                                                                                                       | `outputToRouter` | Behavior                                                                                         |
|----------------------------|-------------------------------------------------------------------------------------------------------------------------------------------------|------------------|--------------------------------------------------------------------------------------------------|
| **Direct-to-receiver**     | UniswapV2, UniswapV3, UniswapV4, PancakeswapInfinity, BalancerV2, BalancerV3, Ekubo, EkuboV3, Slipstreams, MaverickV2, AerodromeV1, LiquidityParty, ERC4626, FluidV1, BopAMM, FermiSwap, LunarBase, BaiBai, ElFomoFi, RingSwapV2, Sky, Metric, Fallback | `false`          | Dispatcher measures balance at receiver                                                          |
| **Output-lands-at-router** | Curve, NativeWrap, Rocketpool, Etherfi, Bebop, Hashflow, Liquorice, Euclid, Hanji, Kipseli                                                      | `true`           | Dispatcher measures at `address(this)`, then forwards via `_transferOut()` if receiver != router |

**Two input categories**:

**Direct-transfer** (UniswapV2, BalancerV2, Curve): Dispatcher staticcalls `getTransferData()` to get
the `TransferType`, receiver, tokenIn, tokenOut, and outputToRouter. Performs the transfer, then delegatecalls `swap()`.

**Callback-based** (UniswapV3, UniswapV4, PancakeswapInfinity, BalancerV3, Ekubo, EkuboV3, Slipstreams, FluidV1, Metric): Also implement `ICallback`. Flow:

1. `getTransferData()` returns `None` (no pre-swap transfer)
2. `swap()` calls the protocol pool
3. Pool calls back to TychoRouterV3's `fallback()`
4. `fallback()` routes to `_callHandleCallbackOnExecutor()` in Dispatcher
5. Dispatcher calls `getCallbackTransferData(data, tokenIn, caller)` on the executor (a plain `view` call, not a
   delegatecall) -- returns only `(transferType, receiver)`. `tokenIn` and the amount come from the Dispatcher's own
   transient storage, so a protocol cannot inject a different token; `caller` is the `fallback()` `msg.sender`.
   **The pool's callback arguments (e.g. Uniswap V3's `amount0Delta`/`amount1Delta`) are ignored.**
6. Dispatcher performs the transfer
7. Dispatcher delegatecalls `handleCallback()` to complete the interaction

`_currentSwappingExecutor` is stored in transient storage so `fallback()` knows which executor to route to. Cleared
after the callback to prevent re-entrancy.

Transfer types returned by executors:

```
enum TransferType {
    Transfer,                 // Router sends its balance to the pool
    TransferNativeInExecutor, // ETH sent as msg.value in executor (Fluid, Rocketpool, Curve, etc.)
    ProtocolWillDebit,        // Protocol pulls from router via approval
    None                      // Callback handles it, or tokens already in place
}
```

### Transfer and Receiver Resolution

**Transfer resolution** (`_callSwapOnExecutor`): Before every swap, the Dispatcher **staticcalls** `getTransferData()`
on the current executor. Returns a hardcoded `TransferType`, receiver address, `tokenIn`, `tokenOut`,
and `outputToRouter`. `_transfer()` handles 6 scenarios based on (TransferType, isFirstSwap, isSplitSwap, isCallback).

**Output settlement** (in TychoRouterV3): After all swaps complete, `_takeFees()` deducts fees and credits fee receivers'
vault balances. Then `_settleOutput()` updates delta accounting and either credits the user's vault balance or transfers
tokens to the receiver.

**Receiver resolution** (`_sequentialSwap`): For sequential routes (A -> Pool1 -> Pool2 -> D), the Dispatcher determines
each swap's output receiver by peeking ahead and **staticcalling** `fundsExpectedAddress()` on the **next** executor.
Returns either:

- The pool address (direct-transfer protocols -- tokens go straight to pool)
- `address(this)` (callback protocols -- tokens stay in router)

Last swap's receiver is the final user/vault address.

## Rust Encoding Pipeline (`src/encoding/`)

Encodes a `Solution` into EVM calldata through three layers:

```
TychoEncoder (trait)                     -- public API, validates Solution
  └─ TychoRouterEncoder                 -- selects strategy, auto-inserts WETH swaps
       └─ strategy encoders             -- encode swap structure (single/sequential/split)
            └─ SwapEncoder (trait)       -- encodes protocol-specific pool data
```

**TychoRouterEncoder** validates each `Solution` (exact input, has swaps, no invalid cycles), auto-inserts WETH
wrap/unwrap where ETH↔WETH bridges are missing, then selects strategy: **Single** (1 swap or 1 groupable-protocol batch
with no splits), **Sequential** (multiple swaps, all `split == 0.0`), **Split** (any `split > 0.0`).

### Strategy encoders

Three concrete encoders (`evm/strategy_encoder/`), each with an `encode_strategy` method targeting a TychoRouterV3
method family. Protocol data within a
group is PLE-encoded (`[len: u16][data]...`); Ekubo uses concatenation instead (`NON_PLE_ENCODED_PROTOCOLS`).

| Strategy                        | Router methods                              | Encoding                                                                                                                           |
|---------------------------------|---------------------------------------------|------------------------------------------------------------------------------------------------------------------------------------|
| `SingleSwapStrategyEncoder`     | `singleSwap` / `Permit2` / `UsingVault`     | Groups swaps, encodes via SwapEncoder, prepends executor address                                                                   |
| `SequentialSwapStrategyEncoder` | `sequentialSwap` / `Permit2` / `UsingVault` | Validates path connectivity, groups by protocol, PLE-encodes each group with executor header                                       |
| `SplitSwapStrategyEncoder`      | `splitSwap` / `Permit2` / `UsingVault`      | Builds token array [tokenIn, intermediaries, tokenOut], encodes token indices + split percentages (U24) + executor + protocol data |

**Parallel encoding**: `encode_swap_groups` (`strategy_encoders.rs`) and `TychoRouterEncoder::encode_solutions`
spawn threads via `map_on_threads` (`evm/utils.rs`) **only when an encoder in the batch blocks on a quote** —
`SwapEncoder::blocks_on_quote()` defaults to `false` and is `true` only for the RFQ encoders (Bebop, Euclid, Hashflow,
Liquorice, Metric). Otherwise encoding runs serially on the calling thread. Input order is preserved
either way. Hashflow quotes stay independent under this parallelism because the Hashflow RFQ client
(tycho-simulation) sends a fresh random effectiveTrader with every quote request: Hashflow scopes its strictly
increasing quote nonces per effective trader, so quotes with unique addresses never invalidate each other. The
cost is a cold nonce storage slot on Hashflow's router (~17k extra gas per swap).

**Swap grouping** (`evm/group_swaps.rs`): Consecutive swaps on the same groupable protocol
(`GROUPABLE_PROTOCOLS` in `evm/constants.rs`: `uniswap_v4`, `uniswap_v4_hooks`, `vm:balancer_v3`,
`ekubo_v2`, `ekubo_v3`) are batched into a single `SwapGroup` and executed via one delegatecall. The `SingleSwapStrategyEncoder` can also
encode an entire multi-pool route as a single swap if all hops are on the same groupable protocol.

### SwapEncoder

**SwapEncoder trait** (`swap_encoder.rs` + `evm/swap_encoder/`): Each protocol
implements `encode_swap(&Swap, &EncodingContext) -> Result<Vec<u8>, EncodingError>`, encoding pool-specific data (pool ID, fee tiers, direction
flags) into packed bytes. Each encoder holds its executor address. The trait is public
(`encoding::swap_encoder::SwapEncoder`), so a crate outside Tycho can implement an encoder and add
it with `SwapEncoderRegistry::register_encoder`.

**SwapEncoderRegistry** (`swap_encoder_registry.rs`): Creates encoders by protocol system name. Reads executor addresses
from `config/executor_addresses.json`. Protocol name prefixes: `vm:` (simulation-backed,
e.g. `vm:balancer_v2`, `vm:curve`), `rfq:` (off-chain book feeds — the RFQ venues and Metric,
e.g. `rfq:bebop`, `rfq:metric`), `pamm:` (pAMMs with an executor of their own, e.g. `pamm:baibai`, `pamm:hanji`, `pamm:kipseli`), bare (on-chain,
e.g. `uniswap_v2`, `fluid_v1`), and `pricelevelstream:` (Titan pAMM price level stream, suffixed
with the protocol name or, for auto-detected pAMMs, the protocol address). Price-level-stream protocols
resolve generically: a single `pricelevelstream` config entry serves the whole family via a
`get_encoder` fallback (shared generic `PropAMMSwapEncoder`/`PropAMMExecutor`), with exact
`pricelevelstream:{protocol}` entries overriding per protocol.

`pamm:kipseli` has `KipseliExecutor` and gas estimator entries but no encoder here: `create_encoder` returns `None`
for it, and hosted Fynd registers its own with `register_encoder`, as it holds the Kipseli API key that signs each
swap. Kipseli liquidity also reaches
Tycho through Titan's price level stream, as `pricelevelstream:kipseli` and `fallback:kipseli` on Ethereum, which
the generic pAMM encoders serve.

`fallback:{protocol}` is the same liquidity executed through `PropAMMFallbackRouter` (see "protocol
fallback" above): any pAMM qualifies, and the solver picks the fallback protocol per swap. It
resolves the same way (family key `fallback`, `FallbackSwapEncoder`, `PropAMMFallbackExecutor`). The fallback protocol —
one of Uniswap V2/V3/V4, Curve, Fluid V1, Aerodrome V1 or Slipstreams with its pool parameters — travels as JSON in the
swap's `user_data` and is required; the pAMM address comes from the component's `pamm_address`
static attribute. The public `FallbackProtocol` enum (`swap_encoder::FallbackProtocol`) is the
list other projects import: `from_protocol_system` maps a Tycho protocol name to the variant it
encodes as (`UNISWAP_V2_FORKS` and the explicit `UNISWAP_V3_FALLBACK_FORKS` resolve to their
base variant, `vm:curve` to Curve). A Uniswap V3 fork added for swaps is not a fallback until it is
added to `UNISWAP_V3_FALLBACK_FORKS`, after a fork test shows Eden's static quoter prices its pools, `supported_on(chain)` says whether the chain's
`TychoFallbackRouter` runs it, and `user_data_name` is the tag to write. `FallbackSwapData`
(`swap_encoder::FallbackSwapData`) is public too, one variant per protocol with the pool
parameters the contract decodes: a solver builds the variant for the pool it picked and
`serde_json` serializes it into the `user_data` the encoder reads back, so the JSON shape is
defined once. The encoder rejects a protocol the chain's router does not run with an
`InvalidInput` error instead of letting it revert on chain.

`fallback:rfq:metric`, `fallback:rfq:bebop`, `fallback:rfq:hashflow`, `fallback:rfq:native` and
`fallback:rfq:liquorice` (`METRIC_FALLBACK_PROTOCOL_SYSTEM`, `BEBOP_FALLBACK_PROTOCOL_SYSTEM`,
`HASHFLOW_FALLBACK_PROTOCOL_SYSTEM`, `NATIVE_FALLBACK_PROTOCOL_SYSTEM`, `LIQUORICE_FALLBACK_PROTOCOL_SYSTEM`) are RFQ
venues behind their own fallback routers. Each has an
exact executor-config entry, which `get_encoder` matches before the `fallback` family. They read the
same `FallbackSwapData` `user_data`:

- `MetricFallbackSwapEncoder` appends the fallback to the `rfq:metric` swap data.
- `BebopFallbackSwapEncoder` requests the signed quote with the chain's `BebopFallbackRouter` as
  taker and receiver. It reads that address from `fallback_router` under `fallback:rfq:bebop` in
  `protocol_specific_addresses.json` and fails to build without it. It then inserts the
  `bebopDataLength` prefix and appends the fallback.
- `HashflowFallbackSwapEncoder` requests the signed quote with the chain's `HashflowFallbackRouter` as trader, read
  from `fallback_router` under `fallback:rfq:hashflow`, and wraps the 345-byte quote in the tokens and the fallback.
- `NativeFallbackSwapEncoder` and `LiquoriceFallbackSwapEncoder` request the signed quote with the chain's fallback
  router as recipient (and, for Liquorice, trader), read from `fallback_router` under their protocol. The Native one
  also reads `router_v6` there, and rejects a swap in or out of the chain's native token, which the router cannot
  trade. The Liquorice one passes its config to the inner `LiquoriceSwapEncoder`, which checks the quote's
  settlement and approvals against `settlement_address` and `balance_manager_address` in the same entry. Each
  inserts a length prefix before the venue data and appends the fallback; the Liquorice one drops the partial-fill
  fields and keeps the settlement calldata.

The Metric router is deployed on Ethereum, Base, BSC, Robinhood, Arbitrum, Polygon and Elysium, Bebop's on Ethereum and Base,
and Hashflow's on Ethereum. The Native and Liquorice routers are not deployed, so no chain lists their entries yet.
The gas estimator charges every leg whose router quotes the fallback a budget for that quote, by fallback protocol
and chain (`fallback_quote_gas`). It also charges a Metric leg its pool gas twice (the simulation runs the pool's
swap), a BaiBai leg the entrypoint's `quoteFor`, and a Bebop, Hashflow, Native or Liquorice leg the router's
approval and output forward.

`SUPPORTED_PROTOCOLS` in `fallback.rs` lists the fallback protocols per chain, and `supported_on`
reads it. A chain lists a protocol when its router has the protocol's singleton (Uniswap V4, Fluid
V1) and `executor_addresses.json` has an executor for it there; tests check both against the
executor configs. A chain missing from the list has no router and supports nothing. Ethereum,
Base, Robinhood, BSC, Arbitrum, Polygon and Elysium are listed today. On BSC, PancakeSwap V2 pairs encode as Uniswap V2
with `fee_bps` 25 and PancakeSwap V3 pools as Uniswap V3, quoted by simulation since BSC has no
static quoter. On Polygon, QuickSwap V2 pairs encode as Uniswap V2 with `fee_bps` 30, and Uniswap V3
and Ramses V3 pools are quoted by Eden's static quoter. Elysium has no static quoter either, so its
Uniswap V3 pools and V3 forks (Kleos, ElysPump, StockiumSwap) are quoted by simulation.

`FallbackProtocol` is `#[repr(u8)]`, so the discriminant is the protocol byte, and `strum` derives
its snake-case variant name as the `user_data` tag, which the `FallbackSwapData` variant of the same
name deserializes. `forks()` lists the fork protocol systems that map to each variant. Adding a
fallback protocol means adding the variant, its `forks` arm, the `FallbackSwapData` variant with
the fields the contract decodes, that variant's arm in `FallbackSwapData::encode`, and its chains
in `SUPPORTED_PROTOCOLS`. The encoder builds on any
chain and takes no config. A Uniswap V4 fallback must name the zero hook and no hook data; hooked
pools are not supported yet.

### Angstrom attestations (`evm/swap_encoder/angstrom.rs`)

Angstrom's Uniswap V4 pools start every block locked. A swap against one carries a pool unlock attestation, signed by
the current Angstrom leader, as its `hookData`. The attestation is scoped to a block number and says nothing about the
swap, so one fetched window (covering `ANGSTROM_BLOCKS_IN_FUTURE` blocks, default 10) serves every swap, pool and route.

`AttestationCache` therefore keeps the window in a process-wide cache instead of fetching it during encoding:

- A dedicated OS thread (`angstrom-attestations`) refreshes the window every
  `ANGSTROM_ATTESTATION_REFRESH_INTERVAL`, twice per Ethereum block. Not a `tokio` task — the encoder must work without
  a runtime, and `reqwest`'s blocking client cannot be driven from inside one.
- `AttestationCache::global()` starts the thread on first call. `UniswapV4SwapEncoder::new` calls it when
  `angstrom_hook_address` is configured for the chain (`config/protocol_specific_addresses.json`), so registry
  construction warms the cache. `ANGSTROM_API_KEY` / `ANGSTROM_API_URL` / `ANGSTROM_BLOCKS_IN_FUTURE` are read once, at
  that point; without the API key the thread never starts and Angstrom swaps fail to encode with a `FatalError`.
- `encode_swap` reads the cache. A window older than `ANGSTROM_ATTESTATION_MAX_AGE` triggers one inline fetch on a
  scoped thread, so encoding degrades to the old behavior instead of failing. Fetch failures are `RecoverableError`.
- On chain, `UniswapV4Executor._selectAttestation` picks the 93-byte entry (8-byte block number + 85-byte attestation)
  matching `block.number` and returns empty bytes when none match. Entries for blocks that already passed only cost
  calldata; a window that covers no upcoming block falls back to Angstrom's protocol-driven empty-batch unlock.

### Gas estimation

`Swap::new(component, token_in: Token, token_out: Token, estimated_gas: BigUint)` carries a per-swap simulation gas
estimate (zero if unknown). Encoders aggregate these into `EncodedSolution.estimated_gas`, exposing a single estimate
for the whole solution.

## Router Trades Substreams (`substreams/`)

Standalone WASM workspace (excluded from the root workspace) indexing every trade routed through
the deployed TychoRouter contracts. Trades are recovered from EVM call traces — the router emits
no swap event — decoded per ABI generation (`v2`, `v3_0`, `v3_1`), enriched with hop/executor
data, `FeesTaken` amounts and the router fee configuration replayed from FeeCalculator events,
then emitted as `DatabaseChanges` for `substreams-sink-sql` (`schema.sql`). Per-chain manifests
live in `substreams/tycho-router-trades/chains/`.

Trades are valued in USD after ingestion, not in the substreams. Tycho prices tokens in each
chain's native token, so pricing anchors through the stablecoins pinned in
`substreams/pricing/preferred_tokens.sql` and values a trade from one trusted side, implying the
other side's price from the trade. See `substreams/README.md`.

**Adding a chain** touches six places, and the last three fail silently when missed — follow
"Adding a chain" in `substreams/README.md`:

1. `substreams/tycho-router-trades/chains/<chain>.yaml` — new manifest: `network`, the router and
   fee-calculator `params`, and `initialBlock` on all four modules.
2. `initialBlock` set from the deployment block of the earliest router on that chain (binary
   search `eth_getCode`), never a round number: the whole module graph is built from there.
3. The chain must serve Extended (Firehose) blocks; trades come from call traces, so a chain
   without them yields nothing rather than an error.
4. `substreams/pricing/preferred_tokens.sql` — the native sentinel row plus at least one pinned
   stablecoin, or the chain has no USD anchor and every trade stays unpriced. Pin by address and
   verify the implied price; symbols are duplicated by fake tokens.
5. `substreams/executors.sql` — a row per executor on the new chain, so a hop carries a protocol
   name and not only an address. Kept by hand; needs no release.
6. `substreams/docker-compose.yaml`, a released `.spkg` for the chain, and in
   `helm-configuration` the `$chains` list plus the `spkgs` pin and a `TYCHO_<CHAIN>_DATABASE_URL`
   entry in `helmwave/dev/values/tycho/router-trades/router-trades.yml`.

**The `.spkg` packages are released separately from the image** by `substreams/release.sh` to
`s3://repo.propellerheads-propellerheads/substreams/tycho-router-trades/<chain>-<version>.spkg`,
and each sink container fetches the key it is pinned to. So the image build carries no module hash
and rebuilding it is safe, while changing what a chain indexes takes three steps: bump
`tycho-router-trades/Cargo.toml`, run the **Release Router Trades Substreams** workflow, and pin
the new key under `spkgs` in helm. Releases are immutable; a rollback is a pin back.

**Changing a manifest or the Rust source changes the module hash**, which the sink cursors are
keyed by; a chain pinned to the new package then exits until its `cursors_<chain>` row is cleared,
and because the sink writes plain `INSERT`s, any chain that re-reads written blocks needs its rows
deleted too. See "Releasing a package" and "Updating a deployed sink" in `substreams/README.md`.

## Build & Test

### Solidity (Foundry)

```bash
cd contracts
forge build                     # compile
forge test -vvv                 # run all tests
forge fmt --check               # check formatting
forge fmt                       # auto-format
forge snapshot                  # gas snapshots
```

Config: `contracts/foundry.toml` -- Osaka EVM, optimizer 200 runs (default) / 1000 runs (production), via_ir enabled.
Line length 80.

Tests fork Ethereum mainnet via `RPC_URL` and Base via `BASE_RPC_URL` env vars.

Contract changes can alter the runtime bytecode fixtures `protocol-testing` plants
(`protocols/testing/fixtures/*.runtime.json`). `test/RuntimeBytecodeFixtures.sol` lists them,
`test/RuntimeBytecodeFixtures.t.sol` checks them as part of `forge test`, and
`forge script script/WriteRuntimeBytecodeFixtures.s.sol` regenerates them for you to commit. Foundry
pins the compiler and omits the metadata hash to keep these fixtures reproducible.
Executor fixtures deploy at `tycho-test`'s `EXECUTOR_ADDRESS` so immutable self-calls still reach
their code after planting. `test/RuntimeBytecodeFixturesExecution.t.sol` checks both Uniswap V4
self-call paths against the committed fixtures at that address.

### Rust

```bash
cargo build --features evm      # build with EVM support
cargo test                      # unit tests (no fork)
cargo test --features fork-tests # integration tests (requires RPC_URL)
cargo clippy --all-targets --all-features -- -D warnings
cargo fmt --check
```

Features: `evm` (default, enables alloy + reqwest), `fork-tests` (mainnet fork tests), `test-utils` (test helpers).

### CI

- **`.github/workflows/ci-foundry.yaml`**: per-project `forge fmt --check` + `forge test` + gas
  snapshot (`forge test` includes the runtime bytecode fixture check), `forge lint` for these
  contracts, and a Slither static-analysis job
- **`.github/workflows/ci-router-trades.yaml`**: the `substreams/` router-trades workspace

## Adding a New Executor

1. Create `contracts/src/executors/NewProtocolExecutor.sol` implementing `IExecutor`
2. `swap()` returns void -- just call the protocol. No balance tracking, no output transfers, no amount validation
   needed (the Dispatcher handles all of this via balance-diff). **Never use pool return values or callback arguments to
   determine transfer amounts** -- protocols can return arbitrary data. The Dispatcher's pre/post balance diff is the
   only trusted source of truth. Nor does it compare `msg.value` with an amount, or revert on venue pricing
   parameters that the simulation models: the simulation decides whether a quote is worth sending.
3. Hardcode the correct `TransferType` and `outputToRouter` in `getTransferData()` -- do NOT make them encodable.
   Set `outputToRouter = true` if the protocol sends output to `msg.sender` rather than accepting a receiver param.
   Token and receiver addresses may come from the swap data; validate them on chain wherever the executor approves,
   transfers to or calls them
4. Return the correct `fundsExpectedAddress()` (pool address for direct-transfer protocols, `address(this)` for
   pull-based)
5. Add Rust encoder in `src/encoding/evm/swap_encoder/` and register in `swap_encoder_registry.rs`
6. Add integration tests in both `contracts/test/protocols/` and `tests/`
7. Add test setup in `contracts/test/TychoRouterTestSetup.sol`
8. If the executor gives the caller control over the called pool contract (e.g. the caller supplies the pool
   address), model it in the security model (`model/src/model/executors.rs`): add a variant to the `Executor` enum
   and `Executor::VARIANTS`, then implement `get_transfer_data`, `swap`, and `funds_expected_address` (plus
   `get_callback_transfer_data` and `handle_callback` for callback protocols), mirroring the Solidity executor.
   Only these caller-controlled executors are modeled — they carry the highest risk and are easiest to model.
9. List the executor in `contracts/test/RuntimeBytecodeFixtures.sol`, regenerate the
   protocol-testing fixtures with `forge script script/WriteRuntimeBytecodeFixtures.s.sol` (from
   `contracts/`) and commit `protocols/testing/fixtures/<Name>.runtime.json`.
10. After deploying, add the address to `substreams/executors.sql` as well as
    `config/executor_addresses.json`, or router-trades dashboards show its hops without a protocol name.
    `make check-executors` (run by Router Trades CI) fails until it is there.

## Security

### Using TychoRouterV3 (caller checklist)

When writing code that calls TychoRouterV3 swap functions:

- **Always set `expectedAmountOut` and `minAmountOut`** accurately. `expectedAmountOut` is your
  quoted output; `minAmountOut` is the revert guardrail —
  the tx reverts if the actual output falls below it. Compute it off-chain from your slippage
  tolerance. Example: 1000 USDC quoted, 5% tolerance → `expectedAmountOut = 1000 * 10**6`,
  `minAmountOut = 950 * 10**6`. The router rejects a zero `minAmountOut` and any
  `minAmountOut > expectedAmountOut`.
  Setting `minAmountOut` too low exposes the swap to MEV attacks.
- **Verify the price data** used to compute `minAmountOut` against at least one independent source.
  A `minAmountOut` derived from a bad quote may be too low to prevent a sandwiched swap.
- **Never approve infinite allowances**, including Permit2. Set Permit2 allowance and deadline as low as practical.

### Building Executors (executor checklist)

Executors run via `delegatecall` inside TychoRouterV3 — they have full access to the router's assets and storage.

- **Never call `ERC20.transfer`, `ERC20.transferFrom`, or `Permit2.transferFrom` directly.** Return transfer intent through `getTransferData`/`getCallbackTransferData`; TychoRouterV3 performs the actual transfers.
- **Never write to state variables.** Any storage write in an executor writes to TychoRouterV3's storage.
- **Do not execute `delegatecall`.** If unavoidable, ensure the caller cannot control the target address.
- **Verify callback origin.** Call `verifyCallback` inside `handleCallback` to confirm `msg.sender` is a valid pool.
- **Check the requested token.** A callback that pays from stored context checks the token the venue asks for against
  that context and reverts with an error naming the mismatch.
- **Allowlist selectors when the caller controls calldata.** If `swap()` forwards caller-supplied calldata to an external contract (e.g. RFQ settlement), validate the first 4 bytes against an explicit allowlist of safe function selectors before making the call. An unrestricted selector lets an attacker invoke arbitrary functions on that contract — including ones that could drain TychoRouterV3's balance at the settlement contract. See `LiquoriceExecutor` for the pattern.
- `handleCallback`'s `data` argument is raw ABI-encoded calldata the executor must decode manually.
- `handleCallback`'s return value must be raw ABI-encoded data the executor encodes manually.

## Conventions

Coding rules for Solidity and Rust (naming, errors, tests) are in `.claude/knowledge/solidity.md`,
`.claude/knowledge/rust.md` and `.claude/knowledge/execution.md`; `forge fmt` (80-character lines) and
`forge lint` check formatting.

### Testing

- Router tests inherit `TychoRouterTestSetup.sol`; tests that don't use the router have their own test contract
- **Cross-language integration tests**: Rust encoding tests
  call `write_calldata_to_file(test_identifier, hex_calldata)` (`src/encoding/evm/utils.rs`), which appends `name:hex`
  lines to `contracts/test/assets/calldata.txt`. Solidity tests then read that file
  via `loadCallDataFromFile(testName)` (`contracts/test/TestUtils.sol`) and execute the calldata against a mainnet fork.
  This verifies that Rust-encoded calldata is valid and executes correctly end-to-end.

### Git

- Submodules for Solidity dependencies (`contracts/lib/`)
- Checkout with `--recursive` to get all submodules
