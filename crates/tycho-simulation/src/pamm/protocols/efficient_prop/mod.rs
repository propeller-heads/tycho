//! Efficient PropAMM listings on Base, Arbitrum, Robinhood, Ethereum and BNB Chain, each reached
//! through its own listing door: one `IPropAMM` contract per listing, which forwards to the
//! listing's named fill on the PropAMM front. What follows describes storage-lane chains (Base,
//! with 200 ms `clockMode == 2` via BaseTime; Arbitrum and Robinhood, with whole-second
//! `clockMode == 0`); Ethereum reads the doors another way (see [On Ethereum](#on-ethereum)), and
//! BNB Chain as Ethereum does (see [On BNB Chain](#on-bnb-chain)).
//!
//! On every chain a listing is served only where its maker's desk contract is approved
//! ([`EfficientPropFeedBuilder::with_approved_desks`]), and each swap sent direct is charged a
//! fixed gas figure by what pays its fill (see [Gas](#gas)). A new pool, pair, lender, price source
//! or safety hook, and an upgrade of the front, change none of a feed's settings, as long as the
//! feed was given both tokens of the pair (see [What this integration depends
//! on](#what-this-integration-depends-on)).
//!
//! The front prices every listing on chain from what its operator last posted, so the feed does not
//! model the front: it reads each door's own `quote` over JSON-RPC, at a ladder of input sizes,
//! and publishes one book per door priced from those samples. Each component carries the
//! door in its `pamm_address` static attribute, which tycho-execution's generic
//! `PropAMMSwapEncoder` packs for `PropAMMExecutor`: the router sends the input to the door, then
//! calls `swap(tokenIn, tokenOut, amountIn, 0, receiver, block.timestamp)`. The door takes push
//! payment (it sends the input on to the listing's pool and calls the front's paid entry), a
//! `minAmountOut` of zero is accepted (the router enforces the user's), and a fill is all or
//! nothing. The `pool_address` static attribute names the pool that pays the door's fills (see
//! [Fills between polls](#fills-between-polls)).
//!
//! # Finding the doors
//!
//! A door is created by the listing-door factory at the CREATE2 address of its listing id, and
//! anyone may open one. Anyone may reserve listing ids too, so no poll walks them. The front keeps
//! a slot map, the listing last bound at each word index of each desk, and a poll reads the words
//! of the approved desks alone (`finder.rs`). Each listing those words name has its `doorView` read
//! by every poll after, which alone says whether it is live and whose it is. The poll computes each
//! door's address itself from the factory and the door code hash the factory answers
//! (`DOOR_CODEHASH`, read in the same request). Code found there is that door code, created by that
//! factory. A listing is served once its door has code that names the configured front and that
//! listing.
//!
//! # Pricing
//!
//! Every read of one poll is pinned to one block: the block of the first request, which reads the
//! listings and the chain. For each door and side the feed asks `quoteFillable` for the most the
//! listing fills now, then `quote` at that size and at halvings of it
//! ([`EfficientPropFeedBuilder::rungs`] sizes in all), and below those at quarterings down to one
//! ten-thousandth over the listing's least fill, and at that size itself: a split leg planned there
//! and rounded down still fills. The least fill is read from the listing's settings in the front's
//! storage (of the quote token: the ask's input, and for the bid the input that pays it at the full
//! fill's average price). Each side is also asked at the end of every level of its ladder its walk
//! reaches (`walk.rs`): a quote states each side's total, a first tier at the side's offset and up
//! to 16 equal rungs, each a step further (the step's unit the listing's step base, `doorView`'s
//! last word), net of what the side paid since the reference its maker signed (the side's board
//! word). Between two level ends the door's output is one line floored once, so the book quotes
//! within a unit of the door at every size from its least sample to the most it fills; on a listing
//! reading no print and with no credit mode, where the front's own walk of the side pays exactly
//! what the door quoted at every sample, the state quotes that walk between them, to the unit. The
//! level ends are sizes, never prices: a quote read wrong moves a sample, never a quote above the
//! door's. A credit listing is sampled at each eighth of the most a side fills too. A size the door
//! refuses (a revert: under the listing's minimum, past its depth, a stale word) is no sample,
//! never a zero price. The state quotes exactly at a sampled size, along the chord between two
//! neighbouring samples rounded down, for 16 units of input less than the amount, and refuses sizes
//! below the smallest sample or above the largest. The front takes the input of each level it
//! finishes rounded up, 16 of them at most between two samples, so that chord is a lower bound on
//! the fill wherever the output is otherwise concave in the input, as the front's rung ladder and
//! its per-fill fee make it; where the samples show otherwise by more than the door's roundings of
//! each output and each level's input explain, the state quotes the smaller sample's output for
//! that stretch instead.
//!
//! A listing's levels do not age within a book's life: its word prices the same at every block, and
//! a maker's bucket only refills. Each size is sampled in the same pinned call at the block, and
//! under a block override (`eth_call`'s fourth parameter) at the last block before the book's life
//! ends, keeping the least, and a size refused at either is not quoted. A SESSION listing's closed
//! phase holds each level to a band that only widens as its print ages, so a quote there does not
//! fall with the clock (see below). A tied listing, whose quotes may rise and fall within a life,
//! is not served (see below). A listing reading a guarded source, whose quotes rise once its lane's
//! hold ends, is sampled through the hold as well (see below), and a listing that reads a price
//! print is also asked, in the same call, at the last block of each second of the life (see below).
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
//! A listing that reads a price print fills at its source's answer. Approving a desk covers the
//! sources its listings read: [`EfficientPropFeedBuilder::approved_price_sources`], which names
//! none by default, narrows them, and says what a hostile source or token could do between a quote
//! and its fill.
//!
//! A fill through a source registered unguarded (its registration's guard bit clear) reads its
//! lane's kept print, the last valid print anyone posted; a guarded source answers each side the
//! worst print its lane held over its hold instead (see below). An unguarded source binds no tied
//! listing, so its print only bounds a fill: it caps each of the maker's signed levels in the
//! pool's favour, may refuse the fill, and sets the fee the pool pays. A post landing between a
//! poll's read and a fill can so move the fill from the book's quote, never to better for the taker
//! than the maker's signed levels.
//!
//! A listing's pool may have a compliance hook, which a fill asks and the door's quote does not.
//! One of the full type whose mask names a swap's caller or its recipient may refuse a fill priced
//! from the book, so a listing is served only on a pool read to have none. Every poll that asks a
//! door its quotes asks its pool `poolCodeVersion()` and `complianceConfig()` beside them, at the
//! same block. A listing is left out where either view fails or answers anything but its own words,
//! and where the pool is of a version other than 5 and those the caller names to be read as 5
//! ([`EfficientPropFeedBuilder::pool_versions_read_as_5`]); the poll does not fail, and every other
//! listing keeps its book. A compliance hook that screens other actions alone, and one that is a
//! list of depositors, is asked by no swap, and its pool is served.
//!
//! On an open pool the operator's change of that hook waits the pool's delay, and only the pool's
//! guardian may tighten it at once. The listing leaves the books at the first poll that reads the
//! change (on Ethereum and BNB Chain, the first at a head that holds it), and is served again at
//! the first that reads the hook gone. A route sent in between may revert.
//!
//! A pool's safety hooks ask for no setting. The pool asks each for its limit inside the view the
//! door's quote rests on, so a door whose pool has a tripped hook, or is paused, quotes nothing,
//! and a size over a hook's limit is no sample. One exception: where the pool owes a token at its
//! lender, a listing of credit mode 1 or 2 still quotes the fills that repay it. A fill may still
//! revert after a good quote where a hook tripped, or its limit was used up, after the read, and
//! where a hook refuses in the fill what its view allows: a loss past its own hard limit, a floor
//! it holds under the pool's own tokens, a drawdown stop set to revert. Such a hook's door goes on
//! quoting what it refuses. So may the door of a stopped pool, which can refuse a repayment priced
//! too far from the print. Each such fill costs the taker a reverted transaction, never funds.
//!
//! A listing of credit mode 1 or 2 fills an input past its pool's custody whole through the pool's
//! credit route, at the pool's own preview, which may pay less than a smaller input, so a chord
//! across that step could quote more than the door fills, and a fill there costs several times a
//! custody fill. Each of its sizes is asked of the front's plan (`quoteFrom` with `PLAN_ONLY`),
//! with the door's quote of those that decide in the same call, which tags it custody or route; a
//! size whose path differs between two moments of its life is not quoted, and the state
//! quotes nothing between the largest custody size and the least routed one, each charged its own
//! path's gas. On Base a routed size's output is the pool's preview of the front's own planned
//! price; the route adds refusals (a pause, a debt cap, a rate ceiling the lender's accrual nears),
//! which the later moments show where the clock alone brings them. Where the pool's operator or
//! guardian has shut its direct lane, every size is routed, also one the pool's own tokens pay.
//! More is under [On Ethereum](#on-ethereum). A listing of mode 3, which also routes what its
//! pool's custody holds, is not served.
//!
//! A SESSION listing is served in both of its phases. While its print is fresh it fills as a PRINT
//! listing does. In its closed phase, as over a night or a weekend, the front fills on the old
//! print again: the maker's word prices the fill, held to a band around that print that widens with
//! the print's age up to a ceiling, and each side has a size cap of its own. The closed phase
//! begins once the print is past its source's window and `closedAfter` old (seconds, bits 0-15 of
//! the session word: record word 13 of the front's storage, read with its settings at the read's
//! block). Between the phases the door refuses every size, so the side has no quote. A listing is
//! left out where the node does not answer its session word, and where a nonzero `closedAfter` is
//! less than two seconds over the listing's maximum print age: the feed samples a print's life once
//! a second, and a shorter gap could pass between two asks. A fresh print ends the closed phase. A
//! route priced in it then fills on that print, and may be paid less than quoted or be refused. A
//! SESSION listing with a zero `closedAfter` has no closed phase and is served as a PRINT listing.
//!
//! A tied listing (its settings word's scopes) is not served: it walks its maker's ladder from its
//! print rather than its word. It is read from the record at the read's block.
//!
//! A listing of a tokenized stock (an asset-module pair, `doorView`'s pair word bit 15) is served
//! as any other. The front asks the pair's asset module inside every quote and every fill. The
//! module refuses while the listing is halted or latched, around a change of the token's
//! multiplier, as at a split, and while a pause it reads for that kind of token is on. While the
//! listing's print is fresh it also refuses outside the trading sessions the listing allows, for
//! the first 30 to 120 seconds of each, and after a price jump its operator has not acknowledged.
//! The door then refuses every size, and a poll reads no quote. Any of these can come between a
//! quote and its fill, which then reverts at the cost of its gas. An issuer can also stop the
//! token's transfers, or block an account, where the module does not read it: the book then stays
//! up while every fill reverts.
//!
//! A listing reading a print from a guarded source is served, sampled through its lane's hold. A
//! guarded source (its registration's guard bit, which the listing's copy of its live source,
//! record word 2, holds beside the source's lane) prices a fill's side at the worst of the prints
//! its lane still holds: a print a post replaced still prices that side for the lane's `HOLD_MS` on
//! the front's clock. So after a post that moved the price, the door quotes that side less within
//! the hold and more once it ends, and a size at the side's output bound (a maker's bucket, the
//! pool's room) is refused from the hold's end. A post the read saw was
//! made at or before the read's block, so its hold ends at most `HOLD_MS` after the read:
//! beside the other samples, under block overrides, each size of both sides is also asked
//! at every block after the read's through the first at or past that, kept at the least, and
//! dropped where the door refuses it at any of them. The lane's `HOLD_MS` (a public immutable of
//! its code: two of the front's clock steps, 400 ms on a lane whose front counts Base's 200 ms
//! blocks) is asked once, before the first read that asks its sizes. Where the lane refused, 2,000
//! ms is sampled, the longest a lane holds. The lane holds on the clock the front
//! reads, as Base's does. A node that refuses or ignores the overrides cannot show the hold, so
//! there a guarded listing is not quoted. A listing reading a print whose live source's copy the
//! node does not answer is left out.
//!
//! # A book's life
//!
//! A poll's books are published when its fetch ends, at most the request timeout after it starts; a
//! published snapshot is served until the next poll replaces it or until it is withdrawn, at most
//! the snapshot's age limit; and a route priced from it then needs time to land, the landing
//! allowance ([`EfficientPropFeedBuilder::landing_allowance`], two seconds by default on Base,
//! Arbitrum and Robinhood). A book's life is all of that, from the later of the wall clock at the
//! poll's start and the read block's time on the front's clock (on Base the block's own
//! milliseconds): eight seconds by default. A word stands 30 s at most, so the builder refuses, on
//! those three chains, a request timeout, an age limit and a landing allowance that come to 30 s or
//! more. A listing fills while its operator's standing word stands: for its life from its maker
//! time, capped by the front (read from the front's `doorView` at the poll's block). Whether its
//! maker's controls still stand is the front's own answer, read at every poll. A listing whose word
//! runs out within the book's life has a life of its own, ending with it: one reading no print is
//! sampled at that life's last block in place of the book's, and one reading a print is served as a
//! side whose print lapses is (below). Either way the side quotes only while a route sent then
//! still lands on that word. A poll that ends too late for its books to be served and land within
//! their life fails. The life can still end sooner when the operator replaces the word; the next
//! poll finds that.
//!
//! A listing that reads a price print (its fence kind PRINT or SESSION, read from its settings
//! word) fills only while the front takes that print: past the print's source window or the
//! listing's maximum age the door refuses every size, a SESSION listing's until its closed phase
//! begins. A book is served only as far as the print it read is taken, no later print assumed. So
//! beside its samples, under block overrides, each side of such a listing is asked
//! whether the door still fills its smallest and its largest sampled size at the last block of each
//! second of the life between the read's block and its last; the samples at the life's end ask it
//! there. The front refuses every size while it refuses the print, so a fill of either size at an
//! ask shows the print taken there, and where the door refuses both at an ask the print's life ends
//! within the book's. One size refused at an ask while the other fills is refused for a reason of
//! its own (the least fill under the listing's minimum as the print moves): the side is served
//! without that size. A node that refuses or ignores the overrides cannot show the print's life, so
//! there every side reading a print is left out. A PRINT listing refuses its print from its lapse
//! on, and a SESSION listing served refuses every size for at least two seconds between its phases,
//! so the asks find a lapse within the life. The side's life ends there, even where a closed phase
//! begins later within the book's.
//!
//! A side whose print lapses within the book's life gets a life of its own, ending with its print
//! (or with its word, where that runs out first). A fourth request asks every size of it at the
//! last ask its print lived through and at every block between that ask and the next, under
//! overrides as the others; the side's life ends after the last of those blocks, run without a gap
//! from that ask, at which the door fills any size, and its samples are the least at the read and
//! at those blocks. The side then quotes, on this process's clock, only until a route sent can
//! still land within that life: its end less the landing allowance and how far the front's clock
//! leads the wall clock (zero where it lags). A side that would quote for less than 200 ms from the
//! poll's end is left out, and so is one whose next ask comes too soon for that, without the fourth
//! request. So a PRINT listing whose print lives four seconds, posted every second, is served at
//! the default settings, each poll's book quoting while a route sent then lands on the print it
//! read. Listings that read no print are not asked, and a side whose print outlives the book's life
//! keeps the book's. A listing reading none is served as well on a word of four seconds, posted
//! every second.
//!
//! A component names what its quotes hold for in static attributes, big-endian integers: on
//! Ethereum and BNB Chain [`VALID_FROM_BLOCK_ATTRIBUTE`], the block after the poll's latest, the
//! first a route sent then lands in, and on every chain
//! [`BID_VALID_UNTIL_MS_ATTRIBUTE`] and [`ASK_VALID_UNTIL_MS_ATTRIBUTE`], the Unix millisecond from
//! which the state refuses that side, where the side has such an end.
//!
//! On Ethereum and BNB Chain each state also names the context its quotes were read in
//! ([`EfficientPropState::priced_block`], a [`PricedBlock`]): the block's number and time as its
//! block override set them, BNB Chain's `prevRandao` where the front reads the millisecond
//! precompile, and the state override of the builder's state map, each pool's doors asked under its
//! own listings' part of it. A consumer that simulates a swap of the book (tycho-integration-test
//! does) runs it there, on the state after the block before, to compare it with the quote: on the
//! mined head alone the door refuses (`NoWord`) or fills at another block's word.
//!
//! # Fills between polls
//!
//! A fill walks the listing's depth, so after another taker's fill the door quotes a larger input
//! further down its ladder, at up to the next rung's offset less, until the next poll reads it: a
//! poll interval (50 ms by default, 100 ms on Ethereum and BNB Chain) and the time the node takes
//! over that poll, or up to the snapshot's age limit while polls fail. The feed watches no fill or
//! post logs, so a book may quote that much over the door in that time: a route priced from it is
//! paid that much less, within the caller's slippage, or reverts at the router's minimum output. A
//! route sized near the side's limit can find less left than its input. The door fills an input
//! whole or refuses it, so no slippage saves that route: sent direct it reverts, and through the
//! fallback router it trades on the pool the solver named.
//!
//! On Base, Arbitrum and Robinhood a poll's first request looks at what the doors' quotes are made
//! from: each listing's whole `doorView`, the front's implementation, the stops of the front, of
//! each pool and of the router its lenders sit at, and every 250 ms what those lenders can lend and
//! give back of a pledge (`look.rs`). Where none of it moved the poll asks no door and publishes
//! the last read again, for 500 ms at the most, or half the request timeout where that is less, and
//! for 250 ms where a listing served reads a price print or the node left out an answer of the
//! read. What no look sees waits that long: a new listing, a limit or the price source of a
//! listing, any other change to a pool's tokens, settings or lenders, a price or rate that the pool
//! or a lender reads, a stock's halt, a print. Until then the book can show a size that the door
//! refuses or the pool can't pay, and a swap of it reverts.
//!
//! Listings of one pool share what it holds and what it can borrow. Each has a book of its own
//! whose samples reach what the pool can pay, and no book shows another's claim on it. Each
//! component names the pool in its `pool_address` static attribute. Use one book per pool in a
//! route, or leave room for the others: after one fill (of a WETH/USDC listing, say) a second fill
//! from the same pool (of a cbBTC/USDC listing whose bid pays the same USDC) can be refused, which
//! reverts the route, or pay less than quoted, down to the route's minimum. Two pools that borrow
//! at one lender market share that market's cash in the same way, and no attribute names the
//! market.
//!
//! # Gas
//!
//! A pool that answers `swapSteps` says which lender steps a size takes. The feed asks it beside
//! every sample, at the same block, and charges each size by them, with the figures of this
//! module's `README.md`. The front plans what a fill pays before its pool picks the lender's
//! operation, so between two samples charged differently the door pays along the same line, and a
//! size there is charged the lower of the two. Nothing is quoted between two samples where the
//! number of lender steps changes, where a size between them was left out, or, on a pair with a
//! Lista lender or with two lenders that lend, where one takes another step.
//!
//! A charge is the least gas a fill of its kind was measured to cost in a fresh block, alone in its
//! transaction, on the listing's chain where one was measured there, else on another, so a swap may
//! cost more. One whose lender's market or tokens were already touched, in its block or by hops of
//! its route, can cost less, and one at a lender its pool has used before by up to about a seventh.
//! A lender of a kind not known is charged as Venus, the dearest measured. The fill behind each
//! figure is written beside its constant, in `steps.rs` and `state.rs`. By the direct lane a swap
//! paid from the pool's own tokens is charged 91,000, and on a listing with a credit mode 110,000
//! on Ethereum, 130,000 on Base and 105,000 on the other chains. Through the pool's own swap it is
//! charged 255,000 on Ethereum and 210,000 on the others. A pool without `swapSteps` doesn't say
//! which step a size takes: one its lender pays is charged that lender's least step, the least of
//! them where the pool has several open for the pair. The pool's safety hooks are charged on top.
//!
//! Three kinds of fill cost far more than a swap from the pool's own tokens is charged: one within
//! the pool's price band (1 % on the pools measured) of all it holds reads the pool's lender though
//! it borrows nothing, which a pool with `swapSteps` says and is charged for; on a pool without it,
//! one a little past all it holds, which pays more than that while its quote, drawn between two
//! samples, does not, borrows; and a pool that owes has its lender pay while it is paused or a
//! safety hook of its caps what it pays. A pool with no price band, or with a price feed cheaper to
//! read than two plain ones, was not measured, and its fills through the pool's own swap can cost
//! less than they are charged. A tokenized stock's fills are charged the same figures, and its
//! asset module's checks add their own.
//!
//! Each book carries two more figures, as static attributes. [`GAS_LIMIT_ADDITION_ATTRIBUTE`] is
//! what one swap's call adds to a transaction's gas limit: what the dearest call needs in hand with
//! the lenders open to it, and more, with room for what reading a lender's account can take. It is
//! 550,000 with no lender, and from 1,650,000 for one step at Morpho Blue to 5,650,000 for two at
//! Venus or a lender not known; each further lender on a pair, safety hooks and a tokenized stock
//! add to it. The README has the table. Size no limit from a charge: it is net of a
//! refund, each nested call holds back a 64th of the gas it is given, and on a listing with a
//! credit mode the front routes a fill wherever the pool's custody falls short when it lands,
//! whatever its book quoted. A listing with a credit mode names twice its figure through the
//! fallback router, whose quote runs the listing's route once more. The limit does not count the
//! pool a solver names to fall back on. [`EXPECTED_GAS_ATTRIBUTE`] is under the least a fill the
//! pool pays from its own tokens costs, in a charge's terms, any safety hooks of the pool apart. A
//! listing with a credit mode carries none, since its routed fills cost several times that.
//!
//! # The tip cap: a limit no book can enforce
//!
//! A door's quote and fill read the transaction's priority fee (gas price less basefee). The feed
//! quotes with no gas price, so at no tip. A listing prices the same at any tip under its cap,
//! unless a source it reads tells the fill from the quote (see Pricing). But every listing on Base,
//! Arbitrum and Robinhood has a taker tip cap: the front lets a listing's word stand only while it
//! has one, and refuses a swap sent with a priority fee above it (`TipCapped`), the whole route
//! reverting. The cap is the listing's own setting, which its operator may change, and the sender's
//! priority fee is chosen after the route is priced, so the books cannot hold a route to it. Each
//! book instead carries its listing's cap at the read, in wei per gas, in the
//! [`TIP_CAP_WEI_ATTRIBUTE`] static attribute (absent for a listing with none): a solver that
//! routes through a door must send at or under it. On Arbitrum a listing door also refuses any swap
//! run inside a retryable ticket's redeem, at any tip. A caller that always sends above some
//! priority fee leaves out the listings that would refuse it with
//! [`EfficientPropFeedBuilder::min_tip_cap_wei`] (0 on Ethereum by default, none left out, and 0.1
//! gwei on the other chains). A listing left out for its cap is named in a warning, once a minute
//! at most.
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
//! hash and number, the next block's number and second, the front's implementation, every listing
//! taken (its `doorView` answer, its record's settings and live-source words, its desk word and its
//! pair's words at the head) and the state override of them all are the same, it publishes that
//! poll's samples again. The head's hash stands for all the state the doors read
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
//! update. A feed built with [`EfficientPropFeedBuilder::with_fallback_router`] publishes its books
//! as [`FALLBACK_PROTOCOL_SYSTEM`] instead of [`PROTOCOL_SYSTEM`], which tycho-execution settles
//! through Tycho's `PropAMMFallbackRouter`: it asks the door's `quote` in the block the swap lands
//! in, fills there unless the pool the solver names in the swap's `user_data` quotes more, and
//! swaps on that pool where the door quotes nothing. tycho-execution encodes it where its config
//! names a `fallback` executor, on Ethereum and Base today. A swap of such a component is charged
//! its fill at the door, as one sent direct, and 150,000 more where a lender step pays it, since
//! the router's quote runs that step once more. A fill through the pool's own swap isn't charged
//! for the quote's run of that swap's preview, which was not measured. tycho-execution adds 40,000
//! for the router and its budget for the router's quote of the fallback pool, 8,000 on a Uniswap V2
//! pair and 30,000 on a V3 pool. On Base (simulated on 28 December 2026) the router added 50,484
//! beside a V2 pair and 69,664 beside a V3 pool to a fill from the pool's own tokens, and 243,262
//! to a first loan at Morpho Blue beside a V3 pool. A loan at Venus was not measured. A swap the
//! fallback pool takes costs what that pool costs, whatever it was charged: 150,386 for the whole
//! call on a V3 pool, in a block without the maker's update.
//!
//! Each poll reads, at once, the listings at the node's latest block (the first request, as on
//! Base, less BaseTime: that predeploy is Base's and has no code on Ethereum) and the next block's
//! state map from every URL given to [`EfficientPropFeedBuilder::state_urls`] (on Ethereum and BNB
//! Chain, refused elsewhere), each a host answering `titan_getPammStateOverrides` for the chain (a
//! builder's data host, or the protocol API's `/v1/<chain id>/state`, the default), over https or
//! over http to a loopback host, following no redirect: one JSON-RPC POST of that method a URL. A
//! map names a block, its beacon slot and, for each account the block's updates write, the storage
//! they write. The poll waits up to 300 ms for the other URLs once a map carrying an update has
//! answered (100 ms on BNB Chain). It fails where no URL answers with a map, or where every map
//! that answers has an entry that cannot be read and names no account that can. A URL that fails or
//! answers an entry that cannot be read is warned of once a minute at most, by its number in the
//! order given, never by the URL. Each URL is given half the request timeout (at most 400 ms on BNB
//! Chain), so one that hangs does not fail the poll, and an answer over 4 MiB is not read. A key of
//! an answer that names no `stateOverride` (a `timestamp`) is passed over; a slot's value, a
//! balance and a nonce are read as hex numbers, compact or padded, and reach the node re-encoded. A
//! `code` or a full `state` in an entry is not read, and an account given only a `state` counts as
//! not written.
//!
//! Only a map for the block after the node's latest is used, and only at the slot that block lands
//! at: the one right after the latest block's, 12 s later, or, once that slot has started on the
//! wall clock without a block (it was missed), the next one to start. A map at or behind the latest
//! block is for a block already made, one further ahead was made on state the node has not seen,
//! and one at another slot would be read at a time the next block does not land at. A map for
//! another block or slot is dropped whichever URL answers it, and another URL's map for the next
//! block at its slot is still read. A node whose latest block is more than two slots (one missed)
//! and the lag allowance (4 s) behind the poll's start has stalled, and that poll fails as lagging,
//! map or none: the feed logs it as a warning and backs off, as for any failed poll, at most 100 ms
//! × 2³ = 0.8 s at the default tuning, under a slot. Where no map is used the poll asks no door and
//! publishes only the last books that stand (below). It does not fail, so the feed does not back
//! off, and the next poll reads the maps afresh. Such polls count under the outcome `no_state_map`
//! of `efficient_prop_polls_total`, and a minute of them on end is warned of. Otherwise every later
//! request is pinned to the latest block and runs each call there under the next block's number and
//! time (its slot's time, as a block override) and the listings' accounts (as a state override). A
//! node that refuses or ignores either override shows no quote, since the latest block's state
//! alone has none: the poll fails, or, where the maps hold no update of some pool it knows, leaves
//! out each pool it asked with a warning.
//!
//! A listing is read there by one slot rule (`slots.rs`). Its maker has one desk contract, the
//! CREATE2 child of the front at salt `(1 << 252) | desk` under the creation code hash the front
//! answers (`CELL_CODEHASH`), which the front's `deskCellOf` of the desk id must confirm. The
//! listing's pair is its `doorView` word index `i`: its quote word is at slot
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
//! - none of the answer's entries disagree on a slot the listing owns or on a price contract it
//!   reads: an answer that writes one slot with different values in two entries does not cover it.
//!   Writes in different answers do not conflict: of the answers that cover the listing, the one
//!   with the newest word is served. An answer that arrives after the poll's merge window is not
//!   used, and the next poll asks every URL again;
//! - no entry of the answer that could not be read whole (a balance, nonce, slot key or value that
//!   is no hex number) names the listing's desk contract or a price contract it reads, since it may
//!   write anything of them. Where such an entry names no account that parses, the answer covers no
//!   listing. Another venue's bad entry so costs this listing nothing, and another answer for the
//!   block still covers;
//! - a word stamped with the head block (carried into the next block) is the head's own word, read
//!   from the desk contract in the same batch, byte for byte (its firm word too where its firm bit
//!   is set): no landing in the next block can write a stamp of the head block.
//!
//! An answer that writes the desk contract without the quote word, or with another block's stamp,
//! carries no update of the listing for the next block, and its door is not asked. A registry
//! lane's write sits in the registry's account until a fill copies it, so it covers no listing; no
//! lane is modelled. A listing's slots come from one answer: of those that cover it, the one whose
//! word stands where a block lands them all. That is a word stamped the next block before a carried
//! one, then the higher version, then the later maker time, as the desk contract orders the updates
//! of one block, and the order the URLs are given in between equal words. A listing whose fill
//! reads a print (fence PRINT or SESSION) is covered only by an answer that also writes the price
//! contract of the source it reads (the front's CREATE3 child at the live source's id): without it
//! the door would be read on the latest block's print, not the one the next block's fill reads. Its
//! backup source is not read: the fill reads the live source alone, and a backup's price contract
//! is neither taken nor in the way of a listing whose live source it is. A SESSION listing's closed
//! phase asks for the same write: where no answer writes its price contract, as while its source
//! posts nothing, it is not served there. A listing's slots are taken from its answer alone, never
//! some from one URL and some from another, and an answer whose slots an earlier listing took from
//! another is passed over, the listing not served where none is left: listings sharing a desk
//! contract, each with its own pair of slots, are each served from the answer that covers them. No
//! other account or slot of any map is overridden: a map cannot move a door's quote through the
//! front, its pool, its tokens, the desk word or another listing's slots. A listing no map covers
//! has no update in the next block: it is not read there, though its door may still fill on a word
//! that carries, and its last book is all that is served, for as long as it stands (below). A
//! listing bound to no desk reads desk 0, which no maker updates, and is not
//! served.
//!
//! Each side is sampled at the next block and, where its listing carries, at the block after under
//! the same state, a slot later. A side lives through the block after only where the door fills
//! there every size it fills at the next block, and its samples are then the least of the two; it
//! lives through the next block alone, with the next block's samples, otherwise, as when the door
//! refuses every size in the block after. Those are the only blocks the update fills in, and the
//! samples are the door's own answers at each of them, so they hold through the side's life
//! whatever its word, print or source.
//!
//! The makers' updates for the next block come some time after the node's new head. Until a
//! listing's own is in, its last book stands, so that a listing doesn't drop out at every block: a
//! side is served until 12 s past the time of the block it was read for, less the landing allowance
//! ([`EfficientPropFeedBuilder::landing_allowance`], one second by default on Ethereum), on this
//! process's clock. In those seconds it is the maker's last price and size, whatever a fill has
//! taken since, not those of the block a route lands in: there the maker's next update prices the
//! swap, held by the route's minimum output, or none does and the door refuses it. The book goes
//! sooner, in the first poll whose head shows the listing frozen, paused, retired, refused by its
//! controls, or bound or set otherwise, its desk stopped or at another key epoch, or the front on
//! another implementation, or whose desk list no longer holds its desk. It goes too with any update
//! for the next block, taken or not, with its own where a map for its block holds it no more, and
//! with any poll that serves nothing; a book gone comes back with its maker's next update alone. A
//! pause of its pool or of the whole front, another safety or compliance hook, a halt of a
//! tokenized stock or a change at a lender shows only in the next book, and so does an update
//! withdrawn after the last poll that read a map for its block. A route sent straight to a door in
//! the seconds after such a stop, pause or withdrawal, before a book shows it, reverts at the cost
//! of its gas.
//!
//! A poll whose map's block is far behind the poll's start fails, as on
//! Base. The rules of Pricing on which listings are served hold on Ethereum as on Base. A front on
//! Ethereum runs the block's second as its clock; one on any other clock ends the feed.
//!
//! Past its pool's custody a listing of credit mode 1 or 2 fills an input whole through the pool's
//! credit route, and the door's quote there is the pool's own preview. So of each size the poll
//! asks the front's `quoteFrom` with `PLAN_ONLY` (bit 253 of its tip word, at no tip, the door as
//! the taker), the front's own decision of whether the size routes, beside the door's quote of the
//! sizes that decide: an answer tagged
//! `ROUTED` (bit 255) shows a size the route fills, an untagged one equal to the door's quote a
//! size its pool's custody fills, and any other answer leaves the size unsampled. In the block
//! after, a size whose path differs from the next block's is left out. A side's samples are its
//! custody sizes, then its routed ones: a custody size above a routed one ends the run, as a
//! refusal does (but on a pair with a Lista lender or with two that lend, where it leaves a gap
//! before a size that takes another step), and the
//! first routed sizes that pay no more than custody's last are left out. The state quotes each run
//! exactly and along its own chords, nothing between the largest custody size and the smallest
//! routed one (it hands back a fill a margin under that custody size as the partial result, so
//! amounts under the side's limit can fail there), and charges each fill its path's figure. What
//! the route refuses at the sample (a debt cap, a rate ceiling under the market's rate, a darkened
//! print, a pause, a pool bucket) the door refuses, and the size is not quoted. What moves between
//! the sample and the fill (another taker's borrow lifting the market's rate past the ceiling, a
//! feed update, a venue's accrual) reverts the route at the taker's gas, held only by the route's
//! minimum output. A route's preview costs more gas than a custody quote, 563,000 to 740,000 on a
//! pool with three lender positions, so an `eth_call` of 48 such calls needs about 36M, inside the
//! 50M most nodes grant one by default.
//!
//! The door's `quoteFillable` reports a credit listing's custody alone unless the pool's preview
//! fills the whole of the maker's depth, and the route fills an input whole or not at all. So a
//! side that may route is first asked how far it reaches, in one more batch of a poll that serves
//! such a listing (`reaches` in `reader.rs`): its door's `quote` at 17 sizes a factor of four apart
//! across the token's scale, and up to the maker's depth where that goes further, and, where it
//! reports some fillable, also at up to 17 sizes above that, a 64th more and that step doubled. The
//! largest answered is its reach. The side is then sampled at the reach and the sizes under it, and
//! at eight even steps from the reach to the first size refused. Its pool is asked at every read
//! what it pays of its own tokens by its direct lane (`laneStateOf`). Where the door reports more
//! than that, the side is sampled just under and just over their end, so that few sizes between its
//! two runs go unquoted. The first asks only choose the sizes. A sample is what the door answers in
//! the batch behind them, or what the front plans for a size between two that the door pays as
//! planned: the door's `quote` runs the pool's lenders, so it is asked at the ends of each run of
//! sizes paid alike, and at every size where an answer differs, every 10 s, and on the listings the
//! README names.
//!
//! A credit listing keeps its routed sizes beside the other listings of its pool. A route borrows
//! or repays inside the swap: it pays out what the pool holds of one token, borrows the rest of it,
//! and supplies the other or withdraws it. That moves what the pool's other listings fill after it
//! in the same transaction, which no book shows (see [Fills between polls](#fills-between-polls)).
//!
//! Direct custody sizes need no lender. Every pool reports how many lenders it has, at most 64, and
//! each of them (`venueCount()` and `venueInfo(uint8)`). Only live, unfenced lenders without bad
//! debt count. The bid and ask each report their own `swapSteps` crossing flag, multiple-lender
//! flag and step ceiling. A routed size must match its direction's header. Each step must name a
//! readable, eligible lender of the stated kind for this pair.
//!
//! When both header calls revert, the flat route requires a complete lender list, an eligible
//! lender, no eligible Moolah lender and at most one lender offering new loans per credit pair.
//! The pool is asked there too what it holds
//! of the listing's two tokens (`custodyOf(uint8)`), which says which routed sizes its own tokens
//! pay (see [Gas](#gas)). Where it does not answer that whole, every routed size is charged its
//! lender's figure.
//!
//! A size sampled inside custody fills through the route where another fill of the block takes the
//! pool's balance first (the front routes what custody cannot pay), at several times the gas it was
//! charged. The next poll samples the pool as that fill left it, and the size is then served as
//! routed, at the route's figure.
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
//! maker's desk contract is approved: the list at the protocol's URL for the chain (or at
//! [`EfficientPropFeedBuilder::with_approved_desks_url`], read every 15 s) where no caller set is
//! given, or only desks in both [`EfficientPropFeedBuilder::with_approved_desks`] and that list
//! where a caller set is given (the list can drop a desk, never add one; before any list is read,
//! after a restart too, the caller's set rules alone). Adding a desk the list does not name needs
//! [`EfficientPropFeedBuilder::without_approved_desks_url`] as well. The last list read rules
//! until no read has succeeded for a day
//! ([`EfficientPropFeedBuilder::with_approved_desks_max_age`], 30 s at the least; this only counts
//! through an outage of the list's URL); on expiry, polls log a rate-limited warning and serve an
//! empty snapshot (or the caller's desks that list kept) rather than failing, whereas a feed that
//! has never read a list and has no caller desk fails its polls until one is read. Without a list
//! URL ([`EfficientPropFeedBuilder::without_approved_desks_url`]), the desks given to the builder
//! are the whole set, and with neither nothing is served. An approved desk's listings are
//! found from the front's slot map, whatever ids others reserve: a feed serves from its third poll
//! after a start, and from the second poll after a listing is bound or a desk approved later. A
//! poll reads the words of eight desks at most, in turn, so with more approved a new listing waits
//! for its desk's turn first: three hundred desks take 38 polls to go round. On Base, Arbitrum and
//! Robinhood a poll that hands out the last read again reads no desk's words, so there one poll
//! every 500 ms does, and the next poll serves what it found, the first time some 550 ms after a
//! start. Every listing known has its
//! `doorView` read on every poll all the same. The approved desks' ids are searched for between
//! polls, 16,384 of the front's desk ids at a time, while the desks found are served. An approved
//! address of no desk is logged once. A listing's door is the factory's CREATE2 child at the
//! listing's id under the code hash the factory answers, and must name this front and that listing;
//! its desk contract is the front's CREATE2 child at its desk id, which the front's `deskCellOf`
//! must confirm. Anyone may open a listing's door (`open`), and the door is the same code for every
//! listing, so a door cannot be a hostile one. A second maker's listing is served once its desk
//! contract is approved.
//!
//! Approving a desk means trusting the pools it binds to. A pool's operator can change its hook or
//! price source after a delay. A fill may then revert, at the cost of its gas, or pay less than
//! quoted, never less than the taker's minimum.
//!
//! # Filling a book
//!
//! The door fills an input whole or refuses it, so what the state hands a solver, a side's limit or
//! the most it fills of a larger amount, is 100 parts per million under the largest size the door
//! quoted, and the least size it quotes is as much over the listing's least fill, or about 0.8%
//! where a bid that borrows whole is priced off the last poll's reach: a split leg sized to either
//! is still filled once the shares are rounded, where the leg is at least 0.03% of the route for
//! each other leg of the split. The last leg takes what the others leave, so it collects the
//! rounding of each. No margin covers a later hop. It is sent whatever the hop before it paid, and
//! where that takes it past the largest size, or under the least fill, the door refuses it and the
//! whole route reverts. A side quoted at one size alone is left out.
//!
//! A quote is the maker's price when it was read, and a fill pays the price that stands in the
//! block it lands in. On a pair that moves, such as WETH/USDC, the two differ by the pair's own
//! move over that time, and by the maker's margin, which may widen when the pair moves fast. That
//! time is about what a swap takes to land, and on Ethereum and BNB Chain up to the seconds a last
//! book is served for on top. It goes both ways, but a quote that looks better than the market is
//! more often one that the market has moved away from. So set a route's minimum output by how far
//! the pair moves in the time the route takes to land, with room for a wider margin, not by the
//! quote alone: the feed takes nothing off a quote for its age.
//!
//! Two cases the samples do not cover, both bounded by the route's minimum output:
//! - the map's time is its slot's start. Where that slot is missed after the poll and the update
//!   lands at a later one, the door reads that slot's time: it refuses a word or a print that has
//!   run out by then, and an update signed again pays its own price;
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
//! maker's updates, or a block the update missed) is refused by the door, the whole route reverts,
//! and the taker pays its gas. In a later block that holds the maker's next update the door pays
//! that update's price. Only the next block's updates are in the map; the books show no other
//! block.
//!
//! A listing's tip cap reads as on Base, and a stored cap of zero is none.
//!
//! # On BNB Chain
//!
//! BNB Chain reads the doors as Ethereum does. A maker's update lands only in a block whose builder
//! carries it through the BAP-710 block door, so each poll reads the doors at the next block under
//! that block's state map, by the slot rule above, and the rules of On Ethereum on which listings
//! are served hold there too. The chain's base fee is zero, so a swap's whole gas price is its tip:
//! a listing whose tip cap is under 0.1 gwei is not served by default
//! ([`EfficientPropFeedBuilder::min_tip_cap_wei`]). What differs most is the clock.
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
//! them is not quoted. The last book stands there as on Ethereum: a side is served until 2.1 s past
//! the next block's milliseconds (the head's and 450 ms), less the landing allowance (100 ms by
//! default, [`EfficientPropFeedBuilder::landing_allowance`]), and only where 50 ms of that remain.
//! A route reaches the block its book was read for only where it is at the BAP-710 block door's
//! builder before that seals it, about 350 ms after the head, which is why the feed polls every
//! 100 ms there by default; one sent later lands in a later block, on the maker's update there. No
//! taker's route was measured against it. A
//! route that misses its block lands without the maker's update and the door refuses it
//! (`NoWord`): a bundle costs nothing, a public transaction its gas. A node whose latest block is
//! more than a second and the lag allowance (4 s) behind the poll's start has stalled.
//!
//! Both the 450 ms and the host's clock time a side's life, so both are checked. Each poll reads
//! the head's parent's header beside the head's, and serves nothing where the head's header names
//! no milliseconds, or its parent, of the hash the head names, is less than 450 ms before it: after
//! a hard fork that shortens the chain's blocks, the next block would seal before the time its
//! sides were read at. A head later than that (a validator that missed its turn) serves as any
//! other. A side is served until its life's end on the host's clock, so a host clock behind the
//! chain's serves it for longer by as much: a poll whose host clock
//! reads earlier than the head's milliseconds when it ends serves nothing, here and, by the head's
//! second, on Ethereum. A host clock behind by less than the head's age at the poll's end goes
//! unseen, so keep the host's clock synchronised. Each condition is warned of once a minute at
//! most, and its polls count under the outcomes `off_cadence` and `clock_behind` of
//! `efficient_prop_polls_total`. A host clock ahead of the chain's takes its lead off the 2 s a
//! last book stands: ahead by about 2.4 s, no side is served. No warning says so, and
//! `efficient_prop_sides_ending_too_soon_total` rises on every poll.
//!
//! tycho-execution runs no deployed `PropAMMExecutor` on BNB Chain, Arbitrum or Robinhood yet
//! (pending deployment and `executor_addresses.json` entries), so books there are simulated and
//! cannot be encoded until configured.
//!
//! # What this integration depends on
//!
//! One front and its listing-door factory ([`EfficientPropDeployment`]), at the same two addresses
//! on Ethereum, BNB Chain, Base, Arbitrum and Robinhood, which [`EfficientPropFeedBuilder::new`]
//! names. Both are live on all five. At an address where no front stands every poll fails and says
//! so, and the feed serves once one does.
//!
//! Each poll checks that the factory serves that front, and that the front's desks keep their
//! makers' updates in the lane kind of its chain (`LANE_KIND`: 0 on Ethereum, 2 on BNB Chain, 1 on
//! the others); where either is otherwise, it ends the feed. The code hashes that the doors' and
//! the desk contracts' addresses follow from are the factory's and the front's own answers, and
//! none is configured.
//!
//! Each poll also reads the front proxy's EIP-1967 implementation slot, at the latest block and
//! again at the block every door is read at. One that hands out the last read again, on Base,
//! Arbitrum or Robinhood, asks the front itself for it (`extSloads`). An upgrade of the front,
//! which waits its timelock, changes nothing here; a deployment that names implementations ends the
//! feed on any other ([`EfficientPropDeployment::implementations`]).
//!
//! The listing records' settings, session, source and board words, and the slot map the listings
//! are found from, are read from the front's storage at their layout in the deployed
//! implementations. Nothing is served on the map's word alone. Of `doorView`'s answer the first 25
//! words are read, the last the listing's step base: words a later build adds after them are passed
//! over. A view of the front that reverts, or answers fewer, fails the poll, and the next asks
//! again. On Ethereum and BNB Chain a desk contract's quote word holds its carry at bit 63 and its
//! firm state at bit 252 (`slots.rs`), and the next block's walk is read from the quote word the
//! state map writes. An upgrade that moved one of these would need a change of this code.
//!
//! What asks for a change of a feed's settings later: a maker outside the approved list the feed
//! reads (its desk), a token its `BookFeedConfig` does not hold (a listing of one is skipped, at
//! debug level), another front, and a pool version past 5, a number the pool raises only when an
//! integrator has to change something. A new pool, lender, price source or safety hook, a new pair
//! of tokens it holds, and an upgrade of the front, ask for none. A change of BNB Chain's block
//! time needs a release of the crate.

