//! Efficient PropAMM listings on Base, Arbitrum, Robinhood, Ethereum and BNB Chain, each reached
//! through its own listing door: one `IPropAMM` contract per listing, which forwards to the
//! listing's named fill on the PropAMM front. What follows describes storage-lane chains (Base,
//! with 200 ms `clockMode == 2` via BaseTime; Arbitrum and Robinhood, with whole-second
//! `clockMode == 0`); Ethereum reads the doors another way (see [On Ethereum](#on-ethereum)), and
//! BNB Chain as Ethereum does (see [On BNB Chain](#on-bnb-chain)).
//!
//! On storage-lane chains (Base, Arbitrum, Robinhood), as on Ethereum, a listing is served only
//! where its maker's desk contract is approved
//! ([`EfficientPropFeedBuilder::with_approved_desks`]), and only where its gas is named too (see
//! [Gas](#gas)): no fill of the front has been measured on Base, Arbitrum or Robinhood, so this
//! crate charges no figure of its own there. Their fronts have no preset: a caller names the
//! chain's whole deployment to [`EfficientPropFeedBuilder::new`]. The path below runs in this
//! module's offline tests.
//!
//! The front prices every listing on chain from what its operator last posted, so the
//! feed does not model the front: it reads each door's own `quote` over JSON-RPC every poll, at
//! a ladder of input sizes, and publishes one book per door priced from those samples. Each
//! component carries the door in its `pamm_address` static attribute, which tycho-execution's
//! generic `PropAMMSwapEncoder` packs for `PropAMMExecutor` (by default on Ethereum, its fallback
//! encoder for `PropAMMFallbackRouter`, which quotes the door first: see On Ethereum): the router
//! sends the input to the door, then calls
//! `swap(tokenIn, tokenOut, amountIn, 0, receiver, block.timestamp)`. The door takes push payment
//! (the front pulls the input from the door under a standing grant the door set at its creation),
//! a `minAmountOut` of zero is accepted (the router enforces the user's), and a fill is all or
//! nothing.
//!
//! # Finding the doors
//!
//! A door is created by the listing-door factory at the CREATE2 address of its listing id, and
//! anyone may open one. Anyone may reserve listing ids too, so no poll walks them. The front keeps
//! a slot map, the listing last bound at each word index of each desk, and a poll reads the words
//! of the approved desks alone (`finder.rs`). Each listing those words name has its `doorView` read
//! by every poll after, which alone says whether it is live and whose it is. The poll computes
//! each door's address itself from the factory and the door code hash the factory answers
//! (`DOOR_CODEHASH`, read in the same request, or pinned with
//! [`EfficientPropFeedBuilder::with_door_code_hash`], in which case any other factory answer ends
//! the feed). Code found there is that door code, created by that factory. A listing is served
//! once its door has code that names the configured front and that listing.
//!
//! # Pricing
//!
//! Every read of one poll is pinned to one block: the block of the first request, which reads the
//! listings and the chain. For each door and side the feed asks `quoteFillable` for the most the
//! listing fills now, then `quote` at that size and at halvings of it
//! ([`EfficientPropFeedBuilder::rungs`] sizes in all), and below those at quarterings down to the
//! listing's least fill, read from its settings in the front's storage (of the quote token: the
//! ask's input, and for the bid the input that pays it at the full fill's average price), and at
//! that least fill itself. Each side is also asked at the end of every level of its ladder its
//! walk reaches (`walk.rs`): a quote states each side's total, a first tier at the side's offset
//! and up to 16 equal rungs, each a step further (the step's unit the listing's step base,
//! `doorView`'s last word), net of what the side paid since the reference its maker signed (the
//! side's board word). Between two level ends the door's output is one line
//! floored once, so the book quotes within a unit of the door at every size from its least sample
//! to the most it fills; on a listing reading no print and with no credit mode, where the front's
//! own walk of the side pays exactly what the door quoted at every sample, the state quotes that
//! walk between them, to the unit. The level ends are sizes, never prices: a quote read wrong
//! moves a sample, never a quote above the door's. A credit listing is sampled on the grid alone.
//! A size the door refuses
//! (a revert: under the listing's minimum, past its depth, a stale word) is no sample, never a zero
//! price. The state quotes exactly at a sampled size, along the chord between two neighbouring
//! samples rounded down, for 16 units of input less than the amount, and refuses sizes below the
//! smallest sample or above the largest. The front takes the input of each level it finishes
//! rounded up, 16 of them at most between two samples, so that chord is a lower bound on the fill
//! wherever the output is otherwise concave in the input, as the front's rung ladder and its
//! per-fill fee make it; where the samples show otherwise by more than the door's roundings of
//! each output and each level's input explain, the state quotes the smaller sample's output for
//! that stretch instead.
//!
//! A listing's levels do not age within a book's life: its word prices the same at every block, and
//! a maker's bucket only refills. Each size is sampled in the same pinned call at the block, and
//! under a block override (`eth_call`'s fourth parameter) at the last block before the book's life
//! ends, keeping the least, and a size refused at either is not quoted. A SESSION listing's closed
//! phase and a tied listing, whose quotes may rise and fall within a life, are not served (see
//! below). A listing reading a guarded source, whose quotes rise once its lane's hold ends, is
//! sampled through the hold as well (see below), and a listing that reads a price print is also
//! asked, in the same call, at the last block of each second of the life (see below).
//!
//! Those blocks are found on the front's own clock, read as the front reads it: on Base it counts
//! 200 ms a block from an anchor; where that count leaves the block's second, it reads the BaseTime
//! predeploy's milliseconds; and where those do not fall in the block's second either, the start
//! of the second. On Base the first request reads the clock's settings and BaseTime at the read's
//! block, and each override's number and time are chosen so that the front's clock there reads at
//! or before the moment meant, a block every 200 ms as Base makes them. BaseTime answers the
//! block's second plus a sub-second the chain stores in it each block, which a block override does
//! not move, so where the clock reads BaseTime each override also sets that sub-second to its
//! block's own (a state override, `eth_call`'s third parameter): the last block before a moment is
//! sampled there, never a block up to a second younger. On Arbitrum and Robinhood, BaseTime is not
//! deployed: the feed skips BaseTime, steps whole seconds, and requires `clockMode == 0` (any
//! other clock mode ends the feed fatally). Where neither the count nor BaseTime falls in the
//! block's second, overrides step whole seconds. Each call under an override first reads the block
//! number and timestamp (and BaseTime on Base) there, and its answers count only where the front's
//! clock they give is the one meant.
//! A node that refuses the override, ignores it, or applies part of it, cannot show those later
//! quotes: then a side is served from the block's samples where its listing reads no price print,
//! and left out where it reads one.
//!
//! A front whose clock can step back is not served. With its count off BaseTime by less than a
//! second, the front reads the count in the blocks where it lands in the block's second and
//! BaseTime in the others, so a block after the read may read earlier than the read; a few samples
//! cannot bound what the door quotes over the life there (a print fed just before the read is
//! refused, and a refilling bucket has less room). On Base the count sits on BaseTime's reading,
//! and only a block cadence other than 200 ms after the anchor would move it off; the feed then
//! publishes no book of that front, with or without the node's overrides, and says why in its log.
//! The two clocks a served front reads never step back: its count on its anchor, and BaseTime
//! alone where the count is a second or more off it, as on a fork making a block a second.
//!
//! A listing that reads a price print is served only where every source it is bound to is one the
//! caller approved ([`EfficientPropFeedBuilder::approved_price_sources`], none by default). A
//! source is any contract registered on the front, which anyone may register, and the listing's
//! operator binds it. The source's code runs inside the quote and again inside the fill, and it can
//! tell the two apart: by what the call reads of its transaction and block, and by state the fill
//! has already changed when the source runs. On this route the front holds its lock through the
//! fill, and the input is already at the door. A source that tells them apart can fill a real
//! transaction for less than the book quoted, down to the route's minimum output. So approve a
//! source only where its code cannot change and its answer comes from its own stored prices and
//! the clock alone. A guarded source needs approval as any other. A fill through a source
//! registered unguarded (its registration's guard bit clear) reads its lane's kept print, the
//! last valid print anyone posted; a guarded source answers each side the worst print its lane
//! held over its hold instead (see below). An unguarded source binds no tied listing, so its
//! print only bounds a fill: it caps each of the maker's signed levels in the pool's favour, may
//! refuse the fill, and sets the fee the pool pays. A post landing between a poll's read and a
//! fill can so move the fill from the book's quote, never to better for the taker than the
//! maker's signed levels. For a listing with no source, or whose every source is approved, a
//! fill pays what the door quotes from the same state. The
//! binding (the primary's and the backup's ids, record word 10 of the front's storage) is read with
//! the listing's settings at every poll's block, so a listing its operator rebinds is judged again
//! on the next poll.
//!
//! The same holds of a listing's two tokens. Their code runs inside the fill and can tell it from a
//! quote in the same ways, and the integration does not screen them: it serves the listings between
//! the tokens the caller's book configuration names, whatever their code. Name only tokens whose
//! code cannot change and moves exactly the amounts asked.
//!
//! A listing's pool may have hooks, and a fill asks them what the door's quote does not:
//! a safety hook may refuse or cap a fill the quote priced, and a compliance hook may refuse a
//! swap by its caller or its recipient. A route priced from a book of such a pool could revert,
//! so a listing is served only on a pool read to have no such hook but the safety hooks the
//! caller approved ([`EfficientPropFeedBuilder::approved_safety_hooks`], none by default). Every
//! poll that asks a door its quotes asks its pool `poolCodeVersion()`, `complianceConfig()` and
//! `safetyHooks()` beside them, at the same block:
//! - a pool of version 1, 2 or 3 is served as it is, whatever it answers to the two hook views;
//! - a pool of version 5, or of one the caller names to be read as 5
//!   ([`EfficientPropFeedBuilder::pool_versions_read_as_5`]), is served only where both views
//!   answer whole, every safety hook it has is approved, and it has no compliance hook that screens
//!   a swap: one of the full type whose mask names a swap's caller or its recipient. A compliance
//!   hook that screens other actions alone, and one that is a list of depositors, is asked by no
//!   swap, and its pool is served;
//! - a pool of any other version is not served, and neither is one whose version or hook view
//!   fails, or answers anything but that view's own words, at that poll.
//!
//! Only the listings of a pool so refused are left out, the poll does not fail, and every other
//! listing keeps its book. The pool's owner may set or remove a hook at any time: the listing
//! leaves the books at the first poll that reads a hook it is not served with (on Ethereum and BNB
//! Chain, the first at a head that holds it), and is served again at the first that reads it gone.
//! A route sent between a hook's setting and that poll may revert.
//!
//! The pool asks each safety hook for its limit inside the view the door's quote rests on, so a
//! door whose pool has a tripped hook quotes nothing, and a size over a hook's limit is no sample.
//! A fill of a pool with approved hooks may still revert after a good quote in two cases: a hook
//! tripped, or its limit was used up, after the read; or the fill alone loses the pool more than a
//! hook's own hard limit, which its view does not show. Either costs the taker a reverted
//! transaction, never funds.
//!
//! A listing with a credit mode is served where its caller named its gas
//! ([`EfficientPropFeedBuilder::credit_listing`]) or its pool's lenders charge it ([Gas](#gas)):
//! past its pool's custody an input fills whole
//! through the pool's credit route at the pool's own preview, which may pay less than a smaller
//! input, so a chord across that step could quote more than the door fills, and a fill there costs
//! several times a custody fill. Each of its sizes is asked of the front's plan (`quoteFrom` with
//! `PLAN_ONLY`) beside the door's quote, in the same call at every moment sampled, which tags it
//! custody or route; a size whose path differs between two moments of its life is not quoted, and
//! the state quotes nothing between the largest custody size and the least routed one, each
//! charged its own path's gas. On Base a routed size's output is the pool's preview of the
//! front's own planned price, which ages with the word as a custody fill's does; the route adds
//! refusals (a pause, a debt cap, a rate ceiling the lender's accrual nears), which the later
//! moments show where the clock alone brings them. More is under [On Ethereum](#on-ethereum).
//!
//! A SESSION listing with a closed phase is not served: one whose session word (record word 13 of
//! the front's storage, read with its settings at the read's block) holds a nonzero `closedAfter`,
//! or whose session word the node does not answer. Once its print is `closedAfter` old, the front
//! prices the word's levels within a band that eases as the print ages, a step each whole second
//! of its age, so the door's quote is not monotone in the clock: between two blocks sampled it may
//! dip below the read and the life's end alike. And the gap in which the door refuses every size,
//! between the print's lapse and the closed phase, may be shorter than a second. A SESSION listing
//! with no closed phase reads its print as a PRINT listing does, and is served as one.
//!
//! A tied listing (its settings word's scopes) is not served either: it walks its maker's ladder
//! from its print rather than its word. It is read from the record at the read's block.
//!
//! A listing reading a print from a guarded source is served, sampled through its lane's hold. A
//! guarded source (its registration's guard bit, which the listing's copy of its live source,
//! record word 2, holds beside the source's lane) prices a fill's side at the worst of the prints
//! its lane still holds: a print a post replaced still prices that side for the lane's `HOLD_MS` on
//! the front's clock. So after a post that moved the price, the door quotes that side less within
//! the hold and more once it ends, and a size at the side's output bound (a maker's bucket, the
//! pool's room) is refused from the hold's end. A post the read saw was
//! made at or before the read's block, so its hold ends at most `HOLD_MS` after the read: in the
//! same call as the other samples, under block overrides, each size of both sides is also asked
//! at every block after the read's through the first at or past that, kept at the least, and
//! dropped where the door refuses it at any of them. The lane's `HOLD_MS` (a public immutable of
//! its code: two of the front's clock steps, 400 ms on a lane whose front counts Base's 200 ms
//! blocks) is asked the first time the listing is read; until the lane answers, 2,000 ms, the
//! longest a lane holds, is sampled. The lane holds on the clock the front reads, as Base's does. A
//! node that refuses or ignores the overrides cannot show the hold, so there a guarded listing is
//! not quoted. A listing reading a print whose live source's copy the node does not answer is left
//! out.
//!
//! # A book's life
//!
//! A poll's books are published when its fetch ends, at most the request timeout after it starts;
//! a published snapshot is served until the next poll replaces it or until it is withdrawn, at
//! most the snapshot's age limit; and a route priced from it then needs time to land, the landing
//! allowance ([`EfficientPropFeedBuilder::landing_allowance`], two seconds by default on Base). A
//! book's
//! life is all of that, from the later of the wall clock at the poll's start and the read block's
//! time on the front's clock (on Base the block's own milliseconds): eight seconds by default. A
//! listing fills while its operator's standing word and its maker's consent stand: the word for its
//! life from its maker time, capped by the front (read from the front's `doorView` at the poll's
//! block), and the consent for 14 days from the listing's controls' nonce (its record's word 7).
//! On a listing reading no print, a side whose word or consent runs out within the book's life is
//! left out. On one reading a print, the door refuses
//! every size from that block, as from a print's lapse, so the side is served up to that block, as
//! a side whose print lapses is (below). A poll that ends too late for its books to be served and
//! land within their life fails. The life can still end sooner when the operator replaces the word;
//! the next poll finds that.
//!
//! A listing that reads a price print (its fence kind PRINT or SESSION, read from its settings
//! word) fills only while the front takes that print: past the print's source window or the
//! listing's maximum age the door refuses every size. A book is served only as far as the print it
//! read lives, no later print assumed. So in the same call as its samples, under block overrides,
//! each side of such a listing is asked whether the door still fills its smallest and its largest
//! sampled size at the last block of each second of the life between the read's block and its last;
//! the samples at the life's end ask it there. The front refuses every size while it refuses the
//! print, so a fill of either size at an ask shows the print taken there, and where the door
//! refuses both at an ask the print's life ends within the book's. One size refused at an ask
//! while the other fills is refused for a reason of its own (the least fill under the listing's
//! minimum as the print moves): the side is served without that size. A node that refuses or
//! ignores the overrides cannot show the print's life, so there every side reading a print is left
//! out. A listing served reads its print as a PRINT listing does, which refuses it from its lapse
//! on, so the asks find a lapse within the life.
//!
//! A side whose print lapses within the book's life gets a life of its own, ending with its print
//! (or with its word or consent, where those run out first).
//! A fourth request asks every size of it at the last ask its print lived through and at every
//! block between that ask and the next, under overrides as the others; the side's life ends after
//! the last of those blocks, run without a gap from that ask, at which the door fills any size,
//! and its samples are the least at the read and at those blocks. The side then quotes, on this
//! process's clock, only until a route sent can still land within that life: its end less the
//! landing allowance and how far the front's clock leads the wall clock (zero where it lags). A
//! side that would quote for less than 200 ms from the poll's end is left out, and so is one whose
//! next ask comes too soon for that, without the fourth request. So a PRINT listing whose print
//! lives four seconds, posted every second, is served at the default settings, each poll's book
//! quoting while a route sent then lands on the print it read. Listings that read no print are not
//! asked, and a side whose print outlives the book's life keeps the book's.
//!
//! A component names what its quotes hold for in static attributes, big-endian integers: on
//! Ethereum and BNB Chain [`VALID_FROM_BLOCK_ATTRIBUTE`], the block the book was read for and the
//! first its quotes fill in, and on every chain [`BID_VALID_UNTIL_MS_ATTRIBUTE`] and
//! [`ASK_VALID_UNTIL_MS_ATTRIBUTE`], the Unix millisecond from which the state refuses that
//! side, where the side has such an end.
//!
//! On Ethereum and BNB Chain each state also names the context its quotes were read in
//! ([`EfficientPropState::priced_block`], a [`PricedBlock`]): the block's number and time as its
//! block override set them, BNB Chain's `prevRandao` where the front reads the millisecond
//! precompile, and the state override of the builder's state map the doors were asked under. A
//! consumer that simulates a swap of the book (tycho-integration-test does) runs it there, on the
//! state after the block before, to compare it with the quote: on the mined head alone the door
//! refuses (`NoWord`) or fills at another block's word.
//!
//! # Fills between polls
//!
//! A fill walks the listing's depth, so after another taker's fill the door quotes a larger input
//! further down its ladder, at up to the next rung's offset less, until the next poll reads it: a
//! poll interval (250 ms by default), or up to the snapshot's age limit while polls fail. The feed
//! watches no fill or post logs, so a book may quote that much over the door in that time: a route
//! priced from it is paid that much less, within the caller's slippage, or reverts at the router's
//! minimum output. A route sized near the side's limit can find less left than its input. The door
//! fills an input whole or refuses it, so no slippage saves that route: sent direct it reverts, and
//! through the fallback router it trades on the pool the solver named.
//!
//! Two listings of one pool share its custody: each door's samples reach the whole of what the
//! pool holds of the token it pays, and no book shows the other's claim on it. A route that fills
//! both near their largest sizes in one transaction (a WETH/USDC and a cbBTC/USDC listing whose
//! bids both pay the pool's USDC, say) has its second fill refused by the pool, and reverts. The
//! books carry no pool to group them by.
//!
//! # Gas
//!
//! `CLASS_GAS_TABLE` (`state.rs`, keyed on `(poolCodeVersion(), GasChain, PairPlace)`) holds the
//! one class measured through `PropAMMExecutor`, a pool of version 5's hook pair on Ethereum:
//! 109,596 selling base and 107,457 buying it. Of any other class this crate has no figure: a
//! listing in no credit mode sent direct is served only where the caller names its gas, measured
//! with real transactions, and its fills are charged those figures, with the balance rules below.
//! [`EfficientPropFeedBuilder::credit_listing`] names one listing's ([`CreditGas`]: its custody
//! pair, and its route pair where it has a credit mode). [`EfficientPropFeedBuilder::class_gas`]
//! names a class's, a pool code version and a [`PairPlace`] on the feed's chain: it charges every
//! listing of the class named no gas of its own, but one with a credit mode or a stock listing,
//! and the most each of its pool's safety hooks adds to a fill is charged on top, so such a charge
//! may be over what its fill costs. A class in `CLASS_GAS_TABLE` is charged the table's figure
//! whatever the caller names. A listing with no figure either way is left out. On Ethereum a
//! listing in no credit mode settles through the fallback router by default, and is charged that
//! path's figure (see [On Ethereum](#on-ethereum)). The figures the front's gas gate measures after
//! deployment belong in `state.rs`, beside the fallback router's. A token's own transfer moves a
//! fill's gas by thousands, so a figure holds only for the pair it was measured on, and a class's
//! for the pairs it was. A fill of a word carried into the block after its update's costs more than
//! a first fill in the update's block; that is not charged.
//!
//! A listing of credit mode 1 or 2 named no gas of its own is charged by its pool's lenders, which
//! the pool is asked beside every sample (`venueCount()` and `venueInfo(uint8)`).
//! `CREDIT_GAS_TABLE` (`state.rs`, keyed on `(poolCodeVersion(), GasChain, kind)`, a lender's
//! `kind`) holds Morpho Blue's figures on Ethereum and Venus's on BNB Chain, for pools of version
//! 5; [`EfficientPropFeedBuilder::class_credit_gas`] names another lender's. A fill its pool's
//! custody pays is charged the least custody figure of its pool's version, a routed one the least
//! route of the lenders to the listing's two tokens, each with the most its pool's safety hooks add
//! on top, and the book's gas limit is sized from the most of those lenders' dearest fills. Where
//! one of them has no figure, there is none, or the pool's answers do not say which they are, the
//! listing is quoted the sizes its pool's custody pays alone. The figures were measured on a pool's
//! hook pair; a pair past it needs its own entry. So does a listing of credit mode 3, a stock
//! listing, and one on a pool of a version with no figure: with no gas named, each is left out.
//!
//! Every figure is of a pool that holds some of both the pair's tokens. A custody fill
//! that pays into its pool a token the pool holds none of writes the pool's balance of it from
//! zero and is charged 16,964 more (`FIRST_BALANCE_WRITE_GAS`, the least of the 16,964 to 17,100
//! measured; the balance stays, so nothing is refunded): each poll reads what each
//! listing's pool holds of its two tokens (`balanceOf`, beside the samples), and the state adds
//! it to a custody fill whose input the pool lacks. A routed fill is charged nothing more: a
//! balance its tokens write from zero is cleared again and all but about 1,900 is refunded.
//! A side's largest custody size is charged 9,600 less (`LAST_CUSTODY_FILL_REFUND`): that fill may
//! take the pool's whole balance of the output, which clears it and earns its transaction up to
//! that much more back; a smaller size leaves a balance and earns nothing more.
//!
//! The figures are what a fill costs its transaction, not a gas limit. A limit is sized from the
//! gas the call uses before refunds: the figure plus the refund (19,900 on a custody fill; on the
//! first pool's route 84,400 to 99,500). A fill also forwards its gas through the door, the main
//! contract and the pool, each call keeping a 64th back, so a transaction needs more gas than it
//! uses: the least limit that let a fill through was 11% to 20% above the gas it used before
//! refunds, measured through Ethereum's `PropAMMExecutor` on the first pool's four listings. Those
//! fills paid a receiver that held some of the output. One that holds none, as the Tycho router
//! does, costs up to 19,200 more: its balance is written from zero, for 20,000 and up to 2,100 to
//! read it first, against 2,900. Size a limit from that sum and the 19,200, with at least 25% on
//! top, or the fill runs out of gas and reverts.
//!
//! Each book carries both figures beside its swaps' charges, as static attributes, each only where
//! a figure measured on the listing, or named for it, states it. A charge is a floor, never above
//! what its fill costs, so it is not what a fill is expected to cost wherever the fill has a dearer
//! branch. [`EXPECTED_GAS_ATTRIBUTE`] is what a fill the pool's custody pays is measured to cost,
//! in the charge's own terms: the dearer direction's custody fill sent direct (its charge), and
//! through the fallback router at least that fill and the least of the router's additions (48,794),
//! less the 48,000 the estimator adds at the least (40,000 for the router and 8,000 for a Uniswap
//! V2 quote). A listing with a credit mode sent direct carries none: its routed fills cost several
//! times its custody fills, and each swap's charge is already its own path's figure.
//! [`GAS_LIMIT_ADDITION_ATTRIBUTE`] is what one swap's call adds to a gas limit by this section's
//! rule, not a transaction's limit: the dearest fill the listing has a figure for before refunds,
//! 19,200 for a receiver holding none of the output, and 25% on top of both. On a listing in no
//! credit mode that fill is the custody fill and its refund of 19,900, or the dearest fill
//! `credit_listing` names as a fifth figure where that is more; through the fallback router that
//! fill and the most of the router's additions (74,415). On a listing with a credit mode it is the
//! dearest fill measured on that listing, whatever the size, which `credit_listing` names as a
//! fifth figure ([`CreditGas::most_before_refunds`]: 1,134,823 on the first pool's listing, so
//! 1,442,529), or the most of its pool's lenders' where they charge it; the book carries none where
//! there is neither, since the route's charges are
//! the least seen and size no limit. That holds for a credit listing served its custody sizes alone
//! (one sharing its pool) as for one served its route: the front sends a fill through the credit
//! route wherever custody falls short at the fill, so a custody figure is never that book's limit.
//! A fifth figure is at least the dearest of the charges named and 19,900, the least refund traced:
//! a charge is net of its refund. A listing with no such figure carries neither attribute
//! through the fallback router. Neither figure counts the pool a solver names to fall back on, and
//! the headroom was measured sent direct.
//!
//! # The tip cap: a limit no book can enforce
//!
//! A door's quote and fill read the transaction's priority fee (gas price less basefee). The feed
//! quotes with no gas price, so at no tip. A listing that reads no price print, or reads one only
//! from approved sources, prices the same at any tip under its cap: an approved source answers from
//! its own stored prices and the clock alone (see Pricing). One bound to a source that is not
//! approved is not served, since that source's code may read the fill's transaction, its gas price
//! among the rest, and answer it otherwise than the quote (see Pricing). But every
//! listing on Base has a taker tip cap: the front lets a listing's word stand only while it has
//! one, and refuses a swap sent with a priority fee above it (`TipCapped`), the whole route
//! reverting. The cap is the listing's own setting, which its operator may change, and the sender's
//! priority fee is chosen after the route is priced, so the books cannot hold a route to it. Each
//! book instead carries its listing's cap at the read, in wei per gas, in the
//! [`TIP_CAP_WEI_ATTRIBUTE`] static attribute (absent for a listing with none): a solver that
//! routes through a door must send at or under it. A caller that always sends above some priority
//! fee leaves out the listings that would refuse it with
//! [`EfficientPropFeedBuilder::min_tip_cap_wei`] (0 by default, none left out).
//!
//! # On Ethereum
//!
//! On Ethereum a listing's maker posts its quote as an update that lands only in a builder's
//! block, ahead of the fills that read it: one relay entry a pair, which writes the quote into the
//! listing's desk contract (the front's `deskCellOf` of `doorView`'s `desk`) and passes the pair's
//! price update to its price contract. A fill reads the maker's quote only in the block its update
//! landed in, or in the block after where both the listing and the maker's word carry (the
//! listing's carry bits in its settings word, the word's own carry bits, and a fence other than
//! NONE). In any other block the door refuses every size (`NoWord`). The node's latest block
//! therefore says nothing of what a door fills next, so each poll reads the doors at the next
//! block, as the state maps for it describe that block.
//!
//! A door's answer is an `eth_call`'s: the node's run of the call on the head block's state,
//! under the next block's number and second and the state maps' storage. So a poll asks the doors
//! only where one of those has changed since the last poll that sampled them: where the head's
//! hash and number, the next block's number and second, the whole state override sent, the
//! front's implementation and every listing taken (its `doorView` answer, its record's settings
//! and live-source words, its desk word and its pair's words at the head) are the same, it
//! publishes that poll's samples again. The head's hash stands for all the state the doors read
//! that the poll does not: the pools' custody and pause, a credit listing's lender, the tokens'
//! balances, the price contracts' code. Each poll reads the node's latest header first, and every
//! request after it names its block by that header's hash and by no number (EIP-1898, the block
//! required canonical): the node answers each from that very block or refuses it. A block's
//! state never changes, so a request the node answered at that hash with no override (the
//! listings, the front's implementation, the listings' and desks' words, the doors' record words)
//! is not sent again while the head stays: a poll at a head it has read sends the header alone
//! where nothing the doors read changed, and only the doors' requests where a state map moved. A
//! poll at a new head carries the last poll's request for the listings' words with its read of
//! the listings, so its doors are asked after as many requests as before. A poll's samples are kept
//! only where its doors were asked so and the node answered every word and every block asked for
//! them: a read answered in part (a listing left out for an unread word, a side without its second
//! block) is published by its own poll and asked again by the next. A node that does not answer the
//! header, or refuses a block named by its hash, is asked every door on every poll, by number, and
//! its listings are read at the latest block, the latest header not read again for 32 heads. A read
//! by hash that fails is asked again by number on that poll, unless its failure ends the feed. Only
//! a node's refusal of the form itself counts against the hash form (a JSON-RPC invalid-params or
//! method-not-found error on a request naming its block by hash, on a poll the number form then
//! answers): after three such polls in a row the feed sets the form aside for 32 heads, then tries
//! it once more, and any answer by hash brings it back. A backend that does not know the head's
//! hash yet, a block replaced under the read or a timeout sets nothing aside. The feed counts each
//! read it does not keep, by reason (`efficient_prop_reads_not_kept_total`), and each time it sets
//! the form aside (`efficient_prop_hash_form_set_aside_total`): see `telemetry.rs`. The key is one
//! for the whole poll, not one a listing: a second maker's update samples every listing again. A
//! poll that asks no door still stamps its snapshot as received at that poll: the stamp is the
//! poll's time, not the time its samples were asked, and how long each book holds is in its
//! validity attributes, which follow the target block.
//!
//! A route sent direct to a door therefore reverts whole where it lands in a block without the
//! update. So on Ethereum the feed publishes its books as [`FALLBACK_PROTOCOL_SYSTEM`] by default
//! ([`EfficientPropFeedBuilder::without_fallback_router`] sends every one direct, as
//! [`PROTOCOL_SYSTEM`]), which tycho-execution settles through Tycho's
//! `PropAMMFallbackRouter`: it asks the door's `quote` in the block the swap lands in, fills there
//! unless the pool the solver names quotes more, and swaps on that pool where the door quotes
//! nothing. Which of the two fills is not known when the book is read, so every swap of such a
//! component is charged the cheaper branch (`FALLBACK_SWAP_GAS` in [`state`]: 35,181, to which
//! tycho-execution adds its 40,000 for the router and its budget for the router's quote of the
//! fallback pool, 8,000 on a Uniswap V2 pair and 30,000 on a V3 pool: 83,181 and 105,181 in all):
//! the least a fill on the fallback pool cost its transaction on fork fills through the router
//! deployed on Ethereum, counted as the charge of the same swap sent direct plus the difference of
//! the two receipts, over Uniswap V2 pairs (90,445 to 102,984) and Uniswap V3 pools (105,181 to
//! 109,541). A fill at the door cost 154,693 at the least (the door's fill and its quote, the
//! pool's quote and the router's work), so a door fill spends about 49,000 to 128,000 more than it
//! is charged. The router's other fallback protocols, and a door refusing sooner than `NoWord`,
//! were not measured. Those figures are of an earlier build of the front: a feed through the
//! router builds only for fronts in `FALLBACK_MEASURED_ON` (none yet, so the Ethereum preset
//! builds `without_fallback_router()` alone until then). On this path a listing needs no
//! measured or named figure. A listing with a credit mode is published direct, as
//! [`PROTOCOL_SYSTEM`], whatever the builder says, and charged its own gas: the router's
//! quote would run its route a second time, which that gas does not count. The fallback encoder
//! needs the swap's `user_data` to name the pool to fall back on, so a caller that names none
//! builds the feed `without_fallback_router()`. This default changes what existing Ethereum callers
//! receive: their listings' components move from [`PROTOCOL_SYSTEM`]
//! to [`FALLBACK_PROTOCOL_SYSTEM`], and a caller that keeps the direct path builds
//! `without_fallback_router()`.
//!
//! Each poll reads, at once, the listings at the node's latest block (the first request, as on
//! Base, less BaseTime: that predeploy is Base's and has no code on Ethereum) and the next block's
//! state map from every URL given to [`EfficientPropFeedBuilder::state_urls`] (required on
//! Ethereum, refused on Base), each a host answering `titan_getPammStateOverrides` for the chain
//! (a builder's data host, or the protocol api's `/v1/<chain id>/state` where it serves the
//! chain), over https or over http to a loopback host, following no redirect: one JSON-RPC POST
//! of that method a URL. A map names a block, its beacon slot and,
//! for each account the block's updates write, the storage they write. The poll waits up to 300 ms
//! for the other URLs once a map carrying an update has answered (100 ms on BNB Chain), and fails
//! where every URL fails, without logging a URL. Each URL is given half the request timeout (at
//! most 400 ms on BNB Chain), so one that hangs does not fail the poll, and an answer over 4 MiB
//! is not read. A key of an answer that names no `stateOverride` (a `timestamp`) is passed over;
//! a slot's value, a balance and a nonce are read as hex numbers, compact or padded, and reach
//! the node re-encoded.
//!
//! Only a map for the block after the node's latest is used, and only at the slot right after the
//! latest block's, its time 12 s after the latest block's: a map at or behind the latest block is
//! for a block already made, one further ahead was made on state the node has not seen, and one at
//! a later slot, whether a slot was missed or the map runs ahead of the wall clock, would be read
//! at a time the next block does not land at. A map for another block or slot is dropped whichever
//! URL answers it, and another URL's map for the next block at its slot is still read. A node whose
//! latest block is more than two slots (one missed) and the lag allowance (4 s) behind the poll's
//! start has stalled, and that poll fails as lagging, map or none: the feed logs it as a warning
//! and backs off, as for any failed poll, at most 250 ms × 2³ = 2 s at the default tuning, under a
//! slot. Where no map is used the poll publishes no book and does not fail, so the feed does not
//! back off, and the next poll reads the maps afresh.
//! Otherwise every later request is pinned to the latest block and runs each call there under the
//! next block's number and time (its slot's time, as a block override) and the listings' accounts
//! (as a state override). A node that refuses or ignores either override fails the poll: the
//! latest block's state alone shows no quote.
//!
//! A listing is read there by one slot rule (`slots.rs`). Its maker has one desk contract, the
//! CREATE2 child of the front at salt `(1 << 252) | desk` under the configured creation code hash
//! ([`EfficientPropDeployment::cell_codehash`]), which the front's `deskCellOf` of the desk id must
//! confirm. The listing's pair is its `doorView` word index `i`: its quote word is at slot
//! `0x100 + i` (stamp in bits 0-31, the desk epoch it was written under in bits 32-62, carry at
//! 63, firm state at 252) and its firm word at `0x200 + i`, which counts only where the quote
//! word's bit 252 is set. Slot 1 is the desk word: the pusher, the desk epoch (bits 160-190) and a
//! stop (bit 224). It is read from the desk contract at the head, never taken from an answer, since
//! a pair's word shows neither a stop nor a later epoch. A map's answer covers a listing only where
//! all hold:
//! - it writes the listing's quote word with a stamp the next block fills: that block's, or the
//!   block before's where the listing carries (its carry life set and its fence not NONE) and the
//!   word does;
//! - the head's desk word has the desk not stopped;
//! - the word's epoch bits equal the head's desk epoch, all 31 bits (a word of another epoch is
//!   empty);
//! - it writes no slot of the desk contract but the pairs' words: a write of slots 0 to 3 or any
//!   slot outside `0x100`-`0x1ff` and `0x200`-`0x2ff` covers none of the desk's listings;
//! - none of the answer's entries disagree on a slot the listing owns: two entries of one answer
//!   writing one slot with different values drop the listing for that block, whichever answer
//!   covers it (and so do two entries posting different values to a price contract it reads, for
//!   that answer). Writes in different answers do not conflict: the first URL's answer that covers
//!   the listing is served. The rule sees the answers that arrive within the poll's merge window; a
//!   later one is seen at the next poll;
//! - no entry of the answer was left out as unreadable: an answer with any entry the parser cannot
//!   read whole (a balance, nonce, slot key or value that is no hex number, a stateOverride that is
//!   not an object, an address that does not parse) covers no listing for that block, since the
//!   entry may write anything, a desk word or a firm word among it. A later clean answer for the
//!   block still covers;
//! - a word stamped with the head block (carried into the next block) is the head's own word, read
//!   from the desk contract in the same batch, byte for byte (its firm word too where its firm bit
//!   is set): no landing in the next block can write a stamp of the head block.
//!
//! An answer that writes the desk contract without the quote word, or with another block's stamp,
//! carries no update of the listing for the next block, and its door is not asked. A registry
//! lane's write sits in the registry's account until a fill copies it, so it covers no listing; no
//! lane is modelled. A listing's slots come from one answer: the first, in the order the URLs are
//! given, that covers it. A listing whose fill reads a print (fence PRINT or SESSION) is served
//! only where that answer also writes the price contract of the source it reads (the front's
//! CREATE3 child at the live source's id): without it the door would be read on the latest block's
//! print, not the one the next block's fill reads. Its backup source is not read: the fill reads
//! the live source alone, and a backup's price contract is neither taken nor in the way of a
//! listing whose live source it is. A
//! listing's slots are taken from its answer alone, never some from one URL and some from
//! another, and a listing that would take a slot an earlier listing took from another answer is
//! not served, while the earlier one is: listings sharing a desk contract, each with its own pair
//! of slots, are each served from the answer that covers them. No other account or slot of any
//! map is overridden: a map cannot move a door's quote through the front, its pool, its tokens,
//! the desk word or another listing's slots. A listing no map covers has no update in the next
//! block, and its door refuses every size there: it is not served. A listing bound to no desk
//! reads desk 0, which no maker updates, and is not served.
//!
//! Each side is sampled at the next block and, where its listing carries, at the block after under
//! the same state, a slot later. A side lives through the block after only where the door fills
//! there every size it fills at the next block, and its samples are then the least of the two; it
//! lives through the next block alone, with the next block's samples, otherwise, as when the door
//! refuses every size in the block after. Those are the only blocks the update fills in, and the
//! samples are the door's own answers at each of them, so they hold through the side's life
//! whatever its word, consent, print or source. A book's side is then served until its last
//! block's time less the landing allowance ([`EfficientPropFeedBuilder::landing_allowance`], one
//! second by default on Ethereum), on this process's clock: a route sent then still reaches the
//! builder before it seals that block. A poll whose map's block is far behind the poll's start
//! fails, as on Base. The rules of Pricing on which listings are served (approved sources, closed
//! sessions, tied listings) hold on Ethereum as on Base, and a credit listing is served there only
//! as below. A front on Ethereum runs the block's second as its clock; one on any other clock ends
//! the feed.
//!
//! A listing with a credit mode (1 to 3, `doorView`'s `creditMode`) is served on Ethereum, as on
//! every chain, where its caller named its gas or its pool's lenders charge it ([Gas](#gas)); any
//! other, or one of a mode the front does not
//! know, is left out. Past its pool's custody such a listing fills an input whole through the
//! pool's credit route, and the door's quote there is the pool's own preview. So beside each door
//! quote the poll asks the front's `quoteFrom` with `PLAN_ONLY` (bit 253 of its tip word, at no
//! tip, the door as the taker), the front's own decision of whether the size routes: an answer
//! tagged `ROUTED` (bit 255) shows a size the route fills, an untagged one equal to the door's
//! quote a size its pool's custody fills, and any other answer leaves the size unsampled. In the
//! block after, a size whose path differs from the next block's is no sample. A side's samples are
//! its custody sizes, then its routed ones: a custody size above a routed one ends the run, as a
//! refusal does, and so does a routed output that does not grow past custody's last. The state
//! quotes each run exactly and along its own chords, nothing between the largest custody size and
//! the smallest routed one (it hands back a fill a margin under that custody size as the partial
//! result, so amounts under the side's limit can fail there), and charges each fill its path's gas
//! ([`CreditGas`]): no class's figure holds for such a listing, a bid that borrows costing
//! several times a custody fill. What the route refuses at the sample (a debt cap, a
//! rate ceiling under the market's rate, a darkened print, a pause, a pool bucket) the door
//! refuses, and the size is not quoted. What moves between the sample and the fill (another taker's
//! borrow lifting the market's rate past the ceiling, a feed update, a venue's accrual) reverts the
//! route at the taker's gas, held only by the route's minimum output. A route's preview costs more
//! gas than a custody quote, so an `eth_call` of 48 calls carrying a credit listing's needs more of
//! the gas a node grants one: a routed quote measured 563,000 to 740,000 gas on the first pool
//! (three lender positions), so a full call of 48 is about 36M, inside the 50M most nodes grant an
//! `eth_call` by default.
//!
//! The door's `quoteFillable` reports a credit listing's custody alone unless the pool's preview
//! fills the whole of the maker's depth, and the route fills an input whole or not at all. So a
//! side that may route is first asked how far it reaches, in one more batch of a poll that serves
//! such a listing (`reaches` in `reader.rs`): where it reports nothing fillable, its door's
//! `quote` at 17 sizes a factor of four apart across the token's scale; where it reports some, at
//! 17 sizes above it, a 64th more and that step doubled. The largest answered is its reach. The
//! side is then sampled at the reach and the sizes under it, and at eight even steps from the
//! reach to the first size refused. Every sample is still the door's own answer beside the
//! front's plan in one batch: the first asks only choose the sizes.
//!
//! A route borrows or repays inside the swap, which moves what some listings of its pool fill
//! after it in the same transaction: the pool's cheap lane refuses to pay a token it owes, so a
//! mode-0 sibling's fill of it reverts, and a mode-2 sibling's bid routes until a flush. Each
//! listing is a book of its own, so a credit listing is served its custody sizes alone where
//! another door sampled in the poll on its pool has a credit mode of its own or trades a token the
//! route may leave owed: the credit listing's own tokens but the pool's token 0, the collateral,
//! which a route supplies and withdraws and never borrows. Beside listings that trade neither it
//! keeps its route: on the first pool a routed wstETH/WETH fill, either way, left wstETH/USDC,
//! wstETH/USDT and USDT/USDC filling exactly their quotes in the same block and the next. All of
//! a pool's listings still share its custody: the largest sizes of two books that pay out one
//! token can exceed it together, as on any pool that several components trade.
//!
//! A credit listing whose gas names no route figures ([`CreditGas::route`] is `None`), or whose
//! pool's lenders have none, is served
//! its custody sizes alone as well, on a pool of its own too: no routed fill could be charged. No
//! figure can be measured while a listing's credit path is off, so name none rather than a
//! guess. A size quoted so may still route when it lands, where the pool's balance falls first:
//! with the credit path off that fill reverts, and with it on it costs more than it was charged.
//!
//! One route figure a side cannot hold every state: on the first pool a borrow that is the
//! block's second spends about 78,000 less than its first, a repay after more of the pool's
//! positions are in use spent 99,000 more, and the pool's settings move it by tens of thousands.
//! Measure a listing's figures on its pool as it stands, and again when its settings change, and
//! name the least seen: the figures are charges, never over what a first fill in a fresh block
//! spends. They are not limits. A size sampled inside custody fills through the route where
//! another fill of the block takes the pool's balance first (the front routes what custody cannot
//! pay), at several times the gas, so a solver's gas limit on any listing with a credit mode must
//! cover the route's figure; the next poll samples the pool as that fill left it, and the size is
//! then served as routed, at the route's figure.
//! In mode 3 sizes its custody fills whole route too, drawing nothing at the lender: name the
//! route's figures there from a routed fill its custody covers whole, so that no size is charged
//! above its fill. The plan's
//! `PLAN_ONLY` answer is the deployed build's: on an earlier build bit 253 is part of the
//! tip, a listing with a tip cap refuses every plan read, and one without answers a routed size
//! untagged, the door's own output, which would be quoted as custody. Allow-list only
//! implementations that have it.
//!
//! A listing bound to a guarded source is not served on Ethereum: there sources are price
//! contracts, and no lane holds a replaced print.
//!
//! An update that carries its desk's firm state (the pair's firm word, slot `0x200 + i`) is
//! accepted, and a streamed fill never reads that word. Signed firm quotes, which a taker fills
//! at the main contract's `fillQuote`, are not served by this integration: no door has a firm
//! entry.
//!
//! # The makers served
//!
//! Anyone can reserve a listing and post quotes to it, so a listing is served only where its
//! maker's desk contract is approved: one of [`EfficientPropFeedBuilder::with_approved_desks`]'s,
//! or of the list read from [`EfficientPropFeedBuilder::with_approved_desks_url`] while that
//! read is fresh (ten minutes; past it the builder's desks rule less those the list left out, so
//! a URL that fails brings no desk in). With neither, nothing is served. Without a list URL, the
//! desks given to the builder are the whole set, and they rule. An approved desk's listings are
//! found from the front's slot map, whatever ids others reserve: a feed serves from its third poll
//! after a start, and from the second poll after a listing is bound or a desk approved later. A
//! poll reads the words of eight desks at most, in turn, so with more approved a new listing waits
//! for its desk's turn first: three hundred desks take 38 polls to go round. Every listing known
//! has its `doorView` read on every poll all the same. The approved desks' ids are searched for
//! between polls, 16,384 of the front's desk ids at a time, while the desks found are served. An
//! approved address of no desk is logged once. A listing's door is the factory's CREATE2
//! child at the listing's id under the code hash the factory answers, and must name this front and
//! that listing; its desk contract is the front's CREATE2 child at its desk id, which the front's
//! `deskCellOf` must confirm. Anyone may open a listing's door (`open`), and the door is the same
//! code for every listing, so a door cannot be a hostile one: what a listing's operator and maker
//! choose is its tokens, its price source and its asset module, and each is served only as the
//! caller allows (the book configuration's tokens,
//! [`EfficientPropFeedBuilder::approved_price_sources`], and the listings named with their gas,
//! below). A second maker listing a pair whose price source is approved and whose tokens are known
//! is served once its desk contract is approved, where its listing is no stock listing and has a
//! measured or named gas figure.
//!
//! # Stock listings
//!
//! A listing of an asset-module pair (`doorView`'s pair word bit 15: a stock token) runs its
//! module's rules inside every quote and every fill (`PropAMMFront._asset`): the session its
//! print was made in must be one the listing allows and no older than that session's longest, a
//! quiet window runs from each session's start, and a halt, a latch, a jump the operator has not
//! acknowledged, a multiplier that moved, an issuer's pause and the 15 minutes before a scheduled
//! switch each refuse the fill (`PropAMMStockRules.check`). A refused size is refused by the
//! door's `quote` too, at the block asked, so a closed market shows as a side with no sample and
//! the listing publishes no book: it is never priced from a print the fill would not take. The
//! samples are the door's answers at the blocks the fill can land in (on Ethereum the next block
//! and, where the word carries, the one after), so a refusal that starts with the clock inside a
//! book's life shows in them.
//!
//! The rules read the token itself (its multiplier, its switch time, its pause), each read given
//! up to 28,000 gas, so such a fill spends what its token's code spends, which no class figure
//! holds. A stock listing is therefore served only where the caller named it with its gas
//! ([`EfficientPropFeedBuilder::credit_listing`]): in a credit mode as any credit listing, and in
//! none at that figure's custody pair. One not named is left out. A SESSION
//! listing with a closed phase, which fills from an aged print inside a wider band while its
//! market is closed, is not served in either phase.
//!
//! The door fills an input whole or refuses it, so what the state hands a solver, a side's limit
//! or the most it fills of a larger amount, is 100 parts per million under the largest size the
//! door quoted: a split leg sized to it is still filled once the shares are rounded, where the leg
//! is at least 0.03% of the route for each other leg of the split. The last leg takes what the
//! others leave, so it collects the rounding of each. No margin covers a later hop. It is sent
//! whatever the hop before it paid, and where that takes it past the largest size the door refuses
//! it and the whole route reverts. A side quoted at one size alone is left out.
//!
//! Two cases the samples do not cover, both bounded by the route's minimum output:
//! - the map's time is its slot's start. Where that slot is missed after the poll and the update
//!   lands in a later block, the door reads the later block's time, and a word that ages pays less
//!   there than the book;
//! - a carried side is sampled at the block after under the next block's state. A fresh update of
//!   the maker landing in the block after replaces the carried word, and the door then pays that
//!   update's price.
//!
//! The doors are filled only through their push swap: tycho-execution's `PropAMMExecutor` on
//! Ethereum, as on Base the one the chain's other `IPropAMM` venues use, and Ethereum's
//! `PropAMMFallbackRouter` after its quote of the door, each send the input to the door and call
//! `swap(…, block.timestamp)`. A book is never filled any other way.
//!
//! A book holds no route to the block it was read for. A route priced from it that lands in a
//! block without the maker's update ahead of it (a block of a builder that does not carry the
//! maker's updates, a block the update missed, or a block past the side's life) is refused by the
//! door, the whole route reverts, and the taker pays its gas. Only the next block's updates are in
//! the map; the books show no other block.
//!
//! A listing's tip cap reads as on Base, and a stored cap of zero is none.
//!
//! # On BNB Chain
//!
//! BNB Chain reads the doors as Ethereum does. A maker's update lands only in a block whose
//! builder carries it through the BAP-710 block door, so each poll reads the doors at the next
//! block under that block's state map, by the slot rule above, and the rules of On Ethereum on
//! which listings are served, credit and stock listings among them, hold there too. No fill was
//! measured on BNB Chain: as on Base, a listing is served only where its gas is named (see
//! [Gas](#gas)). Its listings are sent direct, and the fallback router is refused: its figures are
//! Ethereum's. The chain's base fee is zero, so a swap's whole gas price is its tip: a listing
//! whose tip cap is under the node's gas price, read at every poll, refuses every swap sent at that
//! price and is not served ([`EfficientPropFeedBuilder::min_tip_cap_wei`]). What differs most is
//! the clock.
//!
//! A block lands every 450 ms. Its header names its milliseconds (`milliTimestamp`, or the low
//! eight bytes of its `mixHash` where they are under a second), and its `timestamp` is its second.
//! A front there runs mode 0, the block's second, or mode 3, the BEP-706 millisecond precompile
//! `0x70`, as the deployed front does. The precompile answers on mainnet: at block 138,192,547 (8
//! Dec 2026) it answered the header's `milliTimestamp`, though `0x70` holds no code. So a front in
//! mode 3 reads each block's own milliseconds. Each poll asks the precompile at the head as the
//! front does, with `timestampMs()`. As a public node answered at block 138,205,385 (8 Dec 2026),
//! under an `eth_call`'s block override a BNB Chain node takes the override's `prevRandao` as the
//! block's millisecond remainder (BEP-520, BEP-706), refuses one of 1000 or more (error -32602,
//! `block override "prevRandao" on BSC carries the millisecond remainder of the block timestamp
//! (BEP-520/BEP-706) and must be less than 1000`), and answers the override's second plus that
//! remainder, zero where the override sets none. It ignores a state override of `0x70`'s code
//! (read from a public node at block 138,192,547). So each call under an override sets
//! `prevRandao` to the sub-second of the block it samples, and reads the precompile before the
//! doors: a node answering there another time than the one set fails the poll. A head at which
//! the precompile reads other milliseconds than its header names serves nothing (outcome
//! `clock_unknown` of `efficient_prop_polls_total`), and a precompile answer that is not a time
//! in the head's second, nothing included, fails the poll. A front on any other clock ends the
//! feed.
//!
//! A map names its block (`blockNumber`) and no slot, and only a map for the block after the
//! node's latest is used. The sample holds for a next block made 450 ms after the head; a later
//! one (a validator that missed its turn) is read by the front at a later millisecond than the
//! one sampled, and a route priced from the book may revert on its minimum there. Where the front
//! reads the precompile, the doors are asked at the next block at the head's milliseconds and
//! 450 ms, and
//! at the block after at 900 ms for the listings that carry: the front reads those very
//! milliseconds there. Where it reads the block's second, the next block falls in the head's
//! second or the one after, so the doors are asked at the next block under each of those seconds,
//! and at the block after under each for the listings that carry. A size is sampled at the least
//! the door answers across them, and a size whose path (custody or route) differs between two of
//! them is not quoted. A side lives until the head's milliseconds and 450 ms, or 900 ms where it
//! lives through the block after, less the landing allowance (100 ms by default,
//! [`EfficientPropFeedBuilder::landing_allowance`]): a route must reach the BAP-710 block door's
//! builder before it seals the block. A side is served only where 50 ms of that remain, so a poll
//! serves the next block alone only where it answers within about 300 ms of the head. Such a side
//! is served until 350 ms after the head, so a solver taking it at its last moment has the landing
//! allowance, about 100 ms, to reach the builder before the block seals; no taker's route was
//! measured against it. A
//! route that misses its block lands without the maker's update and the door refuses it
//! (`NoWord`): a bundle costs nothing, a public transaction its gas. A node whose latest block is
//! more than a second and the lag allowance (4 s) behind the poll's start has stalled.
//!
//! Both the 450 ms and the host's clock time a side's life, so both are checked. Each poll reads
//! the head's parent's header beside the head's, and serves nothing where the head's header names
//! no milliseconds, or its parent, of the hash the head names, is not 450 ms before it: after a
//! hard fork that shortens the chain's blocks, the next block would seal before a side timed by
//! 450 ms ends. A head later than that (a validator that missed its turn) serves nothing for that
//! head alone. A side is served until its life's end on the host's clock, so a host clock 100 ms
//! behind the chain's, the landing allowance, serves a side past its block's seal: a poll whose
//! host clock reads earlier than the head's milliseconds when it ends serves nothing. A host
//! clock behind by less than the head's age at the poll's end goes unseen, so keep the host's
//! clock synchronised. Each condition logs a warning at the first poll that finds it, and its
//! polls count under the outcomes `off_cadence` and `clock_behind` of
//! `efficient_prop_polls_total`.
//!
//! The front on BNB Chain is [`EfficientPropDeployment::bnb`], whose
//! [`EfficientPropFeedBuilder::bnb`] approves no price source. tycho-execution runs no deployed
//! `PropAMMExecutor` on BNB Chain, Arbitrum or Robinhood yet (pending deployment and
//! `executor_addresses.json` entries), so books there are simulated and cannot be encoded until
//! configured. The path runs in this module's offline tests.
//!
//! # The front's build
//!
//! On Ethereum and BNB Chain the integration reads one build of the front: the one whose desk
//! contracts have the creation code hash `PropAMMDeskCode.HASH`. A deployment naming any other is
//! refused when the feed is built, by that hash. On Base, Arbitrum and Robinhood the hash is the
//! deployment's own setting ([`EfficientPropDeployment::cell_codehash`]), any 32 bytes but zero:
//! a front whose desks use another storage layout needs a release of this crate, whatever the
//! hash says. On every chain each poll holds the front's own `CELL_CODEHASH` to the hash
//! configured (see below), which a front fixes at its birth and keeps across its upgrades. The
//! front's `doorView` answers 25 words, the last the listing's step base,
//! and any other length ends the feed. A builder desk contract's quote word holds its carry at bit
//! 63 and its firm state at bit 252 (`slots.rs`), and the next block's walk is read from the quote
//! word the state map writes.
//!
//! # What this integration depends on
//!
//! On Ethereum and BNB Chain the quote contract's layout is configured
//! ([`EfficientPropDeployment::quote_layout`]), and the only one read is `"builder"`, the layout on
//! both described above; any other value, or none, is refused when the feed is built. On Base,
//! Arbitrum and Robinhood the setting is refused if given: their storage-lane path samples the
//! doors and reads no quote contract (its layout there is not read).
//!
//! Each poll reads the front proxy's EIP-1967 implementation slot, at the latest block and again
//! at the block every door is read at, and ends the feed when it holds an implementation outside
//! the configured allow-list: an upgrade the integration was not checked against may change what a
//! door's quote means. The listing records' settings, controls, session and source words are read
//! from the front's storage at their layout in those implementations.
//!
//! So is the slot map the listings are found from. A listing bound to an approved desk is found
//! because the front writes it into its desk's word whenever it binds the two, which no view of
//! the front states: an implementation goes on the allow-list only once it is checked to do so. A
//! front build that binds another way needs a new release of this source, and until then the
//! allow-list ends the feed on it. Nothing is served on the map's word alone.
//!
//! The factory and the front are
//! configured by the caller ([`EfficientPropDeployment`]), with the desk contract creation code
//! hash. [`EfficientPropDeployment::ethereum`] and [`EfficientPropDeployment::bnb`] hold those
//! chains' front, factory and implementations, and [`EfficientPropFeedBuilder::ethereum`] and
//! [`EfficientPropFeedBuilder::bnb`] build on them, so a caller sets a node, a state URL, its
//! approved desks and price sources and the gas of any listing this crate has no figure for
//! ([Gas](#gas)), and on Ethereum sends the listings
//! direct ([`EfficientPropFeedBuilder::without_fallback_router`]: the default there, the fallback
//! router, does not build yet, see [On Ethereum](#on-ethereum)). Each preset builds for its own
//! chain alone and pins the runtime code hash of each implementation it names
//! ([`EfficientPropFeedBuilder::with_implementation_code_hashes`]): the first poll reads the code
//! and ends the feed on any other. Base, Arbitrum and Robinhood have no preset: a caller names
//! the chain's whole deployment to [`EfficientPropFeedBuilder::new`], which with no code hash
//! pinned checks the implementation by its address alone. The feed checks that the factory serves
//! that front and that the front's `CELL_CODEHASH` is the configured one: a mismatch ends the
//! feed, so nothing is listed that cannot be simulated.

