// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {TychoRouterTestSetup} from "../TychoRouterTestSetup.sol";
import {TychoRouter__NegativeSlippage} from "@src/TychoRouterV3.sol";
import {BaibaiExecutor} from "@src/executors/BaibaiExecutor.sol";
import {TransferManager} from "@src/TransferManager.sol";

/// @dev BaiBai v2.2 router (`BaibaiRouterV2`) behind the live `BaibaiEntrypoint` proxy.
interface IBaibaiRouterV2 {
    function quoteFor(
        address base,
        address tokenIn,
        uint256 amountIn,
        address taker
    ) external view returns (uint256 amountOut, uint256 fee);
    function vaultsFor(address base) external view returns (address[] memory);
}

/// @dev BaiBai v2.2 immutable `PropVault` views and owner-gated surcharge setter.
///      `PairConfig` has 28 static fields encoded as 28 contiguous 32-byte words.
interface IPropVault {
    struct TokenState {
        int128 cumAtoms;
        uint128 protocolFeesOwed;
        uint128 bucketAvail;
        uint128 bucketCap;
        uint64 refillRatePerSec;
        uint40 lastRefillTs;
    }

    struct PairStateView {
        bytes32[28] config;
        TokenState baseState;
        TokenState quoteState;
        uint256 word;
        int256 netAtoms;
        uint256 freeBaseBalance;
        uint256 freeQuoteBalance;
        bool b20Paused;
        bytes quoteData;
    }

    function owner() external view returns (address);
    function setCallerSurcharge(address caller, address base, uint32 pips)
        external;
    function callerSurchargePips(address caller, address base)
        external
        view
        returns (uint32);
    function priorityFeePips(address base, uint256 tip)
        external
        view
        returns (uint256);
    function quoteAt(
        address base,
        address tokenIn,
        uint256 amountIn,
        address taker,
        uint256 blockNumber,
        uint256 tip
    ) external view returns (uint256 amountOut, uint256 fee);
    function getPairState(address base)
        external
        view
        returns (PairStateView memory);
}

/// @dev `PropVault`'s revert for a quote past `maxAgeBlocks`.
error QuoteExpired(uint256 age, uint256 maxAge);

