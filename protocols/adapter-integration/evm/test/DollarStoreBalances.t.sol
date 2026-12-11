// SPDX-License-Identifier: AGPL-3.0-or-later
pragma solidity ^0.8.13;

import "forge-std/Test.sol";
import {IBalanceLens} from "src/balance-lenses/IBalanceLens.sol";
import {DollarStoreBalances} from "src/balance-lenses/DollarStoreBalances.sol";

interface IDollarStoreQuote {
    function getSwapQuote(address offerAsset, address wantAsset, uint256 amount)
        external
        view
        returns (uint256);
}

/// The balances the package's Readme quotes in its Balances section, read on
/// chain. `ethereum-dollarstore/src/tests.rs`
/// (`test_balances_match_the_readme_scenarios`,
/// `test_balances_equal_the_unbounded_quote`) derives the same numbers from the
/// recorded storage.
contract DollarStoreBalancesTest is Test {
    address constant STORE = 0x825e1e13D804816b8ccdA405F1a7B7915461dDc4;
    address constant USDC = 0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48;
    address constant USDS = 0xdC035D45d973E3EC169d2276DDab16f1e407384F;
    address constant USDG = 0xe343167631d89B6Ffc58B88d6b7fB0228795491D;
    address constant PYUSD = 0x6c3ea9036406852006290770BEdFcAbA0e23A0e8;
    /// `QueueStorage` (erc7201:dollarstore.storage.queue): +1 queues,
    /// +2 positions.
    uint256 constant QUEUE =
        0xfbabd0aa65a6bff5e4ec944816eb089ff547bf5b8c1c45635a7a10ce2c5cc500;
    uint256 constant FIRST_POSITION = 1001;
    /// `RegistryStorage` (erc7201:dollarstore.storage.registry): +0
    /// assetConfig, whose first slot holds `listed` in its top byte.
    uint256 constant REGISTRY =
        0xcd62d958bde512a10a72d01f1689da2c81a5ee45a5235501c7bc17aa3a0b8c00;

    DollarStoreBalances lens;

    /// Forks at `blockNumber` and deploys the lens there.
    function at(uint256 blockNumber) internal {
        vm.createSelectFork(vm.rpcUrl("mainnet"), blockNumber);
        lens = new DollarStoreBalances();
    }

    /// The pair's balances, with both queues empty in its attributes.
    function balances(address a, address b)
        internal
        view
        returns (uint256, uint256)
    {
        return balances(a, b, new IBalanceLens.Attribute[](0));
    }

    /// The pair's balances, with `queues` (queue heads and position links).
    function balances(
        address a,
        address b,
        IBalanceLens.Attribute[] memory queues
    ) internal view returns (uint256, uint256) {
        uint256[] memory amounts =
            lens.balances("", pair(a, b), attributesWith(queues));
        assertEq(amounts.length, 2);
        return (amounts[0], amounts[1]);
    }

    function pair(address a, address b)
        internal
        pure
        returns (address[] memory tokens)
    {
        tokens = new address[](2);
        tokens[0] = a;
        tokens[1] = b;
    }

    /// The store as `balance_owner`, both queues empty, then `queues`, which
    /// take precedence as later entries.
    function attributesWith(IBalanceLens.Attribute[] memory queues)
        internal
        pure
        returns (IBalanceLens.Attribute[] memory attributes)
    {
        attributes = new IBalanceLens.Attribute[](3 + queues.length);
        attributes[0] =
            IBalanceLens.Attribute("balance_owner", abi.encodePacked(STORE));
        attributes[1] = IBalanceLens.Attribute("q01_head", hex"00");
        attributes[2] = IBalanceLens.Attribute("q10_head", hex"00");
        for (uint256 i = 0; i < queues.length; i++) {
            attributes[3 + i] = queues[i];
        }
    }

    /// Writes positions `FIRST_POSITION`, `FIRST_POSITION + 1`, ... holding
    /// `amounts` (units) into the hub's `offer` -> `want` queue, linked in
    /// order, as `fetch_quote_parity_dataset.py`'s `queued` does, and returns
    /// the attributes the package derives for them.
    function queued(address offer, address want, uint256[] memory amounts)
        internal
        returns (IBalanceLens.Attribute[] memory attributes)
    {
        // Tokens are named by their place in the sorted pair.
        string memory queue = offer < want ? "q01" : "q10";
        bytes32 key = keccak256(abi.encode(offer, want, uint16(0)));
        uint256 base = uint256(keccak256(abi.encode(key, QUEUE + 1)));
        uint256 last = FIRST_POSITION + amounts.length - 1;
        uint256 depth;
        attributes = new IBalanceLens.Attribute[](1 + amounts.length);
        attributes[0] = IBalanceLens.Attribute(
            string.concat(queue, "_head"), abi.encodePacked(FIRST_POSITION)
        );
        for (uint256 i = 0; i < amounts.length; i++) {
            uint256 id = FIRST_POSITION + i;
            uint256 next = id == last ? 0 : id + 1;
            uint256 pos = positionSlot(id);
            // owner (a placeholder), poolId 0 in bytes 21-22
            store(pos, 0xA11CE);
            store(pos + 1, uint256(uint160(offer)));
            store(pos + 2, uint256(uint160(want)));
            store(pos + 3, amounts[i]);
            store(pos + 5, next);
            store(pos + 6, i == 0 ? 0 : id - 1);
            depth += amounts[i];
            attributes[1 + i] = IBalanceLens.Attribute(
                string.concat("pos_", vm.toString(id), "_next"),
                abi.encodePacked(next)
            );
        }
        store(base, FIRST_POSITION);
        store(base + 1, last);
        store(base + 2, amounts.length);
        store(base + 3, depth);
    }

    /// The first slot of `positions[id]`: owner, then parked (byte 20) and
    /// poolId (bytes 21-22).
    function positionSlot(uint256 id) internal pure returns (uint256) {
        return uint256(keccak256(abi.encode(id, QUEUE + 2)));
    }

    function store(uint256 slot, uint256 value) internal {
        vm.store(STORE, bytes32(slot), bytes32(value));
    }

    /// `getSwapQuote` of an unbounded swap of `offer` for `want`.
    function unboundedQuote(address offer, address want)
        internal
        view
        returns (uint256)
    {
        return IDollarStoreQuote(STORE)
            .getSwapQuote(offer, want, type(uint256).max);
    }

    /// The USDC balance of USDC/USDS at block 26400200 with `count` queued
    /// USDS -> USDC positions of 1,000 units each.
    function usdcAfterQueuedThousands(uint256 count)
        internal
        returns (uint256 usdc)
    {
        at(26400200);
        uint256[] memory amounts = new uint256[](count);
        for (uint256 i = 0; i < count; i++) {
            amounts[i] = 1_000e6;
        }
        (usdc,) = balances(USDC, USDS, queued(USDS, USDC, amounts));
    }

    /// Block 26400200: the hub's USDC, uncapped through USDC/USDS and capped
    /// by the USDG spoke's DLRS reserve through USDC/USDG; the USDG spoke's
    /// reserve in both of its pairs; nothing through the PYUSD pairs.
    function testSharedReservesAt26400200() public {
        at(26400200);
        (uint256 usdc, uint256 usds) = balances(USDC, USDS);
        assertEq(usdc, 2_498_271_499_674);
        assertEq(usds, 616_153_959_846e12);
        (uint256 usdcCapped, uint256 usdg) = balances(USDC, USDG);
        assertEq(usdcCapped, 1_109_731_054_239);
        assertEq(usdg, 890_317_625_761);
        (, uint256 usdgToo) = balances(USDS, USDG);
        assertEq(usdgToo, 890_317_625_761);
        (uint256 pyusd, uint256 usdcOfPyusd) = balances(PYUSD, USDC);
        assertEq(pyusd, 0);
        assertEq(usdcOfPyusd, 0);
    }

    /// Block 26299700: 49 USDG of reserve, plus 101 escrowed by a queued
    /// USDG -> USDC position (id 2), which only USDC -> USDG swaps fill.
    function testEscrowBelongsToOnePairAt26299700() public {
        at(26299700);
        IBalanceLens.Attribute[] memory queue = new IBalanceLens.Attribute[](2);
        queue[0] = IBalanceLens.Attribute("q10_head", hex"02");
        queue[1] = IBalanceLens.Attribute("pos_2_next", hex"00");
        (, uint256 usdg) = balances(USDC, USDG, queue);
        assertEq(usdg, 150e6);
        (, uint256 usdgReserveOnly) = balances(USDS, USDG);
        assertEq(usdgReserveOnly, 49e6);
    }

    /// The amounts follow the order of `tokens`.
    function testAmountsFollowTheTokensOrder() public {
        at(26400200);
        (uint256 usdg, uint256 usdc) = balances(USDG, USDC);
        assertEq(usdg, 890_317_625_761);
        assertEq(usdc, 1_109_731_054_239);
    }

    /// Two queued USDS -> USDC positions (100,000 and 200,000) settle from the
    /// hub's USDC before a USDS -> USDC swap reaches it.
    function testQueuedPositionsSettleFirst() public {
        at(26400200);
        uint256[] memory amounts = new uint256[](2);
        amounts[0] = 100_000e6;
        amounts[1] = 200_000e6;
        IBalanceLens.Attribute[] memory queue = queued(USDS, USDC, amounts);
        (uint256 usdc,) = balances(USDC, USDS, queue);
        assertEq(usdc, 2_198_271_499_674);
        assertEq(usdc, unboundedQuote(USDS, USDC));
    }

    /// The second of two queued positions (1,000,000 then 2,000,000) does not
    /// fit in the hub's USDC, so a USDS -> USDC swap gets none of it.
    function testAPositionThatDoesNotFitBlocksTheReserve() public {
        at(26400200);
        uint256[] memory amounts = new uint256[](2);
        amounts[0] = 1_000_000e6;
        amounts[1] = 2_000_000e6;
        IBalanceLens.Attribute[] memory queue = queued(USDS, USDC, amounts);
        (uint256 usdc,) = balances(USDC, USDS, queue);
        assertEq(usdc, 0);
        assertEq(unboundedQuote(USDS, USDC), 0);
    }

    /// Nine queued positions: more than a swap settles before the reserve.
    function testNinePositionsBlockTheReserve() public {
        assertEq(usdcAfterQueuedThousands(9), 0);
        assertEq(unboundedQuote(USDS, USDC), 0);
    }

    /// Attributes that leave out a queued position make the lens revert
    /// rather than report the reserve.
    function testAQueueTheAttributesCutShortReverts() public {
        at(26400200);
        uint256[] memory amounts = new uint256[](2);
        amounts[0] = 100_000e6;
        amounts[1] = 200_000e6;
        IBalanceLens.Attribute[] memory queue = queued(USDS, USDC, amounts);
        queue[1] = IBalanceLens.Attribute("pos_1001_next", hex"00");
        vm.expectRevert(
            abi.encodeWithSelector(
                DollarStoreBalances.DollarStoreBalances__QueueDepthMismatch
                .selector,
                USDS,
                USDC,
                100_000e6,
                300_000e6
            )
        );
        lens.balances("", pair(USDC, USDS), attributesWith(queue));
    }

    /// A queue head that names no position of the queue makes the lens
    /// revert.
    function testAnIdOutsideTheQueueReverts() public {
        at(26400200);
        IBalanceLens.Attribute[] memory queue = new IBalanceLens.Attribute[](1);
        queue[0] =
            IBalanceLens.Attribute("q10_head", abi.encodePacked(uint256(999)));
        vm.expectRevert(
            abi.encodeWithSelector(
                DollarStoreBalances.DollarStoreBalances__QueueMismatch.selector,
                USDS,
                USDC,
                999
            )
        );
        lens.balances("", pair(USDC, USDS), attributesWith(queue));
    }

    /// A parked position is out of its queue's line, so a queue attribute that
    /// names one makes the lens revert.
    function testAParkedPositionReverts() public {
        expectMismatchOfFirstPositionWith(0xA11CE | (uint256(1) << 160));
    }

    /// A position of another pool is not in the hub's queue, so a queue
    /// attribute that names one makes the lens revert.
    function testAPositionOfAnotherPoolReverts() public {
        expectMismatchOfFirstPositionWith(0xA11CE | (uint256(1) << 168));
    }

    /// Queues one USDS -> USDC position, overwrites its first slot with
    /// `slot0`, and expects the lens to revert on it.
    function expectMismatchOfFirstPositionWith(uint256 slot0) internal {
        at(26400200);
        uint256[] memory amounts = new uint256[](1);
        amounts[0] = 1_000e6;
        IBalanceLens.Attribute[] memory queue = queued(USDS, USDC, amounts);
        store(positionSlot(FIRST_POSITION), slot0);
        vm.expectRevert(
            abi.encodeWithSelector(
                DollarStoreBalances.DollarStoreBalances__QueueMismatch.selector,
                USDS,
                USDC,
                FIRST_POSITION
            )
        );
        lens.balances("", pair(USDC, USDS), attributesWith(queue));
    }

    /// A pair has two tokens; any other count is not a DollarStore component.
    function testAComponentWithoutTwoTokensReverts() public {
        at(26400200);
        address[] memory three = new address[](3);
        three[0] = USDC;
        three[1] = USDS;
        three[2] = USDG;
        vm.expectRevert(
            abi.encodeWithSelector(
                DollarStoreBalances.DollarStoreBalances__NotTwoTokens.selector,
                3
            )
        );
        lens.balances(
            "", three, attributesWith(new IBalanceLens.Attribute[](0))
        );
    }

    /// Exactly eight queued positions that the reserve covers all settle, so
    /// a USDS -> USDC swap still reaches what is left of the hub's USDC.
    function testEightPositionsThatFitSettleFirst() public {
        uint256 usdc = usdcAfterQueuedThousands(8);
        assertEq(usdc, 2_498_271_499_674 - 8_000e6);
        assertEq(usdc, unboundedQuote(USDS, USDC));
    }

    /// A pair with an unlisted token pays nothing whatever its reserves hold,
    /// as the store quotes nothing for it, in either order of the tokens.
    function testAPairWithAnUnlistedTokenPaysNothing() public {
        at(26400200);
        bytes32 config = keccak256(abi.encode(USDG, REGISTRY));
        uint256 slot0 = uint256(vm.load(STORE, config));
        // Clear `listed`, the top byte.
        vm.store(STORE, config, bytes32(slot0 & (type(uint256).max >> 8)));
        (uint256 usdc, uint256 usdg) = balances(USDC, USDG);
        assertEq(usdc, 0);
        assertEq(usdg, 0);
        (usdg, usdc) = balances(USDG, USDC);
        assertEq(usdg, 0);
        assertEq(usdc, 0);
        assertEq(unboundedQuote(USDC, USDG), 0);
    }
}
