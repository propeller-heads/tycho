// SPDX-License-Identifier: AGPL-3.0-or-later
pragma solidity ^0.8.13;

import "forge-std/Test.sol";
import {IBalanceLens} from "src/balance-lenses/IBalanceLens.sol";
import {BalanceLens} from "src/balance-lenses/BalanceLens.sol";
import {
    EkuboV3LimitOrdersBalances
} from "src/balance-lenses/EkuboV3LimitOrdersBalances.sol";

/// The ETH/USDC band the first mainnet order sits in, read on chain around
/// the order's life. `ethereum-ekubo-v3-limit-orders/src/tests.rs`
/// (`test_the_mainnet_order_is_created_updated_and_deleted`,
/// `test_a_band_is_one_bitmap_word_of_one_book_of_one_contract`) derives the
/// same sizes and the same id from the recorded storage.
contract EkuboV3LimitOrdersBalancesTest is Test {
    address constant LIMIT_ORDERS = 0x4595274Bb18Aaa81FEFCF9e4dbCB018dd0D4b05A;
    address constant ETH = address(0);
    address constant USDC = 0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48;
    /// Bitmap word 31969 of the ETH/USDC book: levels -204544 to -204289.
    bytes32 constant BAND =
        0xa66163bb054a0387d267bc86cce7e6f6c8f44157f4cc4438bc90cf669df5aa17;
    int32 constant MIN_LEVEL = -204544;
    int32 constant MAX_LEVEL = -204289;
    /// The level of the mainnet ask.
    int32 constant ASK_LEVEL = -204355;
    /// The ask is placed in 26673776 with 0.0015 ETH, a take in 26674533
    /// leaves 346534910324616 wei of it, and 26674817 withdraws the rest.
    uint256 constant PLACED = 26_673_776;
    uint256 constant TAKEN = 26_674_533;
    uint256 constant WITHDRAWN = 26_674_817;
    /// `LimitOrdersStorageLayout.LEVELS_OFFSET` and `LEVEL_INDEX_OFFSET`.
    uint256 constant LEVELS_OFFSET =
        0xb82294549807ef52c6f5b5760b8d737ceb017955058f25534976edb072b412ef;
    int256 constant LEVEL_INDEX_OFFSET = 0x800000;

    EkuboV3LimitOrdersBalances lens;

    /// Forks at `blockNumber` and deploys the lens there.
    function at(uint256 blockNumber) internal {
        vm.createSelectFork(vm.rpcUrl("mainnet"), blockNumber);
        lens = new EkuboV3LimitOrdersBalances();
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

    /// The band's static attributes, as the package emits them.
    function attributes(int32 minLevel, int32 maxLevel)
        internal
        pure
        returns (IBalanceLens.Attribute[] memory list)
    {
        list = new IBalanceLens.Attribute[](3);
        list[0] = IBalanceLens.Attribute(
            "limit_orders", abi.encodePacked(LIMIT_ORDERS)
        );
        list[1] =
            IBalanceLens.Attribute("min_level", abi.encodePacked(minLevel));
        list[2] =
            IBalanceLens.Attribute("max_level", abi.encodePacked(maxLevel));
    }

    /// The mainnet band's balances of ETH and USDC.
    function balances() internal view returns (uint256 eth, uint256 usdc) {
        uint256[] memory amounts = lens.balances(
            abi.encodePacked(BAND),
            pair(ETH, USDC),
            attributes(MIN_LEVEL, MAX_LEVEL)
        );
        assertEq(amounts.length, 2);
        return (amounts[0], amounts[1]);
    }

    /// The id of the band of the ETH/USDC book that holds `level`.
    function bandOf(int32 level) internal pure returns (bytes memory) {
        uint256 word = uint256(int256(level) + LEVEL_INDEX_OFFSET) >> 8;
        return
            abi.encodePacked(
                keccak256(abi.encode(LIMIT_ORDERS, ETH, USDC, word))
            );
    }

    /// Writes a level of the ETH/USDC book: a head cohort of `total` with
    /// `remaining` unfilled, and `queued` behind it.
    function setLevel(
        bool bids,
        int32 level,
        uint256 total,
        uint256 remaining,
        uint256 queued
    ) internal {
        uint256 index = uint256(int256(level) + LEVEL_INDEX_OFFSET);
        uint256 head;
        unchecked {
            head = uint256(keccak256(abi.encode(ETH, USDC))) + LEVELS_OFFSET
                + (bids ? 1 << 25 : 0) + (index << 1);
        }
        // cohort 3, hasQueued, total, remaining (`types/levelHead.sol`).
        uint256 word = (3 << 225) | (queued == 0 ? 0 : 1 << 224)
            | (total << 112) | remaining;
        vm.store(LIMIT_ORDERS, bytes32(head), bytes32(word));
        vm.store(LIMIT_ORDERS, bytes32(head + 1), bytes32(queued));
    }

    function testTheBandIsEmptyBeforeTheOrder() public {
        at(PLACED - 1);
        (uint256 eth, uint256 usdc) = balances();
        assertEq(eth, 0);
        assertEq(usdc, 0);
    }

    function testTheBandHoldsTheOrder() public {
        at(PLACED);
        (uint256 eth, uint256 usdc) = balances();
        assertEq(eth, 1_500_000_000_000_000);
        assertEq(usdc, 0);
    }

    /// The taker's 1538098 micro USDC went to the maker's proceeds, which are
    /// not the band's.
    function testTheBandHoldsWhatTheTakeLeft() public {
        at(TAKEN);
        (uint256 eth, uint256 usdc) = balances();
        assertEq(eth, 346_534_910_324_616);
        assertEq(usdc, 0);
    }

    function testTheBandIsEmptyAfterTheWithdrawal() public {
        at(WITHDRAWN);
        (uint256 eth, uint256 usdc) = balances();
        assertEq(eth, 0);
        assertEq(usdc, 0);
    }

    function testTheAmountsFollowTheOrderOfTheTokens() public {
        at(TAKEN);
        uint256[] memory amounts = lens.balances(
            abi.encodePacked(BAND),
            pair(USDC, ETH),
            attributes(MIN_LEVEL, MAX_LEVEL)
        );
        assertEq(amounts.length, 2);
        assertEq(amounts[0], 0);
        assertEq(amounts[1], 346_534_910_324_616);
    }

    /// Every level of the band counts, on its side, with the cohort queued
    /// behind it, and what a filled head has left rather than its total.
    function testTheBandSumsBothSidesOfItsLevels() public {
        at(TAKEN);
        setLevel(false, MIN_LEVEL, 9e15, 2e15, 5e14);
        setLevel(false, MAX_LEVEL, 1e15, 1e15, 0);
        setLevel(true, MIN_LEVEL, 7e6, 7e6, 0);
        setLevel(true, -204_401, 4e6, 2e6, 1e6);
        setLevel(true, MAX_LEVEL, 3e6, 3e6, 0);
        (uint256 eth, uint256 usdc) = balances();
        assertEq(eth, 346_534_910_324_616 + 2e15 + 5e14 + 1e15);
        assertEq(usdc, 7e6 + 2e6 + 1e6 + 3e6);
    }

    /// The levels next to the band are another band's.
    function testTheBandLeavesOutTheLevelsNextToIt() public {
        at(TAKEN);
        setLevel(false, MIN_LEVEL - 1, 1e15, 1e15, 1e15);
        setLevel(false, MAX_LEVEL + 1, 1e15, 1e15, 1e15);
        setLevel(true, MIN_LEVEL - 1, 5e6, 5e6, 5e6);
        setLevel(true, MAX_LEVEL + 1, 5e6, 5e6, 5e6);
        (uint256 eth, uint256 usdc) = balances();
        assertEq(eth, 346_534_910_324_616);
        assertEq(usdc, 0);

        uint256[] memory below = lens.balances(
            bandOf(MIN_LEVEL - 1),
            pair(ETH, USDC),
            attributes(MIN_LEVEL - 256, MIN_LEVEL - 1)
        );
        assertEq(below[0], 2e15);
        assertEq(below[1], 10e6);
    }

    /// The bands the contract's range ends in hold fewer than 256 levels:
    /// -887228 to -887041 and 887040 to 887228.
    function testTheBandsAtTheEndsOfTheRange() public {
        at(TAKEN);
        setLevel(false, -887_228, 4e15, 4e15, 0);
        setLevel(true, -887_041, 6e6, 6e6, 0);
        uint256[] memory lowest = lens.balances(
            bandOf(-887_228), pair(ETH, USDC), attributes(-887_228, -887_041)
        );
        assertEq(lowest[0], 4e15);
        assertEq(lowest[1], 6e6);

        setLevel(false, 887_040, 8e15, 8e15, 0);
        setLevel(true, 887_228, 9e6, 9e6, 0);
        uint256[] memory highest = lens.balances(
            bandOf(887_228), pair(ETH, USDC), attributes(887_040, 887_228)
        );
        assertEq(highest[0], 8e15);
        assertEq(highest[1], 9e6);
    }

    function testAnIdOfAnotherBandReverts() public {
        at(TAKEN);
        bytes memory other = bandOf(MAX_LEVEL + 1);
        vm.expectRevert(
            abi.encodeWithSelector(
                EkuboV3LimitOrdersBalances.EkuboV3LimitOrdersBalances__NotTheBand
                    .selector,
                other,
                BAND
            )
        );
        lens.balances(other, pair(ETH, USDC), attributes(MIN_LEVEL, MAX_LEVEL));
    }

    function testAnIdThatIsNotAWordReverts() public {
        at(TAKEN);
        bytes memory id = abi.encodePacked(LIMIT_ORDERS);
        vm.expectRevert(
            abi.encodeWithSelector(
                EkuboV3LimitOrdersBalances.EkuboV3LimitOrdersBalances__NotTheBand
                    .selector,
                id,
                BAND
            )
        );
        lens.balances(id, pair(ETH, USDC), attributes(MIN_LEVEL, MAX_LEVEL));
    }

    function testLevelsOfTwoBitmapWordsRevert() public {
        at(TAKEN);
        vm.expectRevert(
            abi.encodeWithSelector(
                EkuboV3LimitOrdersBalances.EkuboV3LimitOrdersBalances__InvalidWindow
                    .selector,
                int256(MIN_LEVEL),
                int256(MAX_LEVEL) + 1
            )
        );
        lens.balances(
            abi.encodePacked(BAND),
            pair(ETH, USDC),
            attributes(MIN_LEVEL, MAX_LEVEL + 1)
        );
    }

    function testLevelsOutOfOrderRevert() public {
        at(TAKEN);
        vm.expectRevert(
            abi.encodeWithSelector(
                EkuboV3LimitOrdersBalances.EkuboV3LimitOrdersBalances__InvalidWindow
                    .selector,
                int256(MAX_LEVEL),
                int256(MIN_LEVEL)
            )
        );
        lens.balances(
            abi.encodePacked(BAND),
            pair(ETH, USDC),
            attributes(MAX_LEVEL, MIN_LEVEL)
        );
    }

    /// -887229 and 887229 are one past the contract's range.
    function testLevelsOutsideTheRangeRevert() public {
        at(TAKEN);
        vm.expectRevert(
            abi.encodeWithSelector(
                EkuboV3LimitOrdersBalances.EkuboV3LimitOrdersBalances__InvalidWindow
                    .selector,
                int256(-887_229),
                int256(-887_041)
            )
        );
        lens.balances(
            bandOf(-887_228), pair(ETH, USDC), attributes(-887_229, -887_041)
        );

        vm.expectRevert(
            abi.encodeWithSelector(
                EkuboV3LimitOrdersBalances.EkuboV3LimitOrdersBalances__InvalidWindow
                    .selector,
                int256(887_040),
                int256(887_229)
            )
        );
        lens.balances(
            bandOf(887_228), pair(ETH, USDC), attributes(887_040, 887_229)
        );
    }

    function testALevelThatIsNotAnInt32Reverts() public {
        at(TAKEN);
        IBalanceLens.Attribute[] memory list = attributes(MIN_LEVEL, MAX_LEVEL);
        bytes memory level = abi.encodePacked(int24(-204_544));
        list[1].value = level;
        vm.expectRevert(
            abi.encodeWithSelector(
                EkuboV3LimitOrdersBalances.EkuboV3LimitOrdersBalances__NotALevel
                    .selector,
                level
            )
        );
        lens.balances(abi.encodePacked(BAND), pair(ETH, USDC), list);
    }

    function testAMissingContractAttributeReverts() public {
        at(TAKEN);
        IBalanceLens.Attribute[] memory list = attributes(MIN_LEVEL, MAX_LEVEL);
        list[0].name = "balance_owner";
        vm.expectRevert(
            abi.encodeWithSelector(
                BalanceLens.MissingAttribute.selector, "limit_orders"
            )
        );
        lens.balances(abi.encodePacked(BAND), pair(ETH, USDC), list);
    }

    function testAComponentWithoutTwoTokensReverts() public {
        at(TAKEN);
        address[] memory tokens = new address[](3);
        vm.expectRevert(
            abi.encodeWithSelector(
                EkuboV3LimitOrdersBalances.EkuboV3LimitOrdersBalances__NotTwoTokens
                    .selector,
                3
            )
        );
        lens.balances(
            abi.encodePacked(BAND), tokens, attributes(MIN_LEVEL, MAX_LEVEL)
        );
    }

    /// An address without the contract's `sload` returns no data.
    function testAContractThatDoesNotExposeItsStorageReverts() public {
        at(TAKEN);
        IBalanceLens.Attribute[] memory list = attributes(MIN_LEVEL, MAX_LEVEL);
        address notABook = address(0xB00C);
        list[0].value = abi.encodePacked(notABook);
        uint256 word = uint256(int256(MIN_LEVEL) + LEVEL_INDEX_OFFSET) >> 8;
        bytes memory id =
            abi.encodePacked(keccak256(abi.encode(notABook, ETH, USDC, word)));
        vm.expectRevert(
            abi.encodeWithSelector(
                EkuboV3LimitOrdersBalances.EkuboV3LimitOrdersBalances__StorageReadFailed
                    .selector,
                1024,
                0
            )
        );
        lens.balances(id, pair(ETH, USDC), list);
    }

    /// The call's gas for a band of 256 levels, each slot of it cold.
    function testGasOfAFullBand() public {
        at(TAKEN);
        bytes memory id = abi.encodePacked(BAND);
        address[] memory tokens = pair(ETH, USDC);
        IBalanceLens.Attribute[] memory list = attributes(MIN_LEVEL, MAX_LEVEL);
        uint256 before = gasleft();
        lens.balances(id, tokens, list);
        uint256 used = before - gasleft();
        assertLt(used, 3_000_000);
    }
}
