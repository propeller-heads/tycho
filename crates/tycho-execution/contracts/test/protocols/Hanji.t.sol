// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {stdError} from "forge-std/StdError.sol";
import {Constants} from "../Constants.sol";
import {TestUtils} from "../TestUtils.sol";
import {TychoRouterTestSetup} from "../TychoRouterTestSetup.sol";
import {
    ClientFeeParams,
    TychoRouter__NegativeSlippage
} from "@src/TychoRouterV3.sol";
import {HanjiExecutor} from "@src/executors/HanjiExecutor.sol";
import {HanjiOrders, IHanjiOrderbook} from "@src/executors/HanjiOrders.sol";
import {TransferManager} from "@src/TransferManager.sol";
import {ETH_ADDRESS} from "../../lib/NativeETH.sol";

/// @dev The block the simulator's fixture live_64593995.json was recorded at. Tycho's router is
///      whitelisted on every Hanji proxy there.
uint256 constant HANJI_FORK_BLOCK = 64593995;
address constant ETH_USDC = 0x6A6951db3bb99f76A8cCB9f8A8399B613666298B;
address constant CBBTC_USDC = 0x15C8cb4E336b1E478d155D813830129fb225eeE3;
address constant CBBTC_ETH = 0xf455b3C0756908c6a2F44a7f7390053cFe354eeA;

/// @dev The proxy orderbooks' whitelist, identified by its selectors on the unverified
///      implementations.
interface IHanjiWhitelist {
    function owner() external view returns (address);
    function whitelisted(address caller) external view returns (bool);
    function setWhitelisted(address caller, bool allowed) external;
}

/// @dev A mock orderbook trading `base` for `quote` at the scalings it was built with, whose
///      quote side is native ETH when `_nativeQuote` says so. Its `getConfig` is the one every
///      mock shares.
abstract contract MockOrderbook {
    address public immutable base;
    address public immutable quote;
    uint256 public immutable scalingX;
    uint256 public immutable scalingY;

    constructor(
        address base_,
        address quote_,
        uint256 scalingX_,
        uint256 scalingY_
    ) {
        base = base_;
        quote = quote_;
        scalingX = scalingX_;
        scalingY = scalingY_;
    }

    function _nativeQuote() internal view virtual returns (bool) {
        return false;
    }

    function getConfig()
        external
        view
        returns (
            uint256,
            uint256,
            address,
            address,
            bool,
            bool,
            address,
            address,
            uint64,
            uint64,
            uint64,
            uint64,
            bool
        )
    {
        return (
            scalingX,
            scalingY,
            base,
            quote,
            _nativeQuote(),
            false,
            address(0),
            address(0),
            0,
            0,
            0,
            0,
            false
        );
    }
}

/// @dev An orderbook that reports an ERC20 market until the router approves it, and from then on
///      a market whose quote side is native ETH: the router's allowance is state the router
///      changes between `getTransferData` and `swap`, so a view can answer the two differently.
contract FlippingOrderbook is MockOrderbook {
    constructor(address base_, address quote_)
        MockOrderbook(base_, quote_, 1, 1)
    {}

    function _nativeQuote() internal view override returns (bool) {
        return IERC20(quote).allowance(msg.sender, address(this)) > 0;
    }

    function placeMarketOrderWithTargetValue(
        bool,
        uint128,
        uint72,
        uint128,
        bool,
        uint256
    ) external payable returns (uint128, uint128, uint128) {
        return (1, 1, 0);
    }
}

/// @dev An ERC20 orderbook whose sell and buy report the fill the test scripted, so the executor's
///      fill checks can be driven to their boundaries. It moves no tokens.
contract ScriptedOrderbook is MockOrderbook {
    uint128 internal _shares;
    uint128 internal _value;
    uint128 internal _fee;

    constructor(
        address base_,
        address quote_,
        uint256 scalingX_,
        uint256 scalingY_
    ) MockOrderbook(base_, quote_, scalingX_, scalingY_) {}

    function script(uint128 shares, uint128 value, uint128 fee) external {
        (_shares, _value, _fee) = (shares, value, fee);
    }

    function placeOrder(
        bool,
        uint128,
        uint72,
        uint128,
        bool,
        bool,
        bool,
        uint256
    ) external payable returns (uint64, uint128, uint128, uint128) {
        return (0, _shares, _value, _fee);
    }

    function placeMarketOrderWithTargetValue(
        bool,
        uint128,
        uint72,
        uint128,
        bool,
        uint256
    ) external payable returns (uint128, uint128, uint128) {
        return (_shares, _value, _fee);
    }
}

