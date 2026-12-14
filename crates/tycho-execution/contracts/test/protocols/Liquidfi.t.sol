// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {Vm} from "forge-std/Vm.sol";
import {console} from "forge-std/console.sol";
import {MockERC20} from "forge-std/mocks/MockERC20.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {TychoRouterTestSetup} from "../TychoRouterTestSetup.sol";
import {TestUtils} from "../TestUtils.sol";
import {ALICE_PK, Constants} from "../Constants.sol";
import {
    LiquidfiExecutor,
    ILiquidfiEntry
} from "@src/executors/LiquidfiExecutor.sol";
import {TransferManager} from "@src/TransferManager.sol";
import {
    ClientFeeParams,
    TychoRouterV3,
    TychoRouter__NegativeSlippage
} from "@src/TychoRouterV3.sol";
import {LIQUIDFI_ENTRY, LiquidfiDeployment} from "../deployments/Liquidfi.sol";
import {UniswapV3Deployment} from "../deployments/UniswapV3.sol";

/// @dev Records the call it gets and pays a fixed output from its own
/// balance, like LiquidFi's entry paying from its vault.
contract MockLiquidfiEntry is ILiquidfiEntry {
    address public fromToken;
    address public toToken;
    uint256 public minAmountOut;
    address public receiver;
    bytes public data;
    uint256 public amountIn;
    uint256 public payout;
    /// @dev Whether swaps revert, and then whether only those carrying data.
    bool public reverts;
    bool public revertsOnlyWithData;
    /// @dev The revert data, returned as it is.
    bytes public revertData;

    function setPayout(uint256 payout_) external {
        payout = payout_;
    }

    /// @dev Reverts swaps that carry a voucher with `reason`.
    function setRefusal(bytes memory reason) external {
        (reverts, revertsOnlyWithData, revertData) = (true, true, reason);
    }

    /// @dev Reverts every swap with `reason`.
    function setFailure(bytes memory reason) external {
        (reverts, revertsOnlyWithData, revertData) = (true, false, reason);
    }

    function swapWithContractBalance(
        address fromToken_,
        address toToken_,
        uint256 minAmountOut_,
        address receiver_,
        bytes calldata data_
    ) external returns (uint256, uint256) {
        if (reverts && (data_.length > 0 || !revertsOnlyWithData)) {
            bytes memory reason = revertData;
            assembly {
                revert(add(reason, 32), mload(reason))
            }
        }
        fromToken = fromToken_;
        toToken = toToken_;
        minAmountOut = minAmountOut_;
        receiver = receiver_;
        data = data_;
        amountIn = IERC20(fromToken_).balanceOf(address(this));
        IERC20(toToken_).transfer(receiver_, payout);
        return (amountIn, payout);
    }
}