use alloy::primitives::{address, b256, Address, B256};
use tycho_common::Bytes;

mod desks;
mod feed;
mod finder;
mod ladder;
mod overrides;
mod reader;
mod slots;
pub mod state;
mod telemetry;
mod walk;

pub use feed::{EfficientPropFeed, EfficientPropFeedBuilder};
pub use state::{CreditGas, DirectionGas, EfficientPropState, PairPlace, PricedBlock};

/// Protocol system of the components sent direct to their doors, which tycho-execution keys the
/// generic pAMM encoder on: every listing on Base, BNB Chain, Arbitrum and Robinhood, a listing
/// with a credit mode on Ethereum, and every listing of a feed built `without_fallback_router()`.
pub const PROTOCOL_SYSTEM: &str = "pamm:efficient_prop";

/// The protocol system of components whose swaps settle through Tycho's `PropAMMFallbackRouter`,
/// which quotes the listing door in the block the swap lands in and runs a solver-named fallback
/// pool where the door quotes less or cannot fill. An Ethereum feed carries it instead of
/// [`PROTOCOL_SYSTEM`] by default, on every listing but one with a credit mode.
pub const FALLBACK_PROTOCOL_SYSTEM: &str = "fallback:pamm:efficient_prop";

/// Component type stamped on every listing this integration emits.
pub(crate) const PROTOCOL_TYPE: &str = "efficient_prop_listing";