use alloy::primitives::{address, Address};
use tycho_common::Bytes;

mod desks;
mod feed;
mod finder;
mod ladder;
mod look;
mod overrides;
mod reader;
mod slots;
pub mod state;
mod steps;
mod telemetry;
mod walk;

pub use feed::{EfficientPropFeed, EfficientPropFeedBuilder};
pub use state::{EfficientPropState, PricedBlock};

/// Protocol system of the components sent direct to their doors, which tycho-execution keys the
/// generic pAMM encoder on: every listing, unless the feed is built with
/// [`EfficientPropFeedBuilder::with_fallback_router`].
pub const PROTOCOL_SYSTEM: &str = "pamm:efficient_prop";

/// The protocol system of components whose swaps settle through Tycho's `PropAMMFallbackRouter`,
/// which quotes the listing door in the block the swap lands in and runs a solver-named fallback
/// pool where the door quotes less or cannot fill. A feed built with
/// [`EfficientPropFeedBuilder::with_fallback_router`] carries it instead of [`PROTOCOL_SYSTEM`], on
/// every listing.
pub const FALLBACK_PROTOCOL_SYSTEM: &str = "fallback:pamm:efficient_prop";

/// Component type stamped on every listing this integration emits.
pub(crate) const PROTOCOL_TYPE: &str = "efficient_prop_listing";