contract LiquidfiExecutorTest is TestUtils, Constants {
    LiquidfiExecutor internal executor;
    MockLiquidfiEntry internal entry;
    address internal constant TOKEN_IN = address(0x1111);
    address internal constant TOKEN_OUT = address(0x2222);
    address internal constant NATIVE =
        0xEeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE;

    function setUp() public {
        deployCodeTo("MockERC20.sol:MockERC20", TOKEN_IN);
        MockERC20(TOKEN_IN).initialize("In", "IN", 18);
        deployCodeTo("MockERC20.sol:MockERC20", TOKEN_OUT);
        MockERC20(TOKEN_OUT).initialize("Out", "OUT", 6);
        entry = new MockLiquidfiEntry();
        executor = new LiquidfiExecutor(address(entry));
        deal(TOKEN_OUT, address(entry), 1e30);
    }

    function _data(address tokenIn, address tokenOut)
        internal
        pure
        returns (bytes memory)
    {
        return abi.encodePacked(tokenIn, tokenOut);
    }

    function testZeroEntryIsRefused() public {
        vm.expectRevert(LiquidfiExecutor.LiquidfiExecutor__ZeroAddress.selector);
        new LiquidfiExecutor(address(0));
    }

    function testTransferData() public view {
        (
            TransferManager.TransferType kind,
            address receiver,
            address tokenIn,
            address tokenOut,
            bool outputToRouter
        ) = executor.getTransferData(_data(TOKEN_IN, TOKEN_OUT));
        assertEq(uint8(kind), uint8(TransferManager.TransferType.Transfer));
        assertEq(receiver, address(entry));
        assertEq(tokenIn, TOKEN_IN);
        assertEq(tokenOut, TOKEN_OUT);
        assertFalse(outputToRouter);
        assertEq(executor.fundsExpectedAddress(""), address(entry));
    }

    function testTooShortDataIsRefused() public {
        bytes memory data = abi.encodePacked(TOKEN_IN, bytes19(0));
        vm.expectRevert(
            LiquidfiExecutor.LiquidfiExecutor__InvalidDataLength.selector
        );
        executor.getTransferData(data);
        vm.expectRevert(
            LiquidfiExecutor.LiquidfiExecutor__InvalidDataLength.selector
        );
        executor.swap(1, data, BOB);
    }

    function testInvalidTokens() public {
        bytes[5] memory invalid = [
            _data(TOKEN_IN, TOKEN_IN),
            _data(address(0), TOKEN_OUT),
            _data(TOKEN_IN, address(0)),
            _data(NATIVE, TOKEN_OUT),
            _data(TOKEN_IN, NATIVE)
        ];
        for (uint256 i; i < invalid.length; ++i) {
            vm.expectRevert(
                LiquidfiExecutor.LiquidfiExecutor__InvalidToken.selector
            );
            executor.swap(1, invalid[i], BOB);
        }
    }

    function testZeroAmountIsRefused() public {
        vm.expectRevert(LiquidfiExecutor.LiquidfiExecutor__ZeroAmount.selector);
        executor.swap(0, _data(TOKEN_IN, TOKEN_OUT), BOB);
    }

    /// @dev The entry gets the swap's tokens, the receiver, no minimum (the
    /// route's `minAmountOut` is the price check) and empty data.
    function testForwardsTheSwap() public {
        entry.setPayout(7);
        deal(TOKEN_IN, address(entry), 3);
        executor.swap(3, _data(TOKEN_IN, TOKEN_OUT), BOB);
        assertEq(entry.fromToken(), TOKEN_IN);
        assertEq(entry.toToken(), TOKEN_OUT);
        assertEq(entry.receiver(), BOB);
        assertEq(entry.minAmountOut(), 0);
        assertEq(entry.data(), "");
        assertEq(entry.amountIn(), 3);
        assertEq(IERC20(TOKEN_OUT).balanceOf(BOB), 7);
    }

    /// @dev Bytes after the tokens reach the entry unchanged as its `data`.
    function testForwardsTrailingBytesAsData() public {
        bytes memory voucher = hex"0badc0ffee";
        deal(TOKEN_IN, address(entry), 3);
        executor.swap(
            3, abi.encodePacked(_data(TOKEN_IN, TOKEN_OUT), voucher), BOB
        );
        assertEq(entry.data(), voucher);
    }

    /// @dev The venue's voucher refusals, spelled out from the verified
    /// `ILiquidFiPricing` rather than taken from the executor, and each found
    /// in the live pricing implementation's bytecode on BSC and Base.
    function _voucherRefusals() internal pure returns (bytes4[8] memory) {
        return [
            bytes4(keccak256("DiscountExpired()")),
            bytes4(keccak256("DiscountExceedsCap()")),
            bytes4(keccak256("DiscountCallerMismatch()")),
            bytes4(keccak256("DiscountOriginMismatch()")),
            bytes4(keccak256("DiscountTokenMismatch()")),
            bytes4(keccak256("VoucherAlreadyUsed()")),
            bytes4(keccak256("SingleUseVoucherRequiresOrigin()")),
            bytes4(keccak256("InvalidDiscountSignature()"))
        ];
    }

    /// @dev A voucher the venue refuses, for any of its refusals, does not
    /// revert the swap: it is made again without the voucher, at the standard
    /// price, and the refusal is recorded.
    function testRetriesWithoutAVoucherForEveryRefusal() public {
        bytes4[8] memory refusals = _voucherRefusals();
        entry.setPayout(7);
        for (uint256 i = 0; i < refusals.length; i++) {
            entry.setRefusal(abi.encodePacked(refusals[i]));
            deal(TOKEN_IN, address(entry), 3);
            uint256 before = IERC20(TOKEN_OUT).balanceOf(BOB);
            vm.expectEmit(address(executor));
            emit LiquidfiExecutor.LiquidfiVoucherRefused(refusals[i]);
            executor.swap(
                3, abi.encodePacked(_data(TOKEN_IN, TOKEN_OUT), hex"0bad"), BOB
            );
            assertEq(entry.data(), "");
            assertEq(entry.amountIn(), 3);
            assertEq(IERC20(TOKEN_OUT).balanceOf(BOB) - before, 7);
        }
    }

    /// @dev Any other revert of a swap carrying a voucher reverts as it is.
    function testOtherRevertsOfAVoucherSwapPassThrough() public {
        bytes memory exceedsCapacity =
            abi.encodeWithSelector(bytes4(keccak256("ExceedsCapacity()")));
        entry.setRefusal(exceedsCapacity);
        deal(TOKEN_IN, address(entry), 3);
        vm.expectRevert(exceedsCapacity);
        executor.swap(
            3, abi.encodePacked(_data(TOKEN_IN, TOKEN_OUT), hex"0bad"), BOB
        );
    }

    /// @dev Only a refusal's bare selector is a refusal: one followed by
    /// arguments, or a revert with no data at all, reverts as it is.
    function testRevertsThatAreNotABareRefusalPassThrough() public {
        bytes[2] memory reasons = [
            abi.encodeWithSelector(
                bytes4(keccak256("DiscountExpired()")), uint256(1)
            ),
            bytes("")
        ];
        for (uint256 i = 0; i < reasons.length; i++) {
            entry.setRefusal(reasons[i]);
            deal(TOKEN_IN, address(entry), 3);
            vm.expectRevert(reasons[i]);
            executor.swap(
                3, abi.encodePacked(_data(TOKEN_IN, TOKEN_OUT), hex"0bad"), BOB
            );
        }
    }

    /// @dev A swap without a voucher reverts as the venue does.
    function testARevertWithoutAVoucherPassesThrough() public {
        bytes memory stalePrice =
            abi.encodeWithSelector(bytes4(keccak256("StalePrice()")));
        entry.setFailure(stalePrice);
        deal(TOKEN_IN, address(entry), 3);
        vm.expectRevert(stalePrice);
        executor.swap(3, _data(TOKEN_IN, TOKEN_OUT), BOB);
    }

    /// @dev The Rust encoder's bytes decode to its tokens: WBNB for USDT.
    function testDecodesRustEncodedData() public view {
        (,, address tokenIn, address tokenOut,) = executor.getTransferData(
            loadCallDataFromFile("test_encode_liquidfi")
        );
        assertEq(tokenIn, 0xbb4CdB9CBd36B01bD1cBaEBF2De08d9173bc095c);
        assertEq(tokenOut, 0x55d398326f99059fF775485246999027B3197955);
    }
}

/// @dev The entry's quote views, without and with a discount voucher.
interface ILiquidfiQuoter {
    function quoteExactInput(address fromToken, address toToken, uint256 amount)
        external
        view
        returns (uint256);

    function quoteExactInput(
        address fromToken,
        address toToken,
        uint256 amount,
        bytes calldata data
    ) external view returns (uint256);
}