/// Static attribute naming the listing door a swap goes to, which the encoder packs into the swap.
pub const PAMM_ADDRESS_ATTRIBUTE: &str = "pamm_address";

/// Static attribute holding the listing's taker tip cap, wei per gas above the base fee,
/// big-endian: a swap sent with a higher priority fee reverts. Absent where the listing has no cap.
pub const TIP_CAP_WEI_ATTRIBUTE: &str = "tip_cap_wei";

/// Static attribute holding the first block the book's quotes fill in, big-endian, on a chain
/// whose makers' updates land in a builder's block (Ethereum and BNB Chain): the block after the
/// one the book was read at. A swap landing in an earlier block, or after the side's
/// `*_valid_until_ms`, reverts or fills at another price.
pub const VALID_FROM_BLOCK_ATTRIBUTE: &str = "valid_from_block";

/// Static attribute holding the Unix time in milliseconds, big-endian, from which the state
/// refuses the bid (a sale of the base): the end of the last block the side was sampled for, less
/// the landing allowance. Absent where the side quotes for as long as the book is served.
pub const BID_VALID_UNTIL_MS_ATTRIBUTE: &str = "bid_valid_until_ms";

/// The same for the ask (a purchase of the base): see [`BID_VALID_UNTIL_MS_ATTRIBUTE`].
pub const ASK_VALID_UNTIL_MS_ATTRIBUTE: &str = "ask_valid_until_ms";