/// @dev A native-quote orderbook at a token Y scaling of 1,000 whose buy records the native value
///      it was sent and reports spending its whole target, so a test can see what the executor
///      sends.
contract ValueRecordingOrderbook is MockOrderbook {
    uint256 public received;

    constructor(address base_, address quote_)
        MockOrderbook(base_, quote_, 1, 1000)
    {}

    function _nativeQuote() internal pure override returns (bool) {
        return true;
    }

    function placeMarketOrderWithTargetValue(
        bool,
        uint128 targetTokenYValue,
        uint72,
        uint128,
        bool,
        uint256
    ) external payable returns (uint128, uint128, uint128) {
        received = msg.value;
        return (1, targetTokenYValue, 0);
    }
}

/// @dev The executor on its own: its data and config checks, and its fill checks driven by mocks.
contract HanjiExecutorTest is Constants, TestUtils {
    HanjiExecutor public hanjiExecutor;

    function setUp() public {
        vm.createSelectFork(vm.rpcUrl("base"), HANJI_FORK_BLOCK);
        hanjiExecutor = new HanjiExecutor();
    }

    /// @dev A native input is sent by the executor, an ERC20 one is debited by the orderbook, and
    ///      the output always lands at the router; the tokens are the data's.
    function testTransferData() public view {
        _assertTransferData(
            ETH_USDC,
            ETH_ADDRESS,
            BASE_USDC,
            TransferManager.TransferType.TransferNativeInExecutor
        );
        _assertTransferData(
            ETH_USDC,
            BASE_USDC,
            ETH_ADDRESS,
            TransferManager.TransferType.ProtocolWillDebit
        );
        _assertTransferData(
            CBBTC_ETH,
            BASE_cbBTC,
            ETH_ADDRESS,
            TransferManager.TransferType.ProtocolWillDebit
        );
        _assertTransferData(
            CBBTC_ETH,
            ETH_ADDRESS,
            BASE_cbBTC,
            TransferManager.TransferType.TransferNativeInExecutor
        );
        _assertTransferData(
            CBBTC_USDC,
            BASE_cbBTC,
            BASE_USDC,
            TransferManager.TransferType.ProtocolWillDebit
        );
        assertEq(hanjiExecutor.fundsExpectedAddress(""), address(this));
    }

    function _assertTransferData(
        address orderbook,
        address expectedIn,
        address expectedOut,
        TransferManager.TransferType expectedKind
    ) internal view {
        (
            TransferManager.TransferType kind,
            address receiver,
            address tokenIn,
            address tokenOut,
            bool outputToRouter
        ) = hanjiExecutor.getTransferData(
            abi.encodePacked(orderbook, expectedIn, expectedOut)
        );
        assertEq(uint8(kind), uint8(expectedKind));
        assertEq(receiver, orderbook);
        assertEq(tokenIn, expectedIn);
        assertEq(tokenOut, expectedOut);
        assertTrue(outputToRouter);
    }

    /// @dev Rejects truncated data and extra bytes.
    function testInvalidDataLength() public {
        bytes[3] memory invalid = [
            abi.encodePacked(ETH_USDC, uint8(1)),
            abi.encodePacked(ETH_USDC, ETH_ADDRESS),
            abi.encodePacked(ETH_USDC, ETH_ADDRESS, BASE_USDC, uint8(0))
        ];
        for (uint256 i; i < invalid.length; ++i) {
            vm.expectRevert(
                HanjiExecutor.HanjiExecutor__InvalidDataLength.selector
            );
            hanjiExecutor.getTransferData(invalid[i]);
        }
    }

    function testZeroOrderbook() public {
        vm.expectRevert(HanjiExecutor.HanjiExecutor__ZeroOrderbook.selector);
        hanjiExecutor.getTransferData(
            abi.encodePacked(address(0), ETH_ADDRESS, BASE_USDC)
        );
    }

    /// @dev The data's pair must be the market's, with native ETH where the market has it: WETH
    ///      for ETH/USDC's native base, a token the market does not trade, or the same token on
    ///      both sides, are all refused.
    function testTokenMismatch() public {
        bytes[3] memory mismatched = [
            abi.encodePacked(ETH_USDC, BASE_WETH, BASE_USDC),
            abi.encodePacked(CBBTC_USDC, BASE_cbBTC, BASE_WETH),
            abi.encodePacked(CBBTC_USDC, BASE_USDC, BASE_USDC)
        ];
        for (uint256 i; i < mismatched.length; ++i) {
            vm.expectRevert(HanjiOrders.HanjiOrders__TokenMismatch.selector);
            hanjiExecutor.getTransferData(mismatched[i]);
        }
    }

    function testZeroScaling() public {
        _assertZeroScalingIsRefused(0, 1);
        _assertZeroScalingIsRefused(1, 0);
    }

    function _assertZeroScalingIsRefused(uint256 scalingX, uint256 scalingY)
        internal
    {
        ScriptedOrderbook orderbook =
            new ScriptedOrderbook(BASE_cbBTC, BASE_USDC, scalingX, scalingY);
        vm.expectRevert(HanjiOrders.HanjiOrders__InvalidConfig.selector);
        hanjiExecutor.getTransferData(
            abi.encodePacked(address(orderbook), BASE_cbBTC, BASE_USDC)
        );
    }

    /// @dev An input past uint128 shares is refused before anything is sent.
    function testAmountTooLarge() public {
        vm.expectRevert(HanjiOrders.HanjiOrders__AmountTooLarge.selector);
        hanjiExecutor.swap(
            type(uint256).max,
            abi.encodePacked(CBBTC_USDC, BASE_cbBTC, BASE_USDC),
            address(0)
        );
    }

    /// @dev A buy may leave unspent less than two shares' cost at the fill's average price: 10
    ///      shares for 501 leave 100 unspent of 601 (under 2 x 50.1), and 10 shares for 500 leave
    ///      100 of 600, exactly two shares' cost, which is refused.
    function testBuyUnspentBound() public {
        ScriptedOrderbook orderbook =
            new ScriptedOrderbook(BASE_cbBTC, BASE_USDC, 1, 1);
        bytes memory data =
            abi.encodePacked(address(orderbook), BASE_USDC, BASE_cbBTC);

        orderbook.script(10, 501, 0);
        hanjiExecutor.swap(601, data, BOB);

        orderbook.script(10, 450, 50);
        vm.expectRevert(
            abi.encodeWithSelector(
                HanjiOrders.HanjiOrders__PartialBuy.selector, 500, 600
            )
        );
        hanjiExecutor.swap(600, data, BOB);
    }

    /// @dev A sell must fill every share: 9 of 10 is refused, 10 of 10 passes.
    function testSellUnfilledShare() public {
        ScriptedOrderbook orderbook =
            new ScriptedOrderbook(BASE_cbBTC, BASE_USDC, 1, 1);
        bytes memory data =
            abi.encodePacked(address(orderbook), BASE_cbBTC, BASE_USDC);

        orderbook.script(10, 0, 0);
        hanjiExecutor.swap(10, data, BOB);

        orderbook.script(9, 0, 0);
        vm.expectRevert(
            abi.encodeWithSelector(
                HanjiOrders.HanjiOrders__PartialSell.selector, 9, 10
            )
        );
        hanjiExecutor.swap(10, data, BOB);
    }

    /// @dev A config that lists ETH_ADDRESS as an ERC20 matches the data's pair, but the router
    ///      would treat the input as native ETH and the orderbook would not get it: refused as an
    ///      invalid config.
    function testEthAddressAsErc20() public {
        ScriptedOrderbook orderbook =
            new ScriptedOrderbook(ETH_ADDRESS, BASE_USDC, 1, 1);
        vm.expectRevert(HanjiOrders.HanjiOrders__InvalidConfig.selector);
        hanjiExecutor.getTransferData(
            abi.encodePacked(address(orderbook), ETH_ADDRESS, BASE_USDC)
        );
        vm.expectRevert(HanjiOrders.HanjiOrders__InvalidConfig.selector);
        hanjiExecutor.swap(
            1, abi.encodePacked(address(orderbook), BASE_USDC, ETH_ADDRESS), BOB
        );
    }

    /// @dev A buy that reports no shares is refused as filling nothing, whatever it reports spent.
    function testBuyNothingFilled() public {
        ScriptedOrderbook orderbook =
            new ScriptedOrderbook(BASE_cbBTC, BASE_USDC, 1, 1);
        orderbook.script(0, 0, 1);

        vm.expectRevert(HanjiOrders.HanjiOrders__NothingFilled.selector);
        hanjiExecutor.swap(
            600,
            abi.encodePacked(address(orderbook), BASE_USDC, BASE_cbBTC),
            BOB
        );
    }

    /// @dev A buy that reports spending more than its target (value plus fee 601 of 600) reverts
    ///      on the underflow rather than passing the unspent check.
    function testBuyOverspent() public {
        ScriptedOrderbook orderbook =
            new ScriptedOrderbook(BASE_cbBTC, BASE_USDC, 1, 1);
        orderbook.script(10, 600, 1);

        vm.expectRevert(stdError.arithmeticError);
        hanjiExecutor.swap(
            600,
            abi.encodePacked(address(orderbook), BASE_USDC, BASE_cbBTC),
            BOB
        );
    }

    /// @dev A native input sends the orderbook only its whole units of token Y value, not the
    ///      remainder below one unit.
    function testNativeInputWholeUnits() public {
        ValueRecordingOrderbook orderbook =
            new ValueRecordingOrderbook(BASE_cbBTC, BASE_WETH);
        bytes memory data =
            abi.encodePacked(address(orderbook), ETH_ADDRESS, BASE_cbBTC);
        uint256 amountIn = 5 * 1000 + 7;
        vm.deal(address(hanjiExecutor), amountIn);

        hanjiExecutor.swap(amountIn, data, BOB);

        assertEq(orderbook.received(), 5 * 1000);
    }
}