/// @dev The pricing contract's public voucher functions, from its verified
/// interface.
interface ILiquidfiVoucherPricing {
    struct DiscountVoucher {
        address caller;
        address origin;
        address fromToken;
        address toToken;
        uint256 discountMillibps;
        uint256 nonce;
        uint256 deadline;
    }

    function setSigner(address[] calldata signers, bool[] calldata isSigners)
        external;

    function hashDiscountVoucher(DiscountVoucher calldata voucher)
        external
        view
        returns (bytes32);
}

/// @dev Swaps through a TychoRouter on a fork, the shared setup's fresh one or
/// the chain's production one, and checks each output against the entry's
/// quote at the fork block, which the simulation samples.
abstract contract LiquidfiForkTest is TychoRouterTestSetup, LiquidfiDeployment {
    /// @dev Pays every pair's output; the entry draws on it with an allowance.
    address internal constant VAULT =
        0x8d6fCF96253cD9C828b7C5D37eBcC1E1F0D7aA5e;
    /// @dev Holds EXECUTOR_SETTER_ROLE on the production TychoRouter of each
    /// chain these tests fork, at their fork blocks.
    address internal constant PRODUCTION_EXECUTOR_SETTER =
        0x613112ACD43d95d4bE257Dae562Fb8Ea4d7ED455;
    bytes4 internal constant EXCEEDS_CAPACITY =
        bytes4(keccak256("ExceedsCapacity()"));
    bytes4 internal constant DISCOUNT_CALLER_MISMATCH =
        bytes4(keccak256("DiscountCallerMismatch()"));
    bytes4 internal constant DISCOUNT_EXPIRED =
        bytes4(keccak256("DiscountExpired()"));
    bytes4 internal constant INSUFFICIENT_VAULT_BALANCE =
        bytes4(keccak256("InsufficientVaultBalance()"));
    bytes4 internal constant STALE_PRICE = bytes4(keccak256("StalePrice()"));
    /// @dev The pricing contract and its owner on both chains, which can add
    /// voucher signers.
    address internal constant PRICING =
        0x19F45175E813338fc79E972601a0ceC7182BdDc8;
    address internal constant PRICING_OWNER =
        0x0451b8C0079d4e515442dAEa146345Ae1C81CE4e;
    /// @dev A voucher signer these tests register in place of PancakeSwap's.
    uint256 internal constant SIGNER_PK = uint256(keccak256("liquidfi signer"));
    /// @dev A discount of 1 bp in the venue's unit. The unit is 2000 per bp,
    /// not the 1000 `discountMillibps` suggests: PancakeSwap's voucher
    /// documentation defines it so, and the live Base grant of 100 is 0.05 bp.
    uint256 internal constant ONE_BP = 2000;

    /// @dev The router the swaps go through.
    TychoRouterV3 internal router;

    /// @dev The chain's TychoRouter, as config/router_addresses.json lists it.
    function productionRouter() internal pure virtual returns (address);

    function setUp() public virtual override {
        super.setUp();
        router = TychoRouterV3(payable(tychoRouterAddr));
    }

    function _data(address tokenIn, address tokenOut)
        internal
        pure
        returns (bytes memory)
    {
        return abi.encodePacked(tokenIn, tokenOut);
    }

    /// @dev Adds `amount` of `token` to the vault, which at the fork blocks
    /// holds too little of some outputs to fill a test-sized swap.
    function _stock(address token, uint256 amount) internal {
        deal(token, VAULT, IERC20(token).balanceOf(VAULT) + amount);
    }

    function _quote(address tokenIn, address tokenOut, uint256 amountIn)
        internal
        view
        returns (uint256)
    {
        return ILiquidfiQuoter(LIQUIDFI_ENTRY)
            .quoteExactInput(tokenIn, tokenOut, amountIn);
    }

    function _quote(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        bytes memory pricingData
    ) internal view returns (uint256) {
        return ILiquidfiQuoter(LIQUIDFI_ENTRY)
            .quoteExactInput(tokenIn, tokenOut, amountIn, pricingData);
    }

    /// @dev A reusable voucher (no origin, nonce zero) for `caller` selling
    /// `tokenIn` for `tokenOut`, as the voucher service returns its
    /// `pricingData`, signed by a signer the test registers on the pricing
    /// contract through its owner.
    function _voucher(
        address caller,
        address tokenIn,
        address tokenOut,
        uint256 discountMillibps,
        uint256 deadline
    ) internal returns (bytes memory) {
        address[] memory signers = new address[](1);
        signers[0] = vm.addr(SIGNER_PK);
        bool[] memory enabled = new bool[](1);
        enabled[0] = true;
        vm.prank(PRICING_OWNER);
        ILiquidfiVoucherPricing(PRICING).setSigner(signers, enabled);
        ILiquidfiVoucherPricing.DiscountVoucher memory voucher =
            ILiquidfiVoucherPricing.DiscountVoucher(
                caller,
                address(0),
                tokenIn,
                tokenOut,
                discountMillibps,
                0,
                deadline
            );
        bytes32 digest =
            ILiquidfiVoucherPricing(PRICING).hashDiscountVoucher(voucher);
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(SIGNER_PK, digest);
        return abi.encode(voucher, abi.encodePacked(r, s, v));
    }

    /// @dev The router recorded, since `vm.recordLogs`, that the venue refused
    /// a voucher with `refusal`.
    function _assertRefusalRecorded(bytes4 refusal) internal {
        Vm.Log[] memory logs = vm.getRecordedLogs();
        uint256 found;
        for (uint256 i = 0; i < logs.length; i++) {
            if (
                logs[i].emitter == address(router)
                    && logs[i].topics[0]
                        == LiquidfiExecutor.LiquidfiVoucherRefused.selector
            ) {
                assertEq(logs[i].topics[1], bytes32(refusal));
                found++;
            }
        }
        assertEq(found, 1);
    }

    /// @dev Sells `amountIn` through the test router with `pricingData` after
    /// the tokens, as the encoder sends a voucher, and returns what BOB got.
    function _voucherSwap(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        bytes memory pricingData
    ) internal returns (uint256 received) {
        bytes memory swap = encodeSingleSwap(
            _liquidfiExecutor,
            abi.encodePacked(_data(tokenIn, tokenOut), pricingData)
        );
        deal(tokenIn, BOB, amountIn);
        vm.startPrank(BOB);
        IERC20(tokenIn).approve(address(router), amountIn);
        received = router.singleSwap(
            amountIn, tokenIn, tokenOut, 1, 1, BOB, noClientFee(), swap
        );
        vm.stopPrank();
    }

    /// @dev A voucher for the router pays the entry's quote with that voucher,
    /// more than the standard quote, and serves a second swap the same way.
    function _assertVoucherPaysItsQuote(
        address tokenIn,
        address tokenOut,
        uint256 amountIn
    ) internal {
        bytes memory voucher = _voucher(
            address(router), tokenIn, tokenOut, ONE_BP, block.timestamp + 100
        );
        uint256 discounted = _quote(tokenIn, tokenOut, amountIn, voucher);
        assertGt(discounted, _quote(tokenIn, tokenOut, amountIn));
        assertEq(_voucherSwap(tokenIn, tokenOut, amountIn, voucher), discounted);
        uint256 again = _quote(tokenIn, tokenOut, amountIn, voucher);
        assertEq(_voucherSwap(tokenIn, tokenOut, amountIn, voucher), again);
    }

    /// @dev A voucher the venue refuses, issued to another caller or past its
    /// deadline, does not revert the swap: the executor makes it again at the
    /// standard price. A swap past the pair's capacity still reverts, voucher
    /// or not.
    function _assertRefusedVouchersFallBack(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 pastCapacity
    ) internal {
        bytes memory otherCaller = _voucher(
            address(0xBEEF), tokenIn, tokenOut, ONE_BP, block.timestamp + 100
        );
        uint256 standard = _quote(tokenIn, tokenOut, amountIn);
        vm.recordLogs();
        assertEq(
            _voucherSwap(tokenIn, tokenOut, amountIn, otherCaller), standard
        );
        _assertRefusalRecorded(DISCOUNT_CALLER_MISMATCH);
        // The first swap moved the curve, so the second is quoted afresh.
        bytes memory expired = _voucher(
            address(router), tokenIn, tokenOut, ONE_BP, block.timestamp - 1
        );
        standard = _quote(tokenIn, tokenOut, amountIn);
        vm.recordLogs();
        assertEq(_voucherSwap(tokenIn, tokenOut, amountIn, expired), standard);
        _assertRefusalRecorded(DISCOUNT_EXPIRED);

        bytes memory valid = _voucher(
            address(router), tokenIn, tokenOut, ONE_BP, block.timestamp + 100
        );
        _assertSwapReverts(
            tokenIn, tokenOut, pastCapacity, valid, EXCEEDS_CAPACITY
        );
    }

    /// @dev Sells `amount` twice in one block; the second swap pays the quote
    /// of `2 * amount` less what the first paid, to the wei or one under.
    function _assertTwoSwapsPayTheirSumsQuote(
        address tokenIn,
        address tokenOut,
        uint256 amount
    ) internal {
        uint256 first = _quote(tokenIn, tokenOut, amount);
        uint256 both = _quote(tokenIn, tokenOut, 2 * amount);
        assertEq(_voucherSwap(tokenIn, tokenOut, amount, ""), first);
        uint256 second = _voucherSwap(tokenIn, tokenOut, amount, "");
        assertLe(second, both - first);
        assertGe(second + 1, both - first);
    }

    function _assertSwapReverts(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        bytes memory pricingData,
        bytes4 error
    ) internal {
        bytes memory swap = encodeSingleSwap(
            _liquidfiExecutor,
            abi.encodePacked(_data(tokenIn, tokenOut), pricingData)
        );
        deal(tokenIn, BOB, amountIn);
        vm.startPrank(BOB);
        IERC20(tokenIn).approve(address(router), amountIn);
        vm.expectRevert(error);
        router.singleSwap(
            amountIn, tokenIn, tokenOut, 1, 1, BOB, noClientFee(), swap
        );
        vm.stopPrank();
        assertEq(IERC20(tokenIn).balanceOf(BOB), amountIn);
    }

    /// @dev Registers the executor on the chain's production router, before the
    /// fork's timestamp so its activation delay has passed when the tests swap
    /// at it, and swaps through that router from then on: it is the caller the
    /// entry sees in production.
    function _useProductionRouter() internal {
        router = TychoRouterV3(payable(productionRouter()));
        address[] memory executors = new address[](1);
        executors[0] = _liquidfiExecutor;
        vm.warp(forkTimestamp - _SETUP_TIME_OFFSET_NEW_EXECUTOR);
        vm.prank(PRODUCTION_EXECUTOR_SETTER);
        router.setExecutors(executors);
        vm.warp(forkTimestamp);
    }

    /// @dev Sells `amountIn` through `router` with a signed 1% client fee, the
    /// path most routes take, and returns what the venue paid out of its vault.
    /// Checks BOB got that less the fee, the router kept only the fee, and none
    /// of the input stayed with it.
    function _routerSwap(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 expected
    ) internal returns (uint256 paid) {
        bytes memory swap = encodeSingleSwap(
            _liquidfiExecutor, _data(tokenIn, tokenOut)
        );
        uint256 minAmountOut = expected * 98 / 100;
        ClientFeeParams memory feeParams = makeClientFeeParams(
            1_000_000,
            0,
            amountIn,
            tokenIn,
            tokenOut,
            expected,
            minAmountOut,
            BOB,
            swap,
            address(router),
            ALICE_PK
        );
        deal(tokenIn, BOB, amountIn);
        uint256 vaultBefore = IERC20(tokenOut).balanceOf(VAULT);
        uint256 bobBefore = IERC20(tokenOut).balanceOf(BOB);
        uint256 routerInBefore = IERC20(tokenIn).balanceOf(address(router));
        uint256 routerOutBefore = IERC20(tokenOut).balanceOf(address(router));
        vm.startPrank(BOB);
        IERC20(tokenIn).approve(address(router), amountIn);
        uint256 received = router.singleSwap(
            amountIn,
            tokenIn,
            tokenOut,
            expected,
            minAmountOut,
            BOB,
            feeParams,
            swap
        );
        vm.stopPrank();

        paid = vaultBefore - IERC20(tokenOut).balanceOf(VAULT);
        assertEq(IERC20(tokenOut).balanceOf(BOB) - bobBefore, received);
        assertLt(received, paid);
        assertGe(received, minAmountOut);
        assertEq(
            IERC20(tokenOut).balanceOf(address(router)) - routerOutBefore,
            paid - received
        );
        assertEq(IERC20(tokenIn).balanceOf(address(router)), routerInBefore);
    }

    /// @dev Both directions of a pair pay exactly the entry's quote at the
    /// fork block, the value the simulation samples.
    function _assertBothDirections(
        address tokenA,
        address tokenB,
        uint256 sellA,
        uint256 sellB
    ) internal {
        uint256 expectedB = _quote(tokenA, tokenB, sellA);
        assertEq(_routerSwap(tokenA, tokenB, sellA, expectedB), expectedB);
        uint256 expectedA = _quote(tokenB, tokenA, sellB);
        assertEq(_routerSwap(tokenB, tokenA, sellB, expectedA), expectedA);
    }

    /// @dev A route minimum one unit above the quote reverts the whole swap on
    /// the router's slippage check, and the input stays with the user.
    function _assertRouteMinimumReverts(
        address tokenIn,
        address tokenOut,
        uint256 amountIn
    ) internal {
        uint256 minAmountOut =
            _quote(tokenIn, tokenOut, amountIn) + 1;
        deal(tokenIn, BOB, amountIn);
        vm.startPrank(BOB);
        IERC20(tokenIn).approve(address(router), amountIn);
        bytes memory swap =
            encodeSingleSwap(_liquidfiExecutor, _data(tokenIn, tokenOut));
        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__NegativeSlippage.selector,
                minAmountOut - 1,
                minAmountOut
            )
        );
        router.singleSwap(
            amountIn,
            tokenIn,
            tokenOut,
            minAmountOut,
            minAmountOut,
            BOB,
            noClientFee(),
            swap
        );
        vm.stopPrank();
        assertEq(IERC20(tokenIn).balanceOf(BOB), amountIn);
    }

    /// @dev An input past the pair's capacity for this price push reverts the
    /// swap instead of filling part of it, and the input stays with the user.
    function _assertPastCapacityReverts(
        address tokenIn,
        address tokenOut,
        uint256 amountIn
    ) internal {
        vm.expectRevert(EXCEEDS_CAPACITY);
        _quote(tokenIn, tokenOut, amountIn);

        deal(tokenIn, BOB, amountIn);
        vm.startPrank(BOB);
        IERC20(tokenIn).approve(address(router), amountIn);
        bytes memory swap =
            encodeSingleSwap(_liquidfiExecutor, _data(tokenIn, tokenOut));
        vm.expectRevert(EXCEEDS_CAPACITY);
        router.singleSwap(
            amountIn, tokenIn, tokenOut, 1, 1, BOB, noClientFee(), swap
        );
        vm.stopPrank();
        assertEq(IERC20(tokenIn).balanceOf(BOB), amountIn);
    }

    /// @dev Gas of the executor's swap alone (the entry call and the executor
    /// around it), the protocol part the simulation reports, with the input
    /// already at the entry as the TychoRouter leaves it. It stays within
    /// `budget`, the chain's `swap_gas` in the simulation.
    function _assertGas(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 budget
    ) internal {
        _assertGas(tokenIn, tokenOut, amountIn, "", budget);
    }

    /// @dev `_assertGas` for a swap carrying a voucher issued to the executor,
    /// which calls the entry directly here.
    function _assertVoucherGas(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 budget
    ) internal {
        bytes memory voucher = _voucher(
            _liquidfiExecutor, tokenIn, tokenOut, ONE_BP, block.timestamp + 100
        );
        _assertGas(tokenIn, tokenOut, amountIn, voucher, budget);
    }

    /// @dev `_assertGas` for a swap whose voucher the venue refuses, issued to
    /// another caller, which the executor then makes again at the standard
    /// price: the refused attempt's gas on top of a standard swap.
    function _assertRefusedVoucherGas(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 budget
    ) internal {
        bytes memory voucher = _voucher(
            address(0xBEEF), tokenIn, tokenOut, ONE_BP, block.timestamp + 100
        );
        _assertGas(tokenIn, tokenOut, amountIn, voucher, budget);
    }

    function _assertGas(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        bytes memory pricingData,
        uint256 budget
    ) internal {
        deal(
            tokenIn,
            LIQUIDFI_ENTRY,
            IERC20(tokenIn).balanceOf(LIQUIDFI_ENTRY) + amountIn
        );
        bytes memory data =
            abi.encodePacked(_data(tokenIn, tokenOut), pricingData);
        uint256 start = gasleft();
        LiquidfiExecutor(_liquidfiExecutor).swap(amountIn, data, BOB);
        uint256 used = start - gasleft();
        console.log("LiquidFi protocol gas", used);
        assertLe(used, budget);
    }
}