/// Static attribute naming the listing door a swap goes to, which the encoder packs into the swap.
pub const PAMM_ADDRESS_ATTRIBUTE: &str = "pamm_address";

/// Static attribute naming the pool the listing fills from. Listings of one pool share what it
/// holds and what it can borrow, so the largest sizes of their books do not add up.
pub const POOL_ADDRESS_ATTRIBUTE: &str = "pool_address";

/// Static attribute holding the listing's taker tip cap, wei per gas above the base fee,
/// big-endian: a swap sent with a higher priority fee reverts. Absent where the listing has no cap.
pub const TIP_CAP_WEI_ATTRIBUTE: &str = "tip_cap_wei";

/// Static attribute holding the first block the book's quotes fill in, big-endian, on a chain
/// whose makers' updates land in a builder's block (Ethereum and BNB Chain): the block after the
/// node's latest at the poll that published it. A swap landing in an earlier block, or sent after
/// the side's `*_valid_until_ms`, can revert or fill at another price. So can one from a book that
/// stands from the block before until its maker's next update is in: that update prices it.
pub const VALID_FROM_BLOCK_ATTRIBUTE: &str = "valid_from_block";

/// Static attribute holding the Unix time in milliseconds, big-endian, from which the state
/// refuses the bid (a sale of the base): 12 s past the block the side was read for on Ethereum and
/// 2.1 s on BNB Chain, or the end of the last block it was sampled for where that is later, less
/// the landing allowance. Absent where the side quotes for as long as the book is served.
pub const BID_VALID_UNTIL_MS_ATTRIBUTE: &str = "bid_valid_until_ms";