/// @dev Swaps through the router on a fork of the live markets, each checked against what the
///      orderbook fills a caller directly.
contract TychoRouterForHanjiTest is TychoRouterTestSetup {
    /// @dev Where the executor is placed: derived from its name, so deployments the shared
    ///      setup adds do not move it, and the Rust-encoded calldata
    ///      (config/test_executor_addresses.json) keeps addressing it.
    address constant HANJI_EXECUTOR =
        address(uint160(uint256(keccak256("tycho.test.HanjiExecutor"))));
    /// @dev The executor's price bounds, which any level clears.
    uint72 constant MIN_PRICE = 1;
    uint72 constant MAX_PRICE = 999_999e15;
    /// @dev Tycho's router deployed on Base.
    address constant DEPLOYED_ROUTER =
        0xd374c00614f95492D816b5957E3797ce3f0c445C;
    /// @dev Half the input of a split, as the router's split fraction.
    uint24 constant HALF = 0x7fffff;

    /// @dev What a direct fill on the orderbook took and paid out.
    struct Fill {
        uint256 spent;
        uint256 received;
    }

    function setUp() public override {
        super.setUp();
        // Registers before the pinned timestamp and returns to it: the quoters' books empty about
        // 3 s after their keepers last pushed a price, so the swaps must run at the fork's time.
        deployExecutorAt("HanjiExecutor.sol:HanjiExecutor", "", HANJI_EXECUTOR);
        // The deployed router is whitelisted on every market at the fork block; the router this
        // setup deploys gets the same status from the orderbooks' owner.
        address[3] memory orderbooks = [ETH_USDC, CBBTC_USDC, CBBTC_ETH];
        for (uint256 i; i < orderbooks.length; ++i) {
            IHanjiWhitelist orderbook = IHanjiWhitelist(orderbooks[i]);
            assertTrue(orderbook.whitelisted(DEPLOYED_ROUTER));
            vm.prank(orderbook.owner());
            orderbook.setWhitelisted(tychoRouterAddr, true);
        }
    }

    function getChain() public pure override returns (string memory) {
        return "base";
    }

    function getForkBlock() public pure override returns (uint256) {
        return HANJI_FORK_BLOCK;
    }

    /// @dev An orderbook that answers `getTransferData` with an ERC20 market and `swap` with a
    ///      native one cannot make the executor send the router's ETH: the data says the input
    ///      is an ERC20, and `swap` refuses the config that disagrees.
    function testFlippedConfigKeepsRouterEth() public {
        FlippingOrderbook orderbook =
            new FlippingOrderbook(BASE_cbBTC, BASE_USDC);
        uint256 routerEth = 5 ether;
        deal(tychoRouterAddr, routerEth);
        uint256 amount = 1000e6;
        _fundBob(BASE_USDC, amount);

        vm.expectRevert(HanjiOrders.HanjiOrders__TokenMismatch.selector);
        _swapThroughRouter(address(orderbook), BASE_USDC, BASE_cbBTC, amount);

        assertEq(tychoRouterAddr.balance, routerEth);
        assertEq(address(orderbook).balance, 0);
    }

    /// @dev Selling 1 ETH through the router fills exactly as the transaction's sender selling it
    ///      on the orderbook directly, with only the rounding remainder left at the router.
    function testRouterSellsEth() public {
        _assertRouterFillsAsTheSender(
            "test_single_encoding_strategy_hanji_sell_eth",
            ETH_USDC,
            ETH_ADDRESS,
            BASE_USDC,
            1 ether
        );
    }

    /// @dev Buying ETH with 1,000 USDC: the router receives native ETH and forwards it.
    function testRouterBuysEth() public {
        _assertRouterFillsAsTheSender(
            "test_single_encoding_strategy_hanji_buy_eth",
            ETH_USDC,
            BASE_USDC,
            ETH_ADDRESS,
            1000e6
        );
    }

    function testRouterSellsCbbtc() public {
        _assertRouterFillsAsTheSender(
            "test_single_encoding_strategy_hanji_sell_cbbtc",
            CBBTC_USDC,
            BASE_cbBTC,
            BASE_USDC,
            1e6
        );
    }

    function testRouterBuysCbbtc() public {
        _assertRouterFillsAsTheSender(
            "test_single_encoding_strategy_hanji_buy_cbbtc",
            CBBTC_USDC,
            BASE_USDC,
            BASE_cbBTC,
            1000e6
        );
    }

    /// @dev cbBTC/ETH has native ETH as its quote: selling cbBTC pays out native ETH.
    function testRouterSellsCbbtcForEth() public {
        _assertRouterFillsAsTheSender(
            "test_single_encoding_strategy_hanji_sell_cbbtc_for_eth",
            CBBTC_ETH,
            BASE_cbBTC,
            ETH_ADDRESS,
            1e6
        );
    }

    /// @dev Buying cbBTC with native ETH sends it as `msg.value`; the orderbook refunds what it
    ///      does not spend to the router.
    function testRouterBuysCbbtcWithEth() public {
        _assertRouterFillsAsTheSender(
            "test_single_encoding_strategy_hanji_buy_cbbtc_with_eth",
            CBBTC_ETH,
            ETH_ADDRESS,
            BASE_cbBTC,
            0.1 ether
        );
    }

    /// @dev The orderbook has whitelisted the router, so it fills the router against the book it
    ///      fills the transaction's sender against, which pays more than the book other contracts
    ///      get.
    function testRouterWhitelisted() public {
        uint256 amount = 1 ether;
        assertTrue(IHanjiWhitelist(ETH_USDC).whitelisted(tychoRouterAddr));
        Fill memory sender =
            _directFill(ETH_USDC, ETH_ADDRESS, BASE_USDC, amount, false);
        Fill memory contractCaller =
            _directFill(ETH_USDC, ETH_ADDRESS, BASE_USDC, amount, true);
        deal(BOB, amount);

        uint256 received = _routerSwap(
            "test_single_encoding_strategy_hanji_sell_eth",
            ETH_ADDRESS,
            BASE_USDC,
            amount
        );

        assertEq(received, sender.received);
        assertGt(received, contractCaller.received);
    }

    /// @dev Once the orderbook takes the router off its whitelist, it fills the router as any
    ///      other contract, against the wider book.
    function testRouterNotWhitelisted() public {
        uint256 amount = 1 ether;
        vm.prank(IHanjiWhitelist(ETH_USDC).owner());
        IHanjiWhitelist(ETH_USDC).setWhitelisted(tychoRouterAddr, false);
        Fill memory sender =
            _directFill(ETH_USDC, ETH_ADDRESS, BASE_USDC, amount, false);
        Fill memory contractCaller =
            _directFill(ETH_USDC, ETH_ADDRESS, BASE_USDC, amount, true);
        deal(BOB, amount);

        uint256 received = _routerSwap(
            "test_single_encoding_strategy_hanji_sell_eth",
            ETH_ADDRESS,
            BASE_USDC,
            amount
        );

        assertEq(received, contractCaller.received);
        assertLt(received, sender.received);
    }

    /// @dev ETH -> USDC on one orderbook, then USDC -> cbBTC on another: the second hop spends
    ///      the first hop's output from the router, approved to its orderbook, and the route pays
    ///      exactly what the two fills pay the sender in a row.
    function testSequentialRouteThroughTwoMarkets() public {
        uint256 amount = 1 ether;
        uint256 snapshot = vm.snapshotState();
        Fill memory first =
            _fill(ETH_USDC, ETH_ADDRESS, BASE_USDC, amount, false);
        uint256 expected =
            _fill(CBBTC_USDC, BASE_USDC, BASE_cbBTC, first.received, false)
        .received;
        vm.revertToState(snapshot);
        deal(BOB, amount);

        uint256 received = _routerSwap(
            "test_sequential_encoding_strategy_hanji",
            ETH_ADDRESS,
            BASE_cbBTC,
            amount
        );

        assertEq(received, expected);
        assertEq(IERC20(BASE_USDC).allowance(tychoRouterAddr, CBBTC_USDC), 0);
    }

    /// @dev USDC -> ETH, then ETH -> cbBTC: the second hop's native input is the first hop's
    ///      output, which the router holds and sends as `msg.value`.
    function testSequentialNativeSecondHop() public {
        uint256 amount = 1000e6;
        uint256 snapshot = vm.snapshotState();
        Fill memory first =
            _fill(ETH_USDC, BASE_USDC, ETH_ADDRESS, amount, false);
        uint256 expected =
            _fill(CBBTC_ETH, ETH_ADDRESS, BASE_cbBTC, first.received, false)
        .received;
        vm.revertToState(snapshot);
        bytes[] memory swaps = new bytes[](2);
        swaps[0] = encodeSequentialSwap(
            HANJI_EXECUTOR, abi.encodePacked(ETH_USDC, BASE_USDC, ETH_ADDRESS)
        );
        swaps[1] = encodeSequentialSwap(
            HANJI_EXECUTOR, abi.encodePacked(CBBTC_ETH, ETH_ADDRESS, BASE_cbBTC)
        );
        _fundBob(BASE_USDC, amount);

        uint256 received = tychoRouter.sequentialSwap(
            amount,
            BASE_USDC,
            BASE_cbBTC,
            1,
            1,
            BOB,
            noClientFee(),
            pleEncode(swaps)
        );
        vm.stopPrank();

        assertEq(received, expected);
        assertEq(IERC20(BASE_cbBTC).balanceOf(BOB), expected);
        assertEq(IERC20(BASE_cbBTC).balanceOf(tychoRouterAddr), 0);
    }

    /// @dev ETH split in half: one half sold for USDC on ETH/USDC, the other spent on cbBTC on
    ///      cbBTC/ETH and that cbBTC sold for USDC. The route pays what the three fills pay the
    ///      sender in the router's order.
    function testSplitRoute() public {
        uint256 amount = 1 ether;
        uint256 half = amount * HALF / 0xffffff;
        uint256 snapshot = vm.snapshotState();
        uint256 expected =
            _fill(ETH_USDC, ETH_ADDRESS, BASE_USDC, half, false).received;
        Fill memory cbbtc =
            _fill(CBBTC_ETH, ETH_ADDRESS, BASE_cbBTC, amount - half, false);
        expected += _fill(
            CBBTC_USDC, BASE_cbBTC, BASE_USDC, cbbtc.received, false
        )
        .received;
        vm.revertToState(snapshot);
        bytes[] memory swaps = new bytes[](3);
        swaps[0] = encodeSplitSwap(
            0,
            2,
            HALF,
            HANJI_EXECUTOR,
            abi.encodePacked(ETH_USDC, ETH_ADDRESS, BASE_USDC)
        );
        swaps[1] = encodeSplitSwap(
            0,
            1,
            0,
            HANJI_EXECUTOR,
            abi.encodePacked(CBBTC_ETH, ETH_ADDRESS, BASE_cbBTC)
        );
        swaps[2] = encodeSplitSwap(
            1,
            2,
            0,
            HANJI_EXECUTOR,
            abi.encodePacked(CBBTC_USDC, BASE_cbBTC, BASE_USDC)
        );
        deal(BOB, amount);

        vm.prank(BOB);
        uint256 received = tychoRouter.splitSwap{value: amount}(
            amount,
            ETH_ADDRESS,
            BASE_USDC,
            1,
            1,
            3,
            BOB,
            noClientFee(),
            pleEncode(swaps)
        );

        assertEq(received, expected);
        assertEq(IERC20(BASE_USDC).balanceOf(BOB), expected);
    }

    /// @dev A 1% client fee is taken from the fill's output into the fee receiver's vault, and BOB
    ///      receives the rest.
    function testClientFee() public {
        uint256 amount = 1e6;
        uint256 filled =
            _directFill(CBBTC_USDC, BASE_cbBTC, BASE_USDC, amount, false)
        .received;
        uint256 fee = filled * 1_000_000 / 100_000_000;
        bytes memory swap = encodeSingleSwap(
            HANJI_EXECUTOR, abi.encodePacked(CBBTC_USDC, BASE_cbBTC, BASE_USDC)
        );
        ClientFeeParams memory feeParams = makeClientFeeParams(
            1_000_000,
            0,
            amount,
            BASE_cbBTC,
            BASE_USDC,
            filled,
            1,
            BOB,
            swap,
            tychoRouterAddr,
            CLIENT_FEE_RECEIVER_PK
        );
        _fundBob(BASE_cbBTC, amount);

        uint256 received = tychoRouter.singleSwap(
            amount, BASE_cbBTC, BASE_USDC, filled, 1, BOB, feeParams, swap
        );
        vm.stopPrank();

        assertEq(received, filled - fee);
        assertEq(IERC20(BASE_USDC).balanceOf(BOB), filled - fee);
        assertEq(
            tychoRouter.balanceOf(
                clientFeeReceiver, uint256(uint160(BASE_USDC))
            ),
            fee
        );
    }

    /// @dev A minimum output one unit above what the orderbook fills reverts the swap.
    function testMinAmountOut() public {
        uint256 amount = 1e6;
        uint256 filled =
            _directFill(CBBTC_USDC, BASE_cbBTC, BASE_USDC, amount, false)
        .received;
        _fundBob(BASE_cbBTC, amount);

        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__NegativeSlippage.selector, filled, filled + 1
            )
        );
        tychoRouter.singleSwap(
            amount,
            BASE_cbBTC,
            BASE_USDC,
            filled + 1,
            filled + 1,
            BOB,
            noClientFee(),
            encodeSingleSwap(
                HANJI_EXECUTOR,
                abi.encodePacked(CBBTC_USDC, BASE_cbBTC, BASE_USDC)
            )
        );
        vm.stopPrank();
    }

    /// @dev Once the quoters' prices are a few seconds old their book is empty. A sell then fills
    ///      nothing without the orderbook reverting, and the executor refuses it.
    function testStaleBookSell() public {
        uint256 amount = 1e6;
        _fundBob(BASE_cbBTC, amount);
        vm.warp(forkTimestamp + 10);
        vm.expectRevert(HanjiOrders.HanjiOrders__NothingFilled.selector);
        _swapThroughRouter(CBBTC_USDC, BASE_cbBTC, BASE_USDC, amount);
    }

    /// @dev A buy from a stale book is refused by the orderbook itself, which will not transfer
    ///      zero tokens (ZeroTokenTransferNotAllowed, 0x7c329980), before the executor checks it.
    function testStaleBookBuy() public {
        uint256 amount = 1000e6;
        _fundBob(BASE_USDC, amount);
        vm.warp(forkTimestamp + 10);
        vm.expectRevert(bytes4(0x7c329980));
        _swapThroughRouter(CBBTC_USDC, BASE_USDC, BASE_cbBTC, amount);
    }

    /// @dev Selling more than the bids hold would leave the rest at the router: the executor
    ///      refuses it.
    function testSellPastBook() public {
        uint256 amount = 1000e8;
        _fundBob(BASE_cbBTC, amount);
        vm.expectPartialRevert(HanjiOrders.HanjiOrders__PartialSell.selector);
        _swapThroughRouter(CBBTC_USDC, BASE_cbBTC, BASE_USDC, amount);
    }

    /// @dev Buying with more than the asks cost would leave the rest at the router: the executor
    ///      refuses it.
    function testBuyPastBook() public {
        uint256 amount = 100_000_000e6;
        _fundBob(BASE_USDC, amount);
        vm.expectPartialRevert(HanjiOrders.HanjiOrders__PartialBuy.selector);
        _swapThroughRouter(CBBTC_USDC, BASE_USDC, BASE_cbBTC, amount);
    }

    /// @dev Gives Bob `amount` of `token` and approves the router for it, leaving Bob pranked
    ///      for the swap, so a test can set its revert expectation in between.
    function _fundBob(address token, uint256 amount) internal {
        deal(token, BOB, amount);
        vm.startPrank(BOB);
        IERC20(token).approve(tychoRouterAddr, amount);
    }

    /// @dev Bob's single swap of `amount` on `orderbook` through the router, with any output
    ///      accepted.
    function _swapThroughRouter(
        address orderbook,
        address tokenIn,
        address tokenOut,
        uint256 amount
    ) internal {
        tychoRouter.singleSwap(
            amount,
            tokenIn,
            tokenOut,
            1,
            1,
            BOB,
            noClientFee(),
            encodeSingleSwap(
                HANJI_EXECUTOR, abi.encodePacked(orderbook, tokenIn, tokenOut)
            )
        );
        vm.stopPrank();
    }

    /// @dev The router swap through the Rust-encoded calldata `name` pays what the transaction's
    ///      sender filling `amount` on the orderbook directly receives, leaves at the router
    ///      exactly the input that fill did not spend, and leaves no allowance behind.
    function _assertRouterFillsAsTheSender(
        string memory name,
        address orderbook,
        address input,
        address output,
        uint256 amount
    ) internal {
        Fill memory direct =
            _directFill(orderbook, input, output, amount, false);
        assertGt(direct.received, 0);
        if (input == ETH_ADDRESS) deal(BOB, amount);
        else deal(input, BOB, amount);

        uint256 received = _routerSwap(name, input, output, amount);

        assertEq(received, direct.received);
        assertEq(_balance(input, tychoRouterAddr), amount - direct.spent);
        if (input != ETH_ADDRESS) {
            assertEq(IERC20(input).allowance(tychoRouterAddr, orderbook), 0);
        }
    }

    /// @dev A router swap through the Rust-encoded calldata `name`, checking that BOB receives
    ///      what the router reports and that nothing of the output is left at the router.
    function _routerSwap(
        string memory name,
        address input,
        address output,
        uint256 amount
    ) internal returns (uint256 received) {
        uint256 before = _balance(output, BOB);
        vm.startPrank(BOB);
        uint256 value;
        if (input == ETH_ADDRESS) {
            value = amount;
        } else {
            IERC20(input).approve(tychoRouterAddr, amount);
        }
        (bool success, bytes memory result) =
            tychoRouterAddr.call{value: value}(loadCallDataFromFile(name));
        vm.stopPrank();
        assertTrue(success, "Rust-encoded Hanji swap failed");
        received = abi.decode(result, (uint256));
        assertEq(_balance(output, BOB) - before, received);
        assertEq(_balance(output, tychoRouterAddr), 0);
    }

    /// @dev What the orderbook fills for `amount` when called directly, measured on a snapshot
    ///      that is rolled back: the input it takes and the output it pays.
    function _directFill(
        address orderbook,
        address input,
        address output,
        uint256 amount,
        bool asContract
    ) internal returns (Fill memory fill) {
        uint256 snapshot = vm.snapshotState();
        fill = _fill(orderbook, input, output, amount, asContract);
        vm.revertToState(snapshot);
    }

    /// @dev Fills `amount` of `input` for `output` on the orderbook directly, from a fresh taker:
    ///      a contract that is not the transaction's sender when `asContract`, the sender itself
    ///      otherwise.
    function _fill(
        address orderbook,
        address input,
        address output,
        uint256 amount,
        bool asContract
    ) internal returns (Fill memory fill) {
        address taker = makeAddr(
            asContract ? "hanji contract taker" : "hanji sender taker"
        );
        uint256 value;
        if (input == ETH_ADDRESS) {
            deal(taker, amount);
            value = amount;
        } else {
            deal(input, taker, amount);
            vm.prank(taker);
            IERC20(input).approve(orderbook, amount);
        }
        uint256 inBefore = _balance(input, taker);
        uint256 outBefore = _balance(output, taker);
        (
            uint256 scalingX,
            uint256 scalingY,
            address tokenX,,
            bool supportsNativeEth,
            bool isTokenXWeth,,,,,,,
        ) = IHanjiOrderbook(orderbook).getConfig();
        bool sellBase = supportsNativeEth && isTokenXWeth
            ? input == ETH_ADDRESS
            : input == tokenX;
        // No test warps between a snapshot and its rollback, so the timestamp is the fill's.
        // forge-lint: disable-next-line(environment-read-across-mutation) Read at the fill's own timestamp.
        uint256 expires = block.timestamp + 1;
        if (asContract) {
            vm.etch(taker, hex"00");
            vm.prank(taker);
        } else {
            vm.prank(taker, taker);
        }
        if (sellBase) {
            IHanjiOrderbook(orderbook).placeOrder{value: value}(
                true,
                uint128(amount / scalingX),
                MIN_PRICE,
                type(uint128).max,
                true,
                false,
                true,
                expires
            );
        } else {
            IHanjiOrderbook(orderbook)
            .placeMarketOrderWithTargetValue{value: value}(
                false,
                uint128(amount / scalingY),
                MAX_PRICE,
                type(uint128).max,
                true,
                expires
            );
        }
        fill.spent = inBefore - _balance(input, taker);
        fill.received = _balance(output, taker) - outBefore;
    }

    function _balance(address token, address owner)
        internal
        view
        returns (uint256)
    {
        return token == ETH_ADDRESS
            ? owner.balance
            : IERC20(token).balanceOf(owner);
    }
}