contract LiquidfiBscTest is LiquidfiForkTest, UniswapV3Deployment {
    /// @dev The simulation's `swap_gas` on BSC; change both together.
    uint256 internal constant BSC_SWAP_GAS = 187_000;
    /// @dev The simulation's `voucher_swap_gas` on BSC; change both together.
    uint256 internal constant BSC_VOUCHER_SWAP_GAS = 210_000;
    /// @dev A swap whose voucher the venue refuses, as the simulation's
    /// `voucher_swap_gas` documents it on BSC; change both together.
    uint256 internal constant BSC_REFUSED_VOUCHER_GAS = 232_000;
    address internal constant USDT = 0x55d398326f99059fF775485246999027B3197955;
    address internal constant WBNB = 0xbb4CdB9CBd36B01bD1cBaEBF2De08d9173bc095c;
    address internal constant USDC = 0x8AC76a51cc950d9822D68b83fE1Ad97B32Cd580d;
    /// @dev Uniswap V3's USDT/WBNB pool at 0.05%, the other leg of the split.
    address internal constant USDT_WBNB_USV3 =
        0x6fe9E9de56356F7eDBfcBB29FAB7cd69471a4869;
    uint24 internal constant SIXTY_PERCENT =
        uint24(uint256(0xffffff) * 60 / 100);

    function getChain() public pure override returns (string memory) {
        return "bsc";
    }

    /// @dev After the pricing upgrade of 2026-11-24 (135,443,491), with both
    /// pairs priced. The vault holds almost no USDT here, so `setUp` adds some.
    function getForkBlock() public pure override returns (uint256) {
        return 138509000;
    }

    function productionRouter() internal pure override returns (address) {
        return 0xEe7eCe626064BDA1c6aFDb8A281afe44Eabd3242;
    }

    function setUp() public override {
        super.setUp();
        _stock(USDT, 10_000 ether);
    }

    function testBothDirectionsWbnb() public {
        _assertBothDirections(USDT, WBNB, 50 ether, 0.05 ether);
    }

    function testBothDirectionsUsdc() public {
        _assertBothDirections(USDT, USDC, 100 ether, 100 ether);
    }

    function testProductionRouterBothDirections() public {
        _useProductionRouter();
        _assertBothDirections(USDT, WBNB, 50 ether, 0.05 ether);
    }

    function testRouteMinimumAboveTheQuoteReverts() public {
        _assertRouteMinimumReverts(WBNB, USDT, 0.05 ether);
    }

    /// @dev USDT/USDC takes at most 10,000 USDT per price push.
    function testPastCapacityReverts() public {
        _assertPastCapacityReverts(USDT, USDC, 20_000 ether);
    }

    /// @dev The Rust-encoded router call sells 0.1 WBNB at the entry's quote.
    function testRustEncodedRouterCall() public {
        uint256 expected = _quote(WBNB, USDT, 0.1 ether);
        deal(WBNB, BOB, 0.1 ether);
        vm.startPrank(BOB);
        IERC20(WBNB).approve(tychoRouterAddr, 0.1 ether);
        (bool success, bytes memory result) = tychoRouterAddr.call(
            loadCallDataFromFile("test_single_encoding_strategy_liquidfi")
        );
        vm.stopPrank();
        assertTrue(success, "Rust-encoded LiquidFi swap failed");
        assertEq(abi.decode(result, (uint256)), expected);
        assertEq(IERC20(USDT).balanceOf(BOB), expected);
        assertEq(IERC20(WBNB).balanceOf(tychoRouterAddr), 0);
    }

    /// @dev The Rust-encoded route sells 100 USDC for USDT on the USDC pair and
    /// that USDT for WBNB on the WBNB pair, the second hop funded only by the
    /// first one's output. BOB gets the second pair's quote for that output,
    /// the USDT the vault pays on the first hop comes straight back on the
    /// second, and the router keeps nothing.
    function testRustEncodedSequentialRoute() public {
        uint256 usdt = _quote(USDC, USDT, 100 ether);
        uint256 expected = _quote(USDT, WBNB, usdt);
        uint256 vaultUsdt = IERC20(USDT).balanceOf(VAULT);
        uint256 bobWbnb = IERC20(WBNB).balanceOf(BOB);
        deal(USDC, BOB, 100 ether);
        vm.startPrank(BOB);
        IERC20(USDC).approve(tychoRouterAddr, 100 ether);
        (bool success, bytes memory result) = tychoRouterAddr.call(
            loadCallDataFromFile("test_sequential_encoding_strategy_liquidfi")
        );
        vm.stopPrank();
        assertTrue(success, "Rust-encoded LiquidFi route failed");
        assertEq(abi.decode(result, (uint256)), expected);
        assertEq(IERC20(WBNB).balanceOf(BOB) - bobWbnb, expected);
        assertEq(IERC20(USDT).balanceOf(VAULT), vaultUsdt);
        assertEq(IERC20(USDC).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(USDT).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(WBNB).balanceOf(tychoRouterAddr), 0);
    }

    /// @dev LiquidFi trades 60% of a split and the Uniswap V3 pool the rest:
    /// the router funds the entry with only its leg, the entry pays that leg's
    /// quote, the rest of the input reaches the pool, and the router keeps
    /// nothing.
    function testSplitSwap() public {
        uint256 amountIn = 0.05 ether;
        uint256 liquidfiIn = amountIn * SIXTY_PERCENT / 0xffffff;
        uint256 expected = _quote(WBNB, USDT, liquidfiIn);
        bytes[] memory swaps = new bytes[](2);
        swaps[0] = encodeSplitSwap(
            0, 1, SIXTY_PERCENT, _liquidfiExecutor, _data(WBNB, USDT)
        );
        swaps[1] = encodeSplitSwap(
            0,
            1,
            0,
            _uniswapV3Executor,
            encodeUniswapV3Swap(WBNB, USDT, USDT_WBNB_USV3, false)
        );
        uint256 vaultUsdt = IERC20(USDT).balanceOf(VAULT);
        uint256 poolWbnb = IERC20(WBNB).balanceOf(USDT_WBNB_USV3);
        uint256 bobUsdt = IERC20(USDT).balanceOf(BOB);
        deal(WBNB, BOB, amountIn);
        vm.startPrank(BOB);
        IERC20(WBNB).approve(address(router), amountIn);
        uint256 received = router.splitSwap(
            amountIn, WBNB, USDT, 1, 1, 2, BOB, noClientFee(), pleEncode(swaps)
        );
        vm.stopPrank();

        assertEq(vaultUsdt - IERC20(USDT).balanceOf(VAULT), expected);
        assertEq(
            IERC20(WBNB).balanceOf(USDT_WBNB_USV3) - poolWbnb,
            amountIn - liquidfiIn
        );
        assertGt(received, expected);
        assertEq(IERC20(USDT).balanceOf(BOB) - bobUsdt, received);
        assertEq(IERC20(WBNB).balanceOf(address(router)), 0);
        assertEq(IERC20(USDT).balanceOf(address(router)), 0);
    }

    /// @dev Each direction in its own test, so each starts cold; `swap_gas`
    /// for BSC is the highest of the four, rounded up.
    function testGasSellWbnb() public {
        _assertGas(WBNB, USDT, 0.05 ether, BSC_SWAP_GAS);
    }

    function testGasBuyWbnb() public {
        _assertGas(USDT, WBNB, 50 ether, BSC_SWAP_GAS);
    }

    function testGasSellUsdc() public {
        _assertGas(USDC, USDT, 50 ether, BSC_SWAP_GAS);
    }

    function testGasBuyUsdc() public {
        _assertGas(USDT, USDC, 50 ether, BSC_SWAP_GAS);
    }

    function testVoucherPaysItsQuote() public {
        _assertVoucherPaysItsQuote(WBNB, USDT, 0.05 ether);
        _assertVoucherPaysItsQuote(USDT, USDC, 100 ether);
    }

    function testRefusedVouchersFallBackToTheStandardPrice() public {
        _assertRefusedVouchersFallBack(WBNB, USDT, 0.05 ether, 50 ether);
    }

    /// @dev With 1 USDT in the vault, selling 0.05 WBNB (about 30 USDT)
    /// reverts on the vault's balance, quoted or swapped.
    function testVaultShortOfTheOutputReverts() public {
        deal(USDT, VAULT, 1 ether);
        vm.expectRevert(INSUFFICIENT_VAULT_BALANCE);
        _quote(WBNB, USDT, 0.05 ether);
        _assertSwapReverts(
            WBNB, USDT, 0.05 ether, "", INSUFFICIENT_VAULT_BALANCE
        );
    }

    /// @dev Past the block the last price push names, quotes and swaps revert.
    function testExpiredPriceReverts() public {
        vm.roll(block.number + 1000);
        vm.expectRevert(STALE_PRICE);
        _quote(WBNB, USDT, 0.05 ether);
        _assertSwapReverts(WBNB, USDT, 0.05 ether, "", STALE_PRICE);
    }

    /// @dev Two swaps in one direction in one block pay together what the
    /// quote of their sum pays, which is how the simulation continues a fill.
    function testTwoSwapsInOneBlockPayTheirSumsQuote() public {
        _assertTwoSwapsPayTheirSumsQuote(WBNB, USDT, 0.02 ether);
        _assertTwoSwapsPayTheirSumsQuote(USDT, USDC, 400 ether);
    }

    /// @dev As for the standard swaps, each direction in its own test;
    /// `voucher_swap_gas` for BSC is the highest of the four, rounded up.
    function testVoucherGasSellWbnb() public {
        _assertVoucherGas(WBNB, USDT, 0.05 ether, BSC_VOUCHER_SWAP_GAS);
    }

    function testVoucherGasBuyWbnb() public {
        _assertVoucherGas(USDT, WBNB, 50 ether, BSC_VOUCHER_SWAP_GAS);
    }

    function testVoucherGasSellUsdc() public {
        _assertVoucherGas(USDC, USDT, 50 ether, BSC_VOUCHER_SWAP_GAS);
    }

    function testVoucherGasBuyUsdc() public {
        _assertVoucherGas(USDT, USDC, 50 ether, BSC_VOUCHER_SWAP_GAS);
    }

    /// @dev A refused voucher, each direction in its own test; the most it
    /// costs on BSC, which the simulation documents next to
    /// `voucher_swap_gas` but does not charge.
    function testRefusedVoucherGasSellWbnb() public {
        _assertRefusedVoucherGas(
            WBNB, USDT, 0.05 ether, BSC_REFUSED_VOUCHER_GAS
        );
    }

    function testRefusedVoucherGasBuyWbnb() public {
        _assertRefusedVoucherGas(USDT, WBNB, 50 ether, BSC_REFUSED_VOUCHER_GAS);
    }

    function testRefusedVoucherGasSellUsdc() public {
        _assertRefusedVoucherGas(USDC, USDT, 50 ether, BSC_REFUSED_VOUCHER_GAS);
    }

    function testRefusedVoucherGasBuyUsdc() public {
        _assertRefusedVoucherGas(USDT, USDC, 50 ether, BSC_REFUSED_VOUCHER_GAS);
    }
}