/// Static attribute holding what a fill the listing's pool pays from its custody is measured to
/// cost its transaction (on Base and BNB Chain, what its named gas says it costs), big-endian, in
/// the terms of a swap's charge (beside what tycho-execution's gas estimator adds): the dearer
/// direction's. Sent direct it is that direction's charge; through the fallback router it is the
/// door's branch at the least, which the charge there, the cheaper branch's, is about 49,000 to
/// 128,000 under. Absent on a listing with a credit mode sent direct, whose routed fills cost
/// several times that, and through the fallback router for a listing with no figure of its own. See
/// the module doc, Gas.
pub const EXPECTED_GAS_ATTRIBUTE: &str = "expected_gas";

/// Static attribute holding what one swap's call adds to a transaction's gas limit, big-endian: the
/// dearest fill the listing has a figure for, before refunds, 19,200 for a receiver holding none of
/// the output, and 25% on top of both. An addition for the swap's call, not the transaction's
/// limit. On a listing with a credit mode it is sized from the dearest fill measured on the
/// listing or through its pool's lenders, and absent where its gas names none, whether its book
/// serves a routed size or
/// its custody sizes alone. Absent too through the fallback router for a listing with no figure of
/// its own, and it never covers the pool a solver falls back on. See the module doc, Gas.
pub const GAS_LIMIT_ADDITION_ATTRIBUTE: &str = "gas_limit_addition";