contract BaibaiTest is TychoRouterTestSetup {
    /// @dev The Rust-encoded single-swap calldata per direction, read once in `setUp`: each read
    ///      parses the whole calldata file into memory that a test never frees, so a test that
    ///      swaps many times ran out of gas as the file grew.
    bytes private _sellBaseCallData;
    bytes private _buyBaseCallData;

    BaibaiExecutor public baibaiExecutor;
    address internal constant BAIBAI_ENTRYPOINT =
        0x98c1D9E102Eb2806D902b13186BDc7892aC4fFBa;
    address constant MAJORS_VAULT = 0x96386042B06da6886a0d815c56Dc52f5500c3F5c;
    address constant BASE = 0x4200000000000000000000000000000000000006;
    address constant QUOTE = 0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913;
    address constant CBBTC = 0xcbB7C0000aB88B473b1f5aFd9ef808440eed33Bf;
    /// @dev Where the executor is placed: derived from its name, so deployments the shared
    ///      setup adds do not move it, and the Rust-encoded calldata
    ///      (config/test_executor_addresses.json) keeps addressing it.
    address constant BAIBAI_EXECUTOR =
        address(uint160(uint256(keccak256("tycho.test.BaibaiExecutor"))));

    function setUp() public override {
        super.setUp();
        deployExecutorAt(
            "BaibaiExecutor.sol:BaibaiExecutor",
            abi.encode(BAIBAI_ENTRYPOINT),
            BAIBAI_EXECUTOR
        );
        baibaiExecutor = BaibaiExecutor(BAIBAI_EXECUTOR);
        _sellBaseCallData = loadCallDataFromFile(
            "test_single_encoding_strategy_baibai_sell_base"
        );
        _buyBaseCallData = loadCallDataFromFile(
            "test_single_encoding_strategy_baibai_buy_base"
        );
    }

    function getChain() public pure override returns (string memory) {
        return "base";
    }

    function getForkBlock() public pure override returns (uint256) {
        // Post BaiBai v2.2 cutover (BaibaiRouterV2 + immutable PropVaults) and the same block the
        // simulation fixture live_64740000.json was recorded at.
        return 64_740_000;
    }

    /// @dev Output token and debit destination are derived for both swap directions.
    function testTransferData() public view {
        for (uint8 sell; sell < 2; ++sell) {
            (
                TransferManager.TransferType kind,
                address receiver,
                address tokenIn,
                address tokenOut,
                bool outputToRouter
            ) = baibaiExecutor.getTransferData(abi.encodePacked(BASE, sell));
            assertEq(
                uint8(kind),
                uint8(TransferManager.TransferType.ProtocolWillDebit)
            );
            assertEq(receiver, BAIBAI_ENTRYPOINT);
            assertEq(tokenIn, sell == 1 ? BASE : QUOTE);
            assertEq(tokenOut, sell == 1 ? QUOTE : BASE);
            assertFalse(outputToRouter);
        }
        assertEq(baibaiExecutor.fundsExpectedAddress(""), address(this));
    }

    /// @dev An entrypoint that names no quote token cannot route a swap either way.
    function testEntrypointWithoutQuoteTokenIsRefused() public {
        vm.mockCall(
            BAIBAI_ENTRYPOINT,
            abi.encodeWithSignature("quoteToken()"),
            abi.encode(address(0))
        );
        vm.expectRevert(BaibaiExecutor.BaibaiExecutor__ZeroQuoteToken.selector);
        new BaibaiExecutor(BAIBAI_ENTRYPOINT);
    }

    /// @dev Rejects truncation, extra bytes, nonboolean direction and invalid base tokens.
    function testInvalidData() public {
        bytes[5] memory invalid = [
            bytes(""),
            abi.encodePacked(BASE),
            abi.encodePacked(BASE, uint16(1)),
            abi.encodePacked(BASE, uint8(2)),
            abi.encodePacked(QUOTE, uint8(0))
        ];
        for (uint256 i; i < invalid.length; ++i) {
            vm.expectRevert(BaibaiExecutor.BaibaiExecutor__InvalidData.selector);
            baibaiExecutor.getTransferData(invalid[i]);
        }
        vm.expectRevert(BaibaiExecutor.BaibaiExecutor__InvalidData.selector);
        baibaiExecutor.getTransferData(abi.encodePacked(address(0), uint8(1)));
    }

    function _setSurcharge(address taker, uint32 pips) internal {
        vm.prank(IPropVault(MAJORS_VAULT).owner());
        IPropVault(MAJORS_VAULT).setCallerSurcharge(taker, BASE, pips);
    }

    /// @dev A router swap that fills at exactly the entrypoint's surcharge-free quote.
    function _swap(bool sellBase, uint256 amount)
        internal
        returns (uint256 received)
    {
        (uint256 expected,) = IBaibaiRouterV2(BAIBAI_ENTRYPOINT)
            .quoteFor(BASE, sellBase ? BASE : QUOTE, amount, tychoRouterAddr);
        assertGt(expected, 0);
        received = _swapUnchecked(sellBase, amount);
        assertEq(received, expected);
    }

    /// @dev A router swap through the Rust-encoded calldata, checking that the receiver gets
    ///      what the router reports and nothing is left at the router, whatever the price.
    function _swapUnchecked(bool sellBase, uint256 amount)
        internal
        returns (uint256 received)
    {
        return _swapUncheckedWithCallData(
            sellBase, amount, sellBase ? _sellBaseCallData : _buyBaseCallData
        );
    }

    function _swapUncheckedWithCallData(
        bool sellBase,
        uint256 amount,
        bytes memory callData
    ) internal returns (uint256 received) {
        address input = sellBase ? BASE : QUOTE;
        address output = sellBase ? QUOTE : BASE;
        deal(input, BOB, amount);
        uint256 beforeBalance = IERC20(output).balanceOf(BOB);
        uint256 custodyBefore = IERC20(input).balanceOf(MAJORS_VAULT);
        vm.startPrank(BOB);
        IERC20(input).approve(tychoRouterAddr, amount);
        (bool success, bytes memory result) = tychoRouterAddr.call(callData);
        assertTrue(success, "Rust-encoded BaiBai swap failed");
        received = abi.decode(result, (uint256));
        vm.stopPrank();
        assertEq(IERC20(output).balanceOf(BOB) - beforeBalance, received);
        assertEq(IERC20(input).balanceOf(BOB), 0);
        assertEq(IERC20(input).balanceOf(MAJORS_VAULT) - custodyBefore, amount);
        assertEq(IERC20(input).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(output).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(input).allowance(tychoRouterAddr, BAIBAI_ENTRYPOINT), 0);
    }

    /// @dev Both directions pass through the real router, v2.2 entrypoint and MajorsVault.
    function testRouterBothDirections() public {
        address[] memory vaults =
            IBaibaiRouterV2(BAIBAI_ENTRYPOINT).vaultsFor(BASE);
        assertEq(vaults.length, 1);
        assertEq(vaults[0], MAJORS_VAULT);
        _swap(true, 1e16);
        _swap(false, 10e6);
    }

    /// @dev The surcharge charged is the router's, whatever the vault sets it to; end-user
    ///      surcharges do not apply. The router is charged the vault's cap of 100,000 pips (10%).
    function testRouterFeeIdentity() public {
        _setSurcharge(BOB, 100_000);
        _setSurcharge(tychoRouterAddr, 0);
        _swap(true, 1e16);
        _swap(false, 10e6);
        _setSurcharge(tychoRouterAddr, 100_000);
        assertEq(
            IPropVault(MAJORS_VAULT).callerSurchargePips(tychoRouterAddr, BASE),
            100_000,
            "10% surcharge in pips"
        );
        _swap(true, 1e16);
        _swap(false, 10e6);
    }

    /// @dev The route's existing minimum output rejects a surcharge increase after quoting.
    function testFeeIncreaseRespectsMinOutput() public {
        (uint256 beforeFee,) = IBaibaiRouterV2(BAIBAI_ENTRYPOINT)
            .quoteFor(BASE, BASE, 1e16, tychoRouterAddr);
        _setSurcharge(tychoRouterAddr, 100_000);
        _assertSellReverts(
            BASE, 1e16, beforeFee, TychoRouter__NegativeSlippage.selector
        );
    }

    /// @dev BaiBai as the second hop: cbBTC -> (Aerodrome Slipstreams) -> USDC -> (BaiBai WETH) ->
    ///      WETH. The router approves the entrypoint for the USDC the first hop paid it, and the
    ///      BaiBai leg fills at its exact surcharge-free quote.
    function testSequentialRouteThroughTwoPairs() public {
        uint256 amount = 100_000;
        uint256 snapshot = vm.snapshotState();
        deal(CBBTC, BOB, amount);
        uint256 beforeBalance = IERC20(BASE).balanceOf(BOB);
        uint256 wethCustodyBefore = IERC20(BASE).balanceOf(MAJORS_VAULT);
        uint256 usdcCustodyBefore = IERC20(QUOTE).balanceOf(MAJORS_VAULT);
        vm.startPrank(BOB);
        IERC20(CBBTC).approve(tychoRouterAddr, amount);
        (bool success, bytes memory result) = tychoRouterAddr.call(
            loadCallDataFromFile("test_sequential_encoding_strategy_baibai")
        );
        vm.stopPrank();
        assertTrue(success, "Rust-encoded BaiBai route failed");
        uint256 received = abi.decode(result, (uint256));
        uint256 usdcPaid =
            IERC20(QUOTE).balanceOf(MAJORS_VAULT) - usdcCustodyBefore;
        assertGt(usdcPaid, 0);
        assertEq(IERC20(BASE).balanceOf(BOB) - beforeBalance, received);
        assertEq(IERC20(CBBTC).balanceOf(BOB), 0);
        assertEq(
            wethCustodyBefore - IERC20(BASE).balanceOf(MAJORS_VAULT), received
        );
        assertEq(IERC20(CBBTC).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(QUOTE).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(BASE).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(QUOTE).allowance(tychoRouterAddr, BAIBAI_ENTRYPOINT), 0);

        // Verify the second hop's output matches Entrypoint.quoteFor at the pre-swap state.
        vm.revertToState(snapshot);
        (uint256 expected,) = IBaibaiRouterV2(BAIBAI_ENTRYPOINT)
            .quoteFor(BASE, QUOTE, usdcPaid, tychoRouterAddr);
        assertEq(received, expected);
    }

    /// @dev In v2.2, priority fees up to `priorityTipFloorMwei` (25 Mwei = 0.025 gwei) add no
    ///      surcharge; above it the vault adds `priorityPipsPerMwei` (100 pips = 1 bp) per extra
    ///      Mwei up to `priorityCapPips` (2,500 pips = 25 bps, reached at 50 Mwei). The basefee
    ///      plays no part, and `quoteAt(block.number, tip)` matches executed output wei for wei.
    function testPrioritySurchargeScalesWithThePriorityFee() public {
        IPropVault.PairStateView memory st =
            IPropVault(MAJORS_VAULT).getPairState(BASE);
        uint256 floorMwei = uint256(st.config[20]);
        uint256 pipsPerMwei = uint256(st.config[21]);
        uint256 capPips = uint256(st.config[22]);
        assertEq(floorMwei, 25, "priorityTipFloorMwei");
        assertEq(pipsPerMwei, 100, "priorityPipsPerMwei");
        assertEq(capPips, 2500, "priorityCapPips");

        uint256 floorWei = floorMwei * 1e6;
        uint256[5] memory tips = [
            uint256(0),
            floorWei,
            floorWei + 1e6 + 9_999,
            floorWei + 25e6,
            floorWei + 25e6 + 1e9
        ];
        uint256[5] memory expectedPips = [uint256(0), 0, 100, capPips, capPips];
        uint256[2] memory basefees = [uint256(0), 5_000_000];
        for (uint256 t; t < tips.length; ++t) {
            assertEq(
                IPropVault(MAJORS_VAULT).priorityFeePips(BASE, tips[t]),
                expectedPips[t]
            );
        }
        for (uint8 sell; sell < 2; ++sell) {
            bytes memory callData =
                sell == 1 ? _sellBaseCallData : _buyBaseCallData;
            for (uint256 b; b < basefees.length; ++b) {
                for (uint256 t; t < tips.length; ++t) {
                    _assertPriorityTip(
                        sell == 1, basefees[b], tips[t], callData
                    );
                }
            }
        }
        // A route quoted at tip <= 25 Mwei reverts when submitted with a higher tip.
        (uint256 zeroTipQuote,) = IBaibaiRouterV2(BAIBAI_ENTRYPOINT)
            .quoteFor(BASE, BASE, 1e16, tychoRouterAddr);
        vm.fee(5_000_000);
        vm.txGasPrice(5_000_000 + floorWei + 1e6);
        _assertSellReverts(
            BASE, 1e16, zeroTipQuote, TychoRouter__NegativeSlippage.selector
        );
    }

    function _assertPriorityTip(
        bool sellBase,
        uint256 basefee,
        uint256 tip,
        bytes memory callData
    ) internal {
        uint256 amount = sellBase ? 1e16 : 10e6;
        address input = sellBase ? BASE : QUOTE;
        address output = sellBase ? QUOTE : BASE;
        (uint256 expected,) = IPropVault(MAJORS_VAULT)
            .quoteAt(
                BASE, input, amount, tychoRouterAddr, vm.getBlockNumber(), tip
            );
        if (tip <= 25e6) {
            (uint256 noTip,) = IBaibaiRouterV2(BAIBAI_ENTRYPOINT)
                .quoteFor(BASE, input, amount, tychoRouterAddr);
            assertEq(expected, noTip);
        }
        uint256 snapshot = vm.snapshotState();
        vm.fee(basefee);
        vm.txGasPrice(basefee + tip);
        uint256 custodyBefore = IERC20(output).balanceOf(MAJORS_VAULT);
        assertEq(
            _swapUncheckedWithCallData(sellBase, amount, callData), expected
        );
        assertEq(
            custodyBefore - IERC20(output).balanceOf(MAJORS_VAULT), expected
        );
        vm.revertToState(snapshot);
    }

    /// @dev In v2.2, quotes age by block number: a word fills through `blockStamp + maxAgeBlocks`
    ///      inclusive (with the age cliff + slope fee applied) and reverts `QuoteExpired` one
    ///      block later.
    function testQuoteFillsUntilMaxAgeBlocksInclusive() public {
        IPropVault.PairStateView memory st =
            IPropVault(MAJORS_VAULT).getPairState(BASE);
        uint256 blockStamp = uint32(st.word >> 224);
        uint256 maxAgeBlocks = uint256(st.config[19]);
        assertGt(maxAgeBlocks, 0);

        uint256 snapshot = vm.snapshotState();
        vm.roll(blockStamp + maxAgeBlocks);
        (uint256 expected,) = IBaibaiRouterV2(BAIBAI_ENTRYPOINT)
            .quoteFor(BASE, BASE, 1e16, tychoRouterAddr);
        assertGt(expected, 0);
        uint256 beforeBalance = IERC20(QUOTE).balanceOf(BOB);
        _sell(BASE, 1e16, expected);
        assertEq(IERC20(QUOTE).balanceOf(BOB) - beforeBalance, expected);
        vm.revertToState(snapshot);

        vm.roll(blockStamp + maxAgeBlocks + 1);
        _assertSellReverts(BASE, 1e16, 1, QuoteExpired.selector);
    }

    /// @dev Sells `amount` of `base` for the quote token through the router, at no less than
    ///      `minOutput`.
    function _sell(address base, uint256 amount, uint256 minOutput) internal {
        deal(base, BOB, amount);
        vm.startPrank(BOB);
        IERC20(base).approve(tychoRouterAddr, amount);
        bytes memory swap = encodeSingleSwap(
            address(baibaiExecutor), abi.encodePacked(base, uint8(1))
        );
        tychoRouter.singleSwap(
            amount, base, QUOTE, minOutput, minOutput, BOB, noClientFee(), swap
        );
        vm.stopPrank();
    }

    function _assertSellReverts(
        address base,
        uint256 amount,
        uint256 minOutput,
        bytes4 reason
    ) internal {
        deal(base, BOB, amount);
        vm.startPrank(BOB);
        IERC20(base).approve(tychoRouterAddr, amount);
        bytes memory swap = encodeSingleSwap(
            address(baibaiExecutor), abi.encodePacked(base, uint8(1))
        );
        uint256 custodyBefore = IERC20(base).balanceOf(MAJORS_VAULT);
        vm.expectPartialRevert(reason);
        tychoRouter.singleSwap(
            amount, base, QUOTE, minOutput, minOutput, BOB, noClientFee(), swap
        );
        vm.stopPrank();
        assertEq(IERC20(base).balanceOf(BOB), amount);
        assertEq(IERC20(base).balanceOf(MAJORS_VAULT), custodyBefore);
        assertEq(IERC20(base).allowance(tychoRouterAddr, BAIBAI_ENTRYPOINT), 0);
    }
}