contract LiquidfiBaseTest is LiquidfiForkTest {
    /// @dev The simulation's `swap_gas` on Base; change both together.
    uint256 internal constant BASE_SWAP_GAS = 189_000;
    /// @dev The simulation's `voucher_swap_gas` on Base; change both together.
    uint256 internal constant BASE_VOUCHER_SWAP_GAS = 213_000;
    /// @dev A swap whose voucher the venue refuses, as the simulation's
    /// `voucher_swap_gas` documents it on Base; change both together.
    uint256 internal constant BASE_REFUSED_VOUCHER_GAS = 229_000;
    address internal constant WETH = 0x4200000000000000000000000000000000000006;
    address internal constant USDC = 0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913;

    function getChain() public pure override returns (string memory) {
        return "base";
    }

    /// @dev After the pricing upgrade of 2026-11-24 (61,621,146), with WETH
    /// priced both ways.
    function getForkBlock() public pure override returns (uint256) {
        return 68500000;
    }

    function productionRouter() internal pure override returns (address) {
        return 0xd374c00614f95492D816b5957E3797ce3f0c445C;
    }

    function testBothDirections() public {
        _assertBothDirections(WETH, USDC, 0.1 ether, 100e6);
    }

    function testProductionRouterBothDirections() public {
        _useProductionRouter();
        _assertBothDirections(WETH, USDC, 0.1 ether, 100e6);
    }

    function testRouteMinimumAboveTheQuoteReverts() public {
        _assertRouteMinimumReverts(WETH, USDC, 0.1 ether);
    }

    /// @dev WETH/USDC takes at most 2.2 WETH per price push.
    function testPastCapacityReverts() public {
        _assertPastCapacityReverts(WETH, USDC, 5 ether);
    }

    /// @dev Each direction in its own test, so each starts cold; `swap_gas`
    /// for Base is the higher of the two, rounded up.
    function testGasSellWeth() public {
        _assertGas(WETH, USDC, 0.1 ether, BASE_SWAP_GAS);
    }

    function testGasBuyWeth() public {
        _assertGas(USDC, WETH, 100e6, BASE_SWAP_GAS);
    }

    function testVoucherPaysItsQuote() public {
        _assertVoucherPaysItsQuote(WETH, USDC, 0.1 ether);
        _assertVoucherPaysItsQuote(USDC, WETH, 100e6);
    }

    function testRefusedVouchersFallBackToTheStandardPrice() public {
        _assertRefusedVouchersFallBack(WETH, USDC, 0.1 ether, 5 ether);
    }

    function testTwoSwapsInOneBlockPayTheirSumsQuote() public {
        _assertTwoSwapsPayTheirSumsQuote(WETH, USDC, 0.3 ether);
    }

    /// @dev With 1 USDC in the vault, selling 0.1 WETH (about 300 USDC)
    /// reverts on the vault's balance, quoted or swapped.
    function testVaultShortOfTheOutputReverts() public {
        deal(USDC, VAULT, 1e6);
        vm.expectRevert(INSUFFICIENT_VAULT_BALANCE);
        _quote(WETH, USDC, 0.1 ether);
        _assertSwapReverts(
            WETH, USDC, 0.1 ether, "", INSUFFICIENT_VAULT_BALANCE
        );
    }

    /// @dev Past the block the last price push names, quotes and swaps revert.
    function testExpiredPriceReverts() public {
        vm.roll(block.number + 1000);
        vm.expectRevert(STALE_PRICE);
        _quote(WETH, USDC, 0.1 ether);
        _assertSwapReverts(WETH, USDC, 0.1 ether, "", STALE_PRICE);
    }

    /// @dev `voucher_swap_gas` for Base is the higher of the two, rounded up.
    function testVoucherGasSellWeth() public {
        _assertVoucherGas(WETH, USDC, 0.1 ether, BASE_VOUCHER_SWAP_GAS);
    }

    function testVoucherGasBuyWeth() public {
        _assertVoucherGas(USDC, WETH, 100e6, BASE_VOUCHER_SWAP_GAS);
    }

    /// @dev A refused voucher, each direction in its own test; the most it
    /// costs on Base, which the simulation documents next to
    /// `voucher_swap_gas` but does not charge.
    function testRefusedVoucherGasSellWeth() public {
        _assertRefusedVoucherGas(
            WETH, USDC, 0.1 ether, BASE_REFUSED_VOUCHER_GAS
        );
    }

    function testRefusedVoucherGasBuyWeth() public {
        _assertRefusedVoucherGas(USDC, WETH, 100e6, BASE_REFUSED_VOUCHER_GAS);
    }
}