/// The same for the ask (a purchase of the base): see [`BID_VALID_UNTIL_MS_ATTRIBUTE`].
pub const ASK_VALID_UNTIL_MS_ATTRIBUTE: &str = "ask_valid_until_ms";

/// Static attribute holding a figure under the least a fill the listing's pool pays from its own
/// tokens costs its transaction, big-endian, in the terms of a swap's charge (beside what
/// tycho-execution's gas estimator adds): 91,000, without the pool's safety hooks, which a swap's
/// charge counts. Absent on a listing with a
/// credit mode, whose routed fills cost several times that. See the module doc, Gas.
pub const EXPECTED_GAS_ATTRIBUTE: &str = "expected_gas";

/// Static attribute holding what one swap's call adds to a transaction's gas limit, big-endian:
/// 550,000 where no lender is open to a swap, else 1,650,000 to 5,650,000 by the dearest lender
/// that is and by how many steps the pool takes, with more for each further lender on a pair,
/// safety hooks and a tokenized stock, and twice that for a listing with a credit mode sent through
/// the fallback router.
/// An addition for the swap's call, not the transaction's limit, and it never covers the pool a
/// solver falls back on. See the module doc, Gas.
pub const GAS_LIMIT_ADDITION_ATTRIBUTE: &str = "gas_limit_addition";