/// The one quote contract layout this integration reads: see
/// [`EfficientPropDeployment::quote_layout`].
pub const QUOTE_LAYOUT_BUILDER: &str = "builder";

/// One PropAMM front and the listing-door factory that opens doors onto it, on the chain of the
/// feed's [`BookFeedConfig`](crate::book::BookFeedConfig).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EfficientPropDeployment {
    /// The layout of the quote contract the makers' updates write, on Ethereum and BNB Chain,
    /// where the feed reads it: required there and only [`QUOTE_LAYOUT_BUILDER`], the layout on
    /// both (one desk contract a maker, a pair of words a listing). Any other value is refused
    /// when the feed is built. Unset on Base, Arbitrum and Robinhood, and refused if set: their
    /// storage-lane path samples the doors and reads no quote contract, whose layout there is not
    /// read.
    pub quote_layout: Option<String>,
    /// The front's proxy.
    pub front: Bytes,
    /// The listing-door factory, whose `FRONT` must be `front`.
    pub factory: Bytes,
    /// The creation code hash of the desk contracts, which the front's `CELL_CODEHASH` names: a
    /// desk contract is the front's CREATE2 child at salt `(1 << 252) | desk` under it. Required
    /// on every chain: unset, the feed does not build, and a front answering another ends it.
    /// On Ethereum and BNB Chain it must be the builder desks' (`PropAMMDeskCode.HASH`), and a
    /// front of another build is refused when the feed is built. On Base, Arbitrum and Robinhood
    /// it is any 32 bytes but zero: a front whose desks use another storage layout needs a
    /// release of this crate, whatever the hash says. A listing is served only where its desk
    /// contract is approved, and on Ethereum and BNB Chain the hash also places the quote the
    /// next block's map writes. The doors' creation code hash is read from `factory` by default
    /// and may optionally be pinned on the builder with
    /// [`EfficientPropFeedBuilder::with_door_code_hash`].
    pub cell_codehash: Option<Bytes>,
    /// The front implementations this integration was checked against. A poll that finds the
    /// proxy on any other ends the feed.
    pub implementations: Vec<Bytes>,
}