/// @dev A voucher PancakeSwap's service issued to the Base TychoRouter, swapped
/// through that router on a fork of the block it was fetched at. Skipped unless
/// `LIQUIDFI_LIVE_PRICING_DATA` (the voucher's `pricingData`, selling WETH for
/// USDC) and `LIQUIDFI_LIVE_FORK_BLOCK` are set; the voucher lasts about 100 s.
contract LiquidfiBaseLiveVoucherTest is LiquidfiForkTest {
    address internal constant WETH = 0x4200000000000000000000000000000000000006;
    address internal constant USDC = 0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913;

    function getChain() public pure override returns (string memory) {
        return "base";
    }

    function getForkBlock() public view override returns (uint256) {
        return vm.envOr("LIQUIDFI_LIVE_FORK_BLOCK", uint256(68500000));
    }

    function productionRouter() internal pure override returns (address) {
        return 0xd374c00614f95492D816b5957E3797ce3f0c445C;
    }

    function testLiveVoucherPaysItsQuoteThroughTheProductionRouter() public {
        bytes memory voucher = vm.envOr("LIQUIDFI_LIVE_PRICING_DATA", bytes(""));
        vm.skip(voucher.length == 0);
        _useProductionRouter();
        uint256 discounted = _quote(WETH, USDC, 0.1 ether, voucher);
        assertGt(discounted, _quote(WETH, USDC, 0.1 ether));
        // The production router keeps what a swap pays above the route's
        // expected output, so the vault's payout is what the voucher bought.
        uint256 vaultBefore = IERC20(USDC).balanceOf(VAULT);
        _voucherSwap(WETH, USDC, 0.1 ether, voucher);
        assertEq(vaultBefore - IERC20(USDC).balanceOf(VAULT), discounted);
    }
}