/// The `PropAMMFront` proxy, at one address on every chain served.
const PROPAMM_FRONT: Address = address!("0000000000aA12e24c43369A03A4b916D3Cd7CED");

/// Its listing-door factory, at one address on every chain served too.
const DOOR_FACTORY: Address = address!("96aff8335B2Ad024557885e76338A519DE788e95");

/// One PropAMM front and the listing-door factory that opens doors onto it, on the chain of the
/// feed's [`BookFeedConfig`](crate::book::BookFeedConfig). The default names the front of every
/// chain served, on whichever implementation it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EfficientPropDeployment {
    /// The front's proxy.
    pub front: Bytes,
    /// The listing-door factory, whose `FRONT` must be `front`.
    pub factory: Bytes,
    /// The implementations of the front accepted, a poll that finds its proxy on any other ending
    /// the feed. Empty accepts any, so an upgrade of the front, which waits its timelock, changes
    /// nothing for the feed.
    pub implementations: Vec<Bytes>,
}

impl Default for EfficientPropDeployment {
    fn default() -> Self {
        Self {
            front: Bytes::from(PROPAMM_FRONT.0.to_vec()),
            factory: Bytes::from(DOOR_FACTORY.0.to_vec()),
            implementations: Vec::new(),
        }
    }
}

#[cfg(test)]
mod test_support;