/// The creation code hash of the desk contracts of the front this integration reads, on a chain
/// whose builders land makers' updates (`PropAMMDeskCode.HASH`): Ethereum and BNB Chain.
pub(super) const BUILDER_DESK_CODEHASH: B256 =
    b256!("531dbe74be7f7326b30d9d2bf030853193a26aadf59185a30b26f4a3c17a9e07");

/// The `PropAMMFront` proxy, at one address on Ethereum and BNB Chain.
pub(super) const PROPAMM_FRONT: Address = address!("0000000000aA12e24c43369A03A4b916D3Cd7CED");

/// The listing-door factory on Ethereum.
pub(super) const ETHEREUM_FACTORY: Address = address!("96aff8335B2Ad024557885e76338A519DE788e95");
/// The front's implementations on Ethereum this integration was checked against, each with its
/// runtime code hash, which [`EfficientPropFeedBuilder::with_implementation_code_hashes`] pins.
/// A feed runs through an upgrade of the front where the next implementation is named here
/// beside the running one ahead of it: one more entry.
pub(super) const ETHEREUM_IMPLEMENTATIONS: &[(Address, B256)] = &[(
    address!("846F1436b049bbA0631B8CE17F9FDb7d47468a26"),
    b256!("bc9a2a3b2eb0e4d085c64e29f336ad9d5efc26434400d23cbdba5c05077993cf"),
)];
/// The same two on BNB Chain, with two implementations: the second replaces the first.
pub(super) const BNB_FACTORY: Address = address!("96aff8335B2Ad024557885e76338A519DE788e95");
pub(super) const BNB_IMPLEMENTATIONS: &[(Address, B256)] = &[
    (
        address!("B375Cd472B8a13Ef11446F5b28D4fE7723C204a3"),
        b256!("a9a805ee7e6aebb3c8ad7da45b4c65f26c3da58ace6cf7eee05f66175a6bee91"),
    ),
    (
        address!("b7F96016603788C16ed05E580B7c32B98a9e0ae5"),
        b256!("5e13aa46e522ffd99d61110f3a98a0543b7220308cd1e4a47059c3dad0d76c98"),
    ),
];