#[cfg(test)]
mod tests {
    use alloy::primitives::address;
    use num_bigint::BigUint;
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

    use super::steps::{StepDesc, StepGasClass, StepOp, VenueKind};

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

    /// A swap that the pool's own tokens pay is charged through the fallback router as one sent
    /// direct, and tycho-execution's gas estimator adds the router's own work and its quote of the
    /// pool the swap falls back on. Beside a Uniswap V2 pair that addition is not over the least
    /// the router was measured to add to a fill at the door, 48,794 on Ethereum (50,484 on Base).
    /// An estimator that adds more for a `fallback:` component fails here.
    #[test]
    fn the_estimator_adds_no_more_for_the_router_than_it_costs() {
        const LEAST_ADDED: u32 = 48_794;
        let user_data = r#"{"fallback_protocol":"uniswap_v2","pair":"0xB4e16d0168e52d35CaCD2c6185b44281Ec28C9Dc","fee_bps":30}"#;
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
                BigUint::from(super::state::OWN_TOKENS_GAS),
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

        assert!(
            router <= BigUint::from(LEAST_ADDED),
            "the estimator adds {router} for the router, over the {LEAST_ADDED} it was measured at"
        );
    }

    /// Parses `uint256 constant <name> = <value>;` from a Solidity test file, stripping `_`
    /// digit separators.
    fn solidity_u64(source: &str, file: &str, name: &str) -> u64 {
        let mut values = source.lines().filter_map(|line| {
            let code = line.split("//").next()?.trim();
            let rest = code.strip_prefix("uint256 constant ")?;
            let (ident, value) = rest.split_once('=')?;
            (ident.trim() == name).then(|| {
                value
                    .trim()
                    .trim_end_matches(';')
                    .replace('_', "")
                    .parse::<u64>()
                    .unwrap_or_else(|e| panic!("{file}: {name} is not a u64 ({value:?}): {e}"))
            })
        });
        let value = values
            .next()
            .unwrap_or_else(|| panic!("{file}: missing `uint256 constant {name}`"));
        assert!(values.next().is_none(), "{file}: duplicate `uint256 constant {name}`");
        value
    }

    /// Holds the gas constants copied into the Solidity tests to the Rust constants they mirror, by
    /// name, so a change on either side fails here. CI leaves out this crate's tests with `fork` in
    /// their names.
    #[test]
    fn solidity_gas_constants_match_the_rust_ones() {
        let contracts = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tycho-execution/contracts/test/protocols");
        let direct_path = contracts.join("EfficientPropEthereum.t.sol");
        let fallback_path = contracts.join("EfficientPropFallbackEthereum.t.sol");
        let direct = std::fs::read_to_string(&direct_path)
            .unwrap_or_else(|e| panic!("read {}: {e}", direct_path.display()));
        let fallback = std::fs::read_to_string(&fallback_path)
            .unwrap_or_else(|e| panic!("read {}: {e}", fallback_path.display()));

        assert_eq!(
            solidity_u64(&direct, "EfficientPropEthereum.t.sol", "OWN_TOKENS_GAS"),
            super::state::OWN_TOKENS_GAS,
            "EfficientPropEthereum.t.sol OWN_TOKENS_GAS drifted from state::OWN_TOKENS_GAS"
        );
        assert_eq!(
            solidity_u64(&direct, "EfficientPropEthereum.t.sol", "OWN_TOKENS_ROUTE_GAS"),
            super::state::own_tokens_route_gas(Chain::Ethereum),
            "EfficientPropEthereum.t.sol OWN_TOKENS_ROUTE_GAS drifted from own_tokens_route_gas"
        );
        let further_loan =
            StepDesc { op: StepOp::BorrowOwing, kind: VenueKind::MorphoBlue, venue_id: 0 };
        assert_eq!(
            solidity_u64(&direct, "EfficientPropEthereum.t.sol", "MORPHO_FURTHER_LOAN_GAS"),
            StepGasClass::OneStep(further_loan).gas(Chain::Ethereum, &[further_loan.kind]),
            "EfficientPropEthereum.t.sol MORPHO_FURTHER_LOAN_GAS drifted from steps.rs"
        );
        assert_eq!(
            solidity_u64(&fallback, "EfficientPropFallbackEthereum.t.sol", "OWN_TOKENS_GAS"),
            super::state::OWN_TOKENS_GAS,
            "EfficientPropFallbackEthereum.t.sol OWN_TOKENS_GAS drifted from state::OWN_TOKENS_GAS"
        );
        assert_eq!(
            solidity_u64(
                &fallback,
                "EfficientPropFallbackEthereum.t.sol",
                "FALLBACK_ROUTER_OVERHEAD_GAS",
            ),
            gas_estimator::FALLBACK_ROUTER_OVERHEAD_GAS,
            "EfficientPropFallbackEthereum.t.sol FALLBACK_ROUTER_OVERHEAD_GAS drifted"
        );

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
        let fallback_quote = |user_data: &str| {
            let estimate = |protocol_system: &str| {
                let swap = Swap::new(
                    ProtocolComponent {
                        protocol_system: protocol_system.to_string(),
                        ..Default::default()
                    },
                    weth.clone(),
                    usdc.clone(),
                    BigUint::from(super::state::OWN_TOKENS_GAS),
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
                // The estimate without the leg's transfers and the router's own work, which are
                // not the same for the two.
                gas_estimator::estimate_gas_usage(&solution, Strategy::Single) -
                    gas_estimator::estimate_transfer_overhead(
                        protocol_system,
                        &weth,
                        &usdc,
                        None,
                        &Strategy::Single,
                    )
            };
            estimate(super::FALLBACK_PROTOCOL_SYSTEM) - estimate(super::PROTOCOL_SYSTEM)
        };
        let v2_data = r#"{"fallback_protocol":"uniswap_v2","pair":"0xB4e16d0168e52d35CaCD2c6185b44281Ec28C9Dc","fee_bps":30}"#;
        let v3_data = r#"{"fallback_protocol":"uniswap_v3","pool":"0x88e6A0c2dDD26FEEb64F039a2c41296FcB3f5640"}"#;

        assert_eq!(
            BigUint::from(solidity_u64(
                &fallback,
                "EfficientPropFallbackEthereum.t.sol",
                "FALLBACK_V2_QUOTE_GAS",
            )),
            fallback_quote(v2_data),
            "EfficientPropFallbackEthereum.t.sol FALLBACK_V2_QUOTE_GAS drifted from gas_estimator"
        );
        assert_eq!(
            BigUint::from(solidity_u64(
                &fallback,
                "EfficientPropFallbackEthereum.t.sol",
                "FALLBACK_V3_QUOTE_GAS",
            )),
            fallback_quote(v3_data),
            "EfficientPropFallbackEthereum.t.sol FALLBACK_V3_QUOTE_GAS drifted from gas_estimator"
        );
    }
}