impl EfficientPropDeployment {
    /// The front on Ethereum: its proxy, its listing-door factory, the implementations this
    /// integration was checked against, the quote layout [`QUOTE_LAYOUT_BUILDER`] and the builder
    /// desk contracts' code hash.
    ///
    /// The feed still checks each of them against the chain: the factory's `FRONT`, the front's
    /// `CELL_CODEHASH`, and at every poll the implementation the proxy runs, so after an upgrade
    /// of the front a feed built from this ends rather than quote an implementation it was not
    /// checked against, unless its release already names the new one.
    pub fn ethereum() -> Self {
        Self::builder_chain(ETHEREUM_FACTORY, ETHEREUM_IMPLEMENTATIONS)
    }

    /// The same on BNB Chain, as on Ethereum: each maker's quote reaches a block in an update
    /// ahead of the fills that read it. It names two implementations, the second the one that
    /// replaces the first, so a feed built from it runs on when the front changes to it.
    pub fn bnb() -> Self {
        Self::builder_chain(BNB_FACTORY, BNB_IMPLEMENTATIONS)
    }

    /// The front of a chain whose builders land the makers' updates, behind `factory` and on
    /// any of `implementations`.
    fn builder_chain(factory: Address, implementations: &[(Address, B256)]) -> Self {
        Self {
            quote_layout: Some(QUOTE_LAYOUT_BUILDER.to_string()),
            front: Bytes::from(PROPAMM_FRONT.0.to_vec()),
            factory: Bytes::from(factory.0.to_vec()),
            cell_codehash: Some(Bytes::from(BUILDER_DESK_CODEHASH.0.to_vec())),
            implementations: implementations
                .iter()
                .map(|(implementation, _)| Bytes::from(implementation.0.to_vec()))
                .collect(),
        }
    }
}

#[cfg(test)]
mod test_support;

#[cfg(test)]
mod tests {
    use alloy::primitives::address;
    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::{
        models::{protocol::ProtocolComponent, token::Token, Chain},
        Bytes,
    };
    use tycho_execution::encoding::{
        evm::{
            gas_estimator, EFFICIENT_PROP_PROTOCOL_SYSTEM, FALLBACK_PREFIX, PAMM_ADDRESS_ATTRIBUTE,
        },
        models::{Solution, Strategy, Swap},
    };

    /// tycho-execution keys the generic pAMM encoder on the protocol system and reads the door
    /// from the attribute, keeping its own copy of each; this holds the two crates to one
    /// spelling.
    #[test]
    fn the_component_carries_the_names_the_encoder_reads() {
        assert_eq!(super::PROTOCOL_SYSTEM, EFFICIENT_PROP_PROTOCOL_SYSTEM);
        assert_eq!(super::PAMM_ADDRESS_ATTRIBUTE, PAMM_ADDRESS_ATTRIBUTE);
    }

    /// tycho-execution resolves a `fallback:` system with no entry of its own to the generic
    /// fallback encoder, so the fallback system is that prefix before the listings' own.
    #[test]
    fn the_fallback_system_is_the_fallback_prefix_before_the_listings_own() {
        assert_eq!(
            super::FALLBACK_PROTOCOL_SYSTEM,
            format!("{FALLBACK_PREFIX}{EFFICIENT_PROP_PROTOCOL_SYSTEM}")
        );
    }

    /// A fallback component's swap is charged
    /// [`FALLBACK_SWAP_GAS`](super::state::FALLBACK_SWAP_GAS) and whatever tycho-execution's gas
    /// estimator adds for the fallback router: what it charges the same swap through the router
    /// beyond sending it direct, for the fallback pool the swap's `user_data` names. On each kind
    /// of pool measured, the two are never over the least fill measured falling back on it
    /// (`state.rs`, [`FALLBACK_SWAP_GAS`](super::state::FALLBACK_SWAP_GAS)), which already holds
    /// the router's own work and its quotes: 90,445 on a Uniswap V2 pair, 105,181 on a V3 pool.
    /// An estimator that adds more for a `fallback:` component, as a budget for the router's quote
    /// of the fallback pool does, fails here until the charge is stated less it.
    #[rstest]
    #[case::a_uniswap_v2_pair(
        r#"{"fallback_protocol":"uniswap_v2","pair":"0xB4e16d0168e52d35CaCD2c6185b44281Ec28C9Dc","fee_bps":30}"#,
        90_445
    )]
    #[case::a_uniswap_v3_pool(
        r#"{"fallback_protocol":"uniswap_v3","pool":"0x88e6A0c2dDD26FEEb64F039a2c41296FcB3f5640"}"#,
        105_181
    )]
    fn a_fallback_swap_is_never_charged_above_the_branch_it_falls_back_on(
        #[case] user_data: &str,
        #[case] least_measured: u32,
    ) {
        let token = |address: Bytes, symbol: &str, decimals: u32| {
            Token::new(&address, symbol, decimals, 0, &[Some(10_000)], Chain::Ethereum, 100)
        };
        let (weth, usdc) = (
            token(
                Bytes::from(address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2").as_slice()),
                "WETH",
                18,
            ),
            token(
                Bytes::from(address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").as_slice()),
                "USDC",
                6,
            ),
        );
        let estimated = |protocol_system: &str| {
            let swap = Swap::new(
                ProtocolComponent {
                    protocol_system: protocol_system.to_string(),
                    ..Default::default()
                },
                weth.clone(),
                usdc.clone(),
                BigUint::from(super::state::FALLBACK_SWAP_GAS),
            )
            .with_user_data(Bytes::from(user_data.as_bytes()));
            let solution = Solution::new(
                Bytes::from([0x00; 20]),
                Bytes::from([0x00; 20]),
                weth.address.clone(),
                usdc.address.clone(),
                BigUint::from(1u8),
                BigUint::ZERO,
                BigUint::ZERO,
                vec![swap],
            );
            gas_estimator::estimate_gas_usage(&solution, Strategy::Single)
        };
        let router = estimated(super::FALLBACK_PROTOCOL_SYSTEM) - estimated(super::PROTOCOL_SYSTEM);

        let charged = router.clone() + super::state::FALLBACK_SWAP_GAS;
        assert!(
            charged <= BigUint::from(least_measured),
            "a fallback swap is charged {charged}, the estimator adding {router} for the router, \
             above the {least_measured} its branch was measured at"
        );
    }
}
