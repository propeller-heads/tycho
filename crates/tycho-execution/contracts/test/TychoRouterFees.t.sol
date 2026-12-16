pragma solidity ^0.8.26;

import "./TychoRouterTestSetup.sol";
import {FeeCalculator} from "@src/FeeCalculator.sol";
import {
    TychoRouter__InvalidClientSignature,
    TychoRouter__ExpiredClientSignature,
    TychoRouter__FeesExceedOutput,
    ClientFeeParams
} from "@src/TychoRouterV3.sol";
import {FeeRecipient, FeeInput} from "../lib/FeeStructs.sol";
import {IFeeCalculator, CustomFees} from "@interfaces/IFeeCalculator.sol";
import {ERC1271Wallet, NonERC1271Wallet} from "./ClientFeeTestHelper.sol";
import {
    ALICE,
    ALICE_PK,
    CLIENT_FEE_RECEIVER_PK,
    DAI_ADDR,
    USDC_ADDR,
    WETH_ADDR
} from "./Constants.sol";
import {NativeWrapDeployment} from "./deployments/NativeWrap.sol";
import {
    DAI_WETH_UNIV2_POOL,
    UniswapV2Deployment
} from "./deployments/UniswapV2.sol";
import {RevertingReceiver} from "./SubsidyPayer.t.sol";
import {Address} from "@openzeppelin/contracts/utils/Address.sol";
import {Dispatcher__UnapprovedExecutor} from "@src/Dispatcher.sol";
import {
    ReentrancyGuard
} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";

/// @dev Malicious FeeCalculator that claims one wei more in fees than the
///      swap produced. Mirrors the real implementation's [router, client]
///      return shape so the only deviation under test is the total amount.
contract OverchargingFeeCalculator is IFeeCalculator {
    function calculateFee(FeeInput memory feeInput)
        external
        pure
        returns (FeeRecipient[] memory feeRecipients)
    {
        feeRecipients = new FeeRecipient[](2);
        feeRecipients[0] = FeeRecipient({
            recipient: address(0xFEE), feeAmount: feeInput.actualAmountOut
        });
        feeRecipients[1] =
            FeeRecipient({recipient: feeInput.client, feeAmount: 1});
    }

    function mustOutputThroughRouter(uint32, address, address, address)
        external
        pure
        returns (bool)
    {
        return true;
    }

    function getAllClientFees(uint256, uint256)
        external
        pure
        returns (address[] memory clients, CustomFees[] memory fees)
    {
        return (new address[](0), new CustomFees[](0));
    }

    function getEffectiveRouterFees(address, address, address)
        external
        pure
        returns (uint32, uint32)
    {
        return (0, 0);
    }
}

/// @dev FeeCalculator that charges one fixed fee to one recipient on every
///      swap. The recipient can be any address, including address(0).
contract FixedFeeCalculator is IFeeCalculator {
    address private immutable _recipient;
    uint256 private immutable _feeAmount;

    constructor(address recipient, uint256 feeAmount) {
        _recipient = recipient;
        _feeAmount = feeAmount;
    }

    function calculateFee(FeeInput memory)
        external
        view
        returns (FeeRecipient[] memory feeRecipients)
    {
        feeRecipients = new FeeRecipient[](1);
        feeRecipients[0] =
            FeeRecipient({recipient: _recipient, feeAmount: _feeAmount});
    }

    function mustOutputThroughRouter(uint32, address, address, address)
        external
        pure
        returns (bool)
    {
        return true;
    }

    function getAllClientFees(uint256, uint256)
        external
        pure
        returns (address[] memory clients, CustomFees[] memory fees)
    {
        return (new address[](0), new CustomFees[](0));
    }

    function getEffectiveRouterFees(address, address, address)
        external
        pure
        returns (uint32, uint32)
    {
        return (0, 0);
    }
}

/// @dev Fee recipient that calls back into the router when it receives ETH
///      and lets the router's revert, if any, fail the transfer.
contract ReenteringFeeRecipient {
    address private immutable _router;
    bytes private _reentryCall;

    constructor(address router, bytes memory reentryCall) {
        _router = router;
        _reentryCall = reentryCall;
    }

    receive() external payable {
        Address.functionCall(_router, _reentryCall);
    }
}

contract TychoRouterFeesTest is
    TychoRouterTestSetup,
    NativeWrapDeployment,
    UniswapV2Deployment
{
    event FeesTaken(address indexed token, FeeRecipient[] fees);

    // Shared by the client signature tests: 1 WETH buys 2018.8 DAI
    // (2018817438608734439722) on the USV2 pool, of which the client's 1% is
    // 20188174386087344397 and ALICE receives the rest.
    uint256 private constant _CLIENT_FEE_AMOUNT_IN = 1 ether;
    // Quoted as the exact pool output, so there is no positive slippage to
    // split off before the client fee is taken.
    uint256 private constant _CLIENT_FEE_EXPECTED_AMOUNT_OUT =
        2018817438608734439722;
    uint256 private constant _CLIENT_FEE_MIN_AMOUNT_OUT = 1900 * 1e18;
    uint256 private constant _EXPECTED_CLIENT_FEE = 20188174386087344397;
    uint256 private constant _EXPECTED_AMOUNT_OUT = 1998629264222647095325;

    function testSingleSwapWithAllFeeTypes() public {
        // Set up fees: 1% router fee on output, 2% client fee, 10% router fee on client fee
        vm.startPrank(FEE_SETTER);
        feeCalculator.setRouterFeeOnOutput(1_000_000); // 1%
        feeCalculator.setRouterFeeOnClientFee(10_000_000); // 10%
        vm.stopPrank();

        // Trade 1 WETH for DAI with 1 swap on Uniswap V2
        uint256 amountIn = 1 ether;

        deal(WETH_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(address(tychoRouterAddr), amountIn);

        // When fees are present, encode receiver as TychoRouterV3 (not ALICE)
        bytes memory protocolData =
            encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR);

        bytes memory swap = encodeSingleSwap(_uniswapV2Executor, protocolData);

        // quotedAmountOut = expected gross output; fees are calculated on this amount
        uint256 quotedAmountOut = 2018817438608734439722;

        // Flow with fees:
        // 1. Swap sends full output to router (2018817438608734439722 DAI)
        // 2. takeFees deducts fees and transfers them to the fee recipients
        // 3. Router transfers amountOut (after fees) to ALICE's address
        // 4. ALICE receives 1958252915450472406531 DAI in her address
        // 5. Fee recipients hold the fees in their addresses

        // Expected fees with all three fee types:
        // 1. clientFee = 2018817438608734439722 * 2_000_000 / 100_000_000 = 40376348772174688794
        //    routerFeeOnClientFee = (2018817438608734439722 * 2_000_000 * 10_000_000) / 100_000_000^2
        //                        = 4037634877217468879
        //    clientPortion = 40376348772174688794 - 4037634877217468879 = 36338713894957219915
        // 2. routerFeeOnOutput = 2018817438608734439722 * 1_000_000 / 100_000_000 = 20188174386087344397
        //    totalRouterFee = 4037634877217468879 + 20188174386087344397 = 24225809263304813276
        // 3. amountOut = 2018817438608734439722 - 36338713894957219915 - 24225809263304813276
        //    = 1958252915450472406531
        uint256 expectedRouterFee = 24225809263304813276;
        uint256 expectedClientFee = 36338713894957219915;
        uint256 expectedAmountOut = 1958252915450472406531;

        // minAmountOut is 5% below quotedAmountOut; total fees are ~3% of
        // quotedAmountOut, so the post-fee output must still clear the min
        // (the slippage check runs on the post-fee output).
        uint256 minAmountOut = quotedAmountOut * 9500 / 10000;
        ClientFeeParams memory feeParams = makeClientFeeParams(
            2_000_000,
            0, // nonce
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            quotedAmountOut,
            minAmountOut,
            ALICE,
            swap,
            tychoRouterAddr,
            CLIENT_FEE_RECEIVER_PK
        );
        FeeRecipient[] memory expectedFees = new FeeRecipient[](2);
        expectedFees[0] = FeeRecipient({
            recipient: routerFeeReceiver, feeAmount: expectedRouterFee
        });
        expectedFees[1] = FeeRecipient({
            recipient: clientFeeReceiver, feeAmount: expectedClientFee
        });
        vm.expectEmit();
        emit FeesTaken(DAI_ADDR, expectedFees);

        uint256 swapOutput = tychoRouter.singleSwap(
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            quotedAmountOut,
            minAmountOut,
            ALICE,
            feeParams,
            swap
        );
        vm.stopPrank();

        assertEq(swapOutput, expectedAmountOut);

        // Check router fee receiver balance
        uint256 routerFeeReceiverBalance =
            IERC20(DAI_ADDR).balanceOf(routerFeeReceiver);
        assertEq(routerFeeReceiverBalance, expectedRouterFee);

        // Check client fee receiver balance
        uint256 clientFeeReceiverBalance =
            IERC20(DAI_ADDR).balanceOf(clientFeeReceiver);
        assertEq(clientFeeReceiverBalance, expectedClientFee);

        // Check ALICE received the output after fees
        uint256 userBalance = IERC20(DAI_ADDR).balanceOf(ALICE);
        assertEq(userBalance, expectedAmountOut);
    }

    function testSingleSwapWithClientFees() public {
        // Tests swapping WETH -> DAI on a USV2 pool with client fees
        // Swap is 1 WETH for 2018.8 DAI (2018817438608734439722)
        // Client takes 1% ->  20.18 DAI (20188174386087344397)

        deal(WETH_ADDR, ALICE, 1 ether);
        uint256 balanceBefore = IERC20(DAI_ADDR).balanceOf(ALICE);

        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, type(uint256).max);

        bytes memory callData =
            loadCallDataFromFile("test_single_swap_with_client_fees");
        uint256 expectedFeeAmount = 20188174386087344397;
        FeeRecipient[] memory expectedFees = new FeeRecipient[](2);
        expectedFees[0] = FeeRecipient({
            recipient: feeCalculator.getRouterFeeReceiver(), feeAmount: 0
        });
        expectedFees[1] = FeeRecipient({
            recipient: clientFeeReceiver, feeAmount: expectedFeeAmount
        });
        vm.expectEmit();
        emit FeesTaken(DAI_ADDR, expectedFees);
        (bool success,) = tychoRouterAddr.call(callData);

        vm.stopPrank();

        uint256 balanceAfter = IERC20(DAI_ADDR).balanceOf(ALICE);
        assertTrue(success, "Call Failed");
        uint256 expectedAmountOut = 1998629264222647095325;
        assertEq(balanceAfter - balanceBefore, expectedAmountOut);

        // Check client fee receiver balance (BOB)
        uint256 clientFeeReceiverBalance =
            IERC20(DAI_ADDR).balanceOf(clientFeeReceiver);
        assertEq(clientFeeReceiverBalance, expectedFeeAmount);
    }

    /// The constructor default, which the shared setup switches off: the router
    /// keeps everything the pool produced above the quote.
    function testSingleSwapCapturesPositiveSlippage() public {
        vm.prank(FEE_SETTER);
        feeCalculator.setRouterPositiveSlippageBps(100_000_000);

        uint256 amountIn = 1 ether;
        // 1 WETH buys 2018.8 DAI on the USV2 pool, quoted at a round 2000
        uint256 quotedAmountOut = 2000 ether;
        uint256 poolAmountOut = 2018817438608734439722;

        deal(WETH_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, amountIn);

        bytes memory swap = encodeSingleSwap(
            _uniswapV2Executor,
            encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR)
        );
        uint256 amountOut = tychoRouter.singleSwap(
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            quotedAmountOut,
            quotedAmountOut,
            ALICE,
            noClientFee(),
            swap
        );
        vm.stopPrank();

        // ALICE receives the quote, the surplus goes to the router fee receiver
        assertEq(amountOut, quotedAmountOut);
        assertEq(IERC20(DAI_ADDR).balanceOf(ALICE), quotedAmountOut);
        assertEq(
            IERC20(DAI_ADDR).balanceOf(routerFeeReceiver),
            poolAmountOut - quotedAmountOut
        );
    }

    function testSingleSwapCapsPositiveSlippage() public {
        vm.startPrank(FEE_SETTER);
        feeCalculator.setRouterPositiveSlippageBps(100_000_000);
        feeCalculator.setPositiveSlippageCap(clientFeeReceiver, 500_000); // 0.5%
        vm.stopPrank();

        uint256 amountIn = 1 ether;
        // 1 WETH buys 2018.8 DAI on the USV2 pool, quoted at a round 2000
        uint256 quotedAmountOut = 2000 ether;
        uint256 poolAmountOut = 2018817438608734439722;
        // 0.5% of the output (~10.09 DAI) is less than the ~18.8 DAI surplus
        uint256 cap = poolAmountOut * 500_000 / 100_000_000;

        deal(WETH_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, amountIn);

        bytes memory swap = encodeSingleSwap(
            _uniswapV2Executor,
            encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR)
        );
        ClientFeeParams memory feeParams = makeClientFeeParams(
            0,
            0, // nonce
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            quotedAmountOut,
            quotedAmountOut,
            ALICE,
            swap,
            tychoRouterAddr,
            CLIENT_FEE_RECEIVER_PK
        );
        uint256 amountOut = tychoRouter.singleSwap(
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            quotedAmountOut,
            quotedAmountOut,
            ALICE,
            feeParams,
            swap
        );
        vm.stopPrank();

        // The router takes the capped surplus, ALICE keeps the rest of it
        assertEq(amountOut, poolAmountOut - cap);
        assertEq(IERC20(DAI_ADDR).balanceOf(ALICE), poolAmountOut - cap);
        assertEq(IERC20(DAI_ADDR).balanceOf(routerFeeReceiver), cap);
    }

    function testSingleSwapSplitsPositiveSlippageWithClient() public {
        vm.startPrank(FEE_SETTER);
        feeCalculator.setRouterPositiveSlippageBps(100_000_000);
        feeCalculator.setClientPositiveSlippageShare(
            clientFeeReceiver, 50_000_000
        );
        vm.stopPrank();

        uint256 amountIn = 1 ether;
        // 1 WETH buys 2018.8 DAI on the USV2 pool, quoted at a round 2000
        uint256 quotedAmountOut = 2000 ether;
        uint256 surplus = 2018817438608734439722 - quotedAmountOut;

        deal(WETH_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, amountIn);

        bytes memory swap = encodeSingleSwap(
            _uniswapV2Executor,
            encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR)
        );
        ClientFeeParams memory feeParams = makeClientFeeParams(
            0,
            0, // nonce
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            quotedAmountOut,
            quotedAmountOut,
            ALICE,
            swap,
            tychoRouterAddr,
            CLIENT_FEE_RECEIVER_PK
        );
        uint256 amountOut = tychoRouter.singleSwap(
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            quotedAmountOut,
            quotedAmountOut,
            ALICE,
            feeParams,
            swap
        );
        vm.stopPrank();

        // ALICE receives the quote, the surplus is split 50/50
        assertEq(amountOut, quotedAmountOut);
        assertEq(IERC20(DAI_ADDR).balanceOf(ALICE), quotedAmountOut);
        assertEq(IERC20(DAI_ADDR).balanceOf(routerFeeReceiver), surplus / 2);
        assertEq(IERC20(DAI_ADDR).balanceOf(clientFeeReceiver), surplus / 2);
    }

    function testSequentialSwapWithClientFees() public {
        // Performs a sequential swap from WETH to USDC through WBTC using USV2 pools
        //
        //   WETH ───(USV2)──> WBTC ───(USV2)──> USDC
        //   1 WETH -> 1951856272 USDC
        // Client takes 1% (19518562 USDC)

        deal(WETH_ADDR, ALICE, 1 ether);
        uint256 balanceBefore = IERC20(USDC_ADDR).balanceOf(ALICE);

        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, type(uint256).max);

        bytes memory callData =
            loadCallDataFromFile("test_sequential_swap_strategy_with_fees");
        uint256 expectedFeeAmount = 19518562;
        FeeRecipient[] memory expectedFees = new FeeRecipient[](2);
        expectedFees[0] = FeeRecipient({
            recipient: feeCalculator.getRouterFeeReceiver(), feeAmount: 0
        });
        expectedFees[1] = FeeRecipient({
            recipient: clientFeeReceiver, feeAmount: expectedFeeAmount
        });
        vm.expectEmit();
        emit FeesTaken(USDC_ADDR, expectedFees);
        (bool success,) = tychoRouterAddr.call(callData);

        vm.stopPrank();

        uint256 balanceAfter = IERC20(USDC_ADDR).balanceOf(ALICE);
        assertTrue(success, "Call Failed");
        uint256 expectedAmountOut = 1932337710;
        assertEq(balanceAfter - balanceBefore, expectedAmountOut);

        // Check client fee receiver balance
        uint256 clientFeeReceiverBalance =
            IERC20(USDC_ADDR).balanceOf(clientFeeReceiver);
        assertEq(clientFeeReceiverBalance, expectedFeeAmount);
    }

    function testRejectsExpiredClientSignature() public {
        uint256 amountIn = 1 ether;
        deal(WETH_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, amountIn);

        bytes memory protocolData =
            encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR);
        bytes memory swap = encodeSingleSwap(_uniswapV2Executor, protocolData);

        ClientFeeParams memory feeParams = ClientFeeParams({
            clientFeeBps: 100,
            clientFeeReceiver: vm.addr(CLIENT_FEE_RECEIVER_PK),
            nonce: 0,
            deadline: block.timestamp - 1,
            clientSignature: new bytes(0)
        });
        feeParams.clientSignature = signClientFee(
            feeParams,
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            1,
            1,
            ALICE,
            swap,
            tychoRouterAddr,
            CLIENT_FEE_RECEIVER_PK
        );

        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__ExpiredClientSignature.selector,
                feeParams.deadline,
                block.timestamp
            )
        );
        tychoRouter.singleSwap(
            amountIn, WETH_ADDR, DAI_ADDR, 1, 1, ALICE, feeParams, swap
        );
        vm.stopPrank();
    }

    function testRejectsWrongSigner() public {
        uint256 amountIn = 1 ether;
        deal(WETH_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, amountIn);

        bytes memory protocolData =
            encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR);
        bytes memory swap = encodeSingleSwap(_uniswapV2Executor, protocolData);

        ClientFeeParams memory feeParams = ClientFeeParams({
            clientFeeBps: 100,
            clientFeeReceiver: vm.addr(CLIENT_FEE_RECEIVER_PK),
            nonce: 0,
            deadline: block.timestamp + 1 hours,
            clientSignature: new bytes(0)
        });
        // Sign with ALICE's key instead of the clientFeeReceiver's key
        feeParams.clientSignature = signClientFee(
            feeParams,
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            1,
            1,
            ALICE,
            swap,
            tychoRouterAddr,
            ALICE_PK
        );

        vm.expectRevert(TychoRouter__InvalidClientSignature.selector);
        tychoRouter.singleSwap(
            amountIn, WETH_ADDR, DAI_ADDR, 1, 1, ALICE, feeParams, swap
        );
        vm.stopPrank();
    }

    function testRejectsManipulatedFee() public {
        uint256 amountIn = 1 ether;
        deal(WETH_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, amountIn);

        bytes memory protocolData =
            encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR);
        bytes memory swap = encodeSingleSwap(_uniswapV2Executor, protocolData);

        // Sign params with 100 bps
        ClientFeeParams memory feeParams = ClientFeeParams({
            clientFeeBps: 100,
            clientFeeReceiver: vm.addr(CLIENT_FEE_RECEIVER_PK),
            nonce: 0,
            deadline: block.timestamp + 1 hours,
            clientSignature: new bytes(0)
        });
        feeParams.clientSignature = signClientFee(
            feeParams,
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            1,
            1,
            ALICE,
            swap,
            tychoRouterAddr,
            CLIENT_FEE_RECEIVER_PK
        );
        // Manipulate: bump fee from 100 to 200 bps after signing
        feeParams.clientFeeBps = 200;

        vm.expectRevert(TychoRouter__InvalidClientSignature.selector);
        tychoRouter.singleSwap(
            amountIn, WETH_ADDR, DAI_ADDR, 1, 1, ALICE, feeParams, swap
        );
        vm.stopPrank();
    }

    function testWrongChainSignature() public {
        uint256 amountIn = 1 ether;
        deal(WETH_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, amountIn);

        bytes memory protocolData =
            encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR);
        bytes memory swap = encodeSingleSwap(_uniswapV2Executor, protocolData);

        ClientFeeParams memory feeParams = ClientFeeParams({
            clientFeeBps: 100,
            clientFeeReceiver: vm.addr(CLIENT_FEE_RECEIVER_PK),
            nonce: 0,
            deadline: block.timestamp + 1 hours,
            clientSignature: new bytes(0)
        });
        // Sign for a different chain — should not verify on the current chain
        feeParams.clientSignature = signClientFeeForChain(
            feeParams,
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            1,
            1,
            ALICE,
            swap,
            tychoRouterAddr,
            block.chainid + 1,
            CLIENT_FEE_RECEIVER_PK
        );

        vm.expectRevert(TychoRouter__InvalidClientSignature.selector);
        tychoRouter.singleSwap(
            amountIn, WETH_ADDR, DAI_ADDR, 1, 1, ALICE, feeParams, swap
        );
        vm.stopPrank();
    }

    /**
     * @dev Funds ALICE, pranks as her, and builds a signed 1% client fee
     *      single swap of 1 WETH for DAI on USV2. `feeReceiver` collects the
     *      fee; `signerPk` signs the EIP-712 digest.
     */
    function _prepareClientFeeSwap(address feeReceiver, uint256 signerPk)
        private
        returns (ClientFeeParams memory feeParams, bytes memory swap)
    {
        deal(WETH_ADDR, ALICE, _CLIENT_FEE_AMOUNT_IN);
        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, _CLIENT_FEE_AMOUNT_IN);

        swap = encodeSingleSwap(
            _uniswapV2Executor,
            encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR)
        );
        feeParams = ClientFeeParams({
            clientFeeBps: 1_000_000, // 1%
            clientFeeReceiver: feeReceiver,
            nonce: 0,
            deadline: block.timestamp + 1 hours,
            clientSignature: new bytes(0)
        });
        feeParams.clientSignature = signClientFee(
            feeParams,
            _CLIENT_FEE_AMOUNT_IN,
            WETH_ADDR,
            DAI_ADDR,
            _CLIENT_FEE_EXPECTED_AMOUNT_OUT,
            _CLIENT_FEE_MIN_AMOUNT_OUT,
            ALICE,
            swap,
            tychoRouterAddr,
            signerPk
        );
    }

    function testContractClientFeeReceiverSignsViaERC1271() public {
        // Same swap as testSingleSwapWithClientFees, but the client fee
        // receiver is a contract wallet that validates the digest through
        // ERC-1271 instead of holding a private key. Its owner signs.
        ERC1271Wallet wallet =
            new ERC1271Wallet(vm.addr(CLIENT_FEE_RECEIVER_PK));
        (ClientFeeParams memory feeParams, bytes memory swap) =
            _prepareClientFeeSwap(address(wallet), CLIENT_FEE_RECEIVER_PK);

        uint256 swapOutput = tychoRouter.singleSwap(
            _CLIENT_FEE_AMOUNT_IN,
            WETH_ADDR,
            DAI_ADDR,
            _CLIENT_FEE_EXPECTED_AMOUNT_OUT,
            _CLIENT_FEE_MIN_AMOUNT_OUT,
            ALICE,
            feeParams,
            swap
        );
        vm.stopPrank();

        assertEq(swapOutput, _EXPECTED_AMOUNT_OUT);
        assertEq(IERC20(DAI_ADDR).balanceOf(ALICE), _EXPECTED_AMOUNT_OUT);
        // The fee is transferred to the contract wallet
        uint256 walletBalance = IERC20(DAI_ADDR).balanceOf(address(wallet));
        assertEq(walletBalance, _EXPECTED_CLIENT_FEE);
    }

    function testDelegatedEOAClientFeeReceiverSignsWithECDSA() public {
        // An EOA with an EIP-7702 delegation designator has code, but still
        // holds its key. ECDSA verification runs before ERC-1271, so the
        // delegate does not need to implement isValidSignature.
        address delegate = address(new NonERC1271Wallet());
        vm.etch(clientFeeReceiver, abi.encodePacked(hex"ef0100", delegate));

        (ClientFeeParams memory feeParams, bytes memory swap) =
            _prepareClientFeeSwap(clientFeeReceiver, CLIENT_FEE_RECEIVER_PK);

        uint256 swapOutput = tychoRouter.singleSwap(
            _CLIENT_FEE_AMOUNT_IN,
            WETH_ADDR,
            DAI_ADDR,
            _CLIENT_FEE_EXPECTED_AMOUNT_OUT,
            _CLIENT_FEE_MIN_AMOUNT_OUT,
            ALICE,
            feeParams,
            swap
        );
        vm.stopPrank();

        assertEq(swapOutput, _EXPECTED_AMOUNT_OUT);
        uint256 clientBalance = IERC20(DAI_ADDR).balanceOf(clientFeeReceiver);
        assertEq(clientBalance, _EXPECTED_CLIENT_FEE);
    }

    function testRejectsERC1271SignatureFromNonOwner() public {
        ERC1271Wallet wallet =
            new ERC1271Wallet(vm.addr(CLIENT_FEE_RECEIVER_PK));
        // ALICE signs, but she does not own the wallet
        (ClientFeeParams memory feeParams, bytes memory swap) =
            _prepareClientFeeSwap(address(wallet), ALICE_PK);

        vm.expectRevert(TychoRouter__InvalidClientSignature.selector);
        tychoRouter.singleSwap(
            _CLIENT_FEE_AMOUNT_IN,
            WETH_ADDR,
            DAI_ADDR,
            _CLIENT_FEE_EXPECTED_AMOUNT_OUT,
            _CLIENT_FEE_MIN_AMOUNT_OUT,
            ALICE,
            feeParams,
            swap
        );
        vm.stopPrank();
    }

    function testRejectsClientFeeReceiverWithoutERC1271() public {
        // The receiver is a contract that holds no key and implements no
        // isValidSignature, so neither verification path can accept the fee
        NonERC1271Wallet wallet = new NonERC1271Wallet();
        (ClientFeeParams memory feeParams, bytes memory swap) =
            _prepareClientFeeSwap(address(wallet), CLIENT_FEE_RECEIVER_PK);

        vm.expectRevert(TychoRouter__InvalidClientSignature.selector);
        tychoRouter.singleSwap(
            _CLIENT_FEE_AMOUNT_IN,
            WETH_ADDR,
            DAI_ADDR,
            _CLIENT_FEE_EXPECTED_AMOUNT_OUT,
            _CLIENT_FEE_MIN_AMOUNT_OUT,
            ALICE,
            feeParams,
            swap
        );
        vm.stopPrank();
    }

    function testSplitSwapWithClientFees() public {
        // Performs a split swap from WETH to USDC though WBTC and DAI using USV2 pools
        //
        //         ┌──(USV2)──> WBTC ───(USV2)──> USDC
        //   WETH ─┤
        //         └──(USV2)──> DAI  ───(USV2)──> USDC
        //  1 WETH -> 991384372 + 1004476082 = 1995860454 USDC
        // Client takes 1% (19958604)

        deal(WETH_ADDR, ALICE, 1 ether);
        uint256 balanceBefore = IERC20(USDC_ADDR).balanceOf(ALICE);

        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, type(uint256).max);

        bytes memory callData =
            loadCallDataFromFile("test_split_swap_strategy_with_fees");
        uint256 expectedFeeAmount = 19958604;
        FeeRecipient[] memory expectedFees = new FeeRecipient[](2);
        expectedFees[0] = FeeRecipient({
            recipient: feeCalculator.getRouterFeeReceiver(), feeAmount: 0
        });
        expectedFees[1] = FeeRecipient({
            recipient: clientFeeReceiver, feeAmount: expectedFeeAmount
        });
        vm.expectEmit();
        emit FeesTaken(USDC_ADDR, expectedFees);
        (bool success,) = tychoRouterAddr.call(callData);

        vm.stopPrank();

        uint256 balanceAfter = IERC20(USDC_ADDR).balanceOf(ALICE);
        assertTrue(success, "Call Failed");
        uint256 expectedAmountOut = 1975901850;
        assertEq(balanceAfter - balanceBefore, expectedAmountOut);

        // Check client fee receiver balance (BOB)
        uint256 clientFeeReceiverBalance =
            IERC20(USDC_ADDR).balanceOf(clientFeeReceiver);
        assertEq(clientFeeReceiverBalance, expectedFeeAmount);
    }

    function testSingleSwapFeeOnTransferTokenSTA() public {
        // STA is a fee token that takes a fee in ALL transfers (by protocols or direct from user to user)
        address STA_ADDR = address(0xa7DE087329BFcda5639247F96140f9DAbe3DeED1);
        address STA_WETH_UNIV2_POOL = 0x59F96b8571E3B11f859A09Eaf5a790A138FC64D0;

        uint256 amountIn = 1 ether;

        deal(WETH_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(address(tychoRouterAddr), amountIn);

        bytes memory protocolData =
            encodeUniswapV2Swap(STA_WETH_UNIV2_POOL, WETH_ADDR, STA_ADDR);

        bytes memory swap = encodeSingleSwap(_uniswapV2Executor, protocolData);

        // router actually received 1271775641957229539568553 STA after pool fee
        uint256 quotedSTA = 1271775641957229539568553;
        ClientFeeParams memory feeParams = makeClientFeeParams(
            10_000,
            0, // nonce
            amountIn,
            WETH_ADDR,
            STA_ADDR,
            quotedSTA,
            quotedSTA * 9800 / 10000,
            ALICE,
            swap,
            tychoRouterAddr,
            CLIENT_FEE_RECEIVER_PK
        );

        uint256 amountOut = tychoRouter.singleSwap(
            amountIn,
            WETH_ADDR,
            STA_ADDR,
            quotedSTA,
            quotedSTA * 9800 / 10000,
            ALICE,
            feeParams,
            swap
        );

        // Pool transfer to router 1284621860562858120776317
        // router actually received 1271775641957229539568553
        // client takes 127177564195722953956
        // so ALICE should get 1271648464393033816614597
        // but actually gets 1258931979749103478448451

        assertEq(amountOut, 1258931979749103478448451);
        assertEq(IERC20(STA_ADDR).balanceOf(ALICE), amountOut);
        assertEq(IERC20(WETH_ADDR).balanceOf(ALICE), 0);

        vm.stopPrank();
    }

    function testSingleSwapAppliesTxOriginCustomFee() public {
        // ALICE (tx.origin) has a custom 1% router fee that overrides the 2% default.
        // No client signature is provided, so tx.origin is used for the fee lookup.
        vm.startPrank(FEE_SETTER);
        feeCalculator.setRouterFeeOnOutput(2_000_000); // 2% default
        feeCalculator.setCustomRouterFeeOnOutput(ALICE, 1_000_000); // 1% override for ALICE
        vm.stopPrank();

        uint256 amountIn = 1 ether;
        deal(WETH_ADDR, ALICE, amountIn);

        // ALICE is both msg.sender and tx.origin
        vm.startPrank(ALICE, ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, amountIn);

        bytes memory protocolData =
            encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR);
        bytes memory swap = encodeSingleSwap(_uniswapV2Executor, protocolData);

        // quotedAmountOut = expected gross output; 1% fee is calculated on this
        uint256 quotedAmountOut = 2018817438608734439722;
        uint256 amountOut = tychoRouter.singleSwap(
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            quotedAmountOut,
            quotedAmountOut * 9800 / 10000,
            ALICE,
            noClientFee(),
            swap
        );
        vm.stopPrank();

        // 1 WETH -> 2018817438608734439722 DAI
        // ALICE's custom 1% fee is used, not the 2% default
        // 2% would be 40376348772174688794; 1% confirms the override
        uint256 expectedRouterFee = 20188174386087344397;
        uint256 expectedAmountOut = 1998629264222647095325;

        assertEq(amountOut, expectedAmountOut);
        assertEq(IERC20(DAI_ADDR).balanceOf(ALICE), expectedAmountOut);
        assertEq(
            IERC20(DAI_ADDR).balanceOf(routerFeeReceiver), expectedRouterFee
        );
    }

    function testSingleSwapSignatureTakesPrecedenceOverTxOrigin() public {
        // ALICE (tx.origin) has a custom 2% router fee.
        // A signed client fee for clientFeeReceiver is also provided.
        // The signed clientFeeReceiver's fee (default, 0%) should be used, not ALICE's 2%.
        vm.startPrank(FEE_SETTER);
        feeCalculator.setCustomRouterFeeOnOutput(ALICE, 2_000_000); // 2% for tx.origin
        vm.stopPrank();

        uint256 amountIn = 1 ether;
        deal(WETH_ADDR, ALICE, amountIn);

        vm.startPrank(ALICE, ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, amountIn);

        bytes memory protocolData =
            encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR);
        bytes memory swap = encodeSingleSwap(_uniswapV2Executor, protocolData);

        uint256 expectedAmountOut = 1900 * 1e18;

        // Signed params: clientFeeReceiver has no custom fee (uses default 0%)
        ClientFeeParams memory feeParams = makeClientFeeParams(
            0,
            0, // nonce
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            expectedAmountOut,
            expectedAmountOut * 9800 / 10000,
            ALICE,
            swap,
            tychoRouterAddr,
            CLIENT_FEE_RECEIVER_PK
        );

        uint256 amountOut = tychoRouter.singleSwap(
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            expectedAmountOut,
            expectedAmountOut * 9800 / 10000,
            ALICE,
            feeParams,
            swap
        );
        vm.stopPrank();

        // clientFeeReceiver (default, 0% router fee) was used — no router fee collected
        uint256 routerFeeBalance = IERC20(DAI_ADDR).balanceOf(routerFeeReceiver);
        assertEq(
            routerFeeBalance,
            0,
            "ALICE tx.origin fee must not apply when signature present"
        );

        // Full output minus zero fees goes to ALICE
        assertEq(IERC20(DAI_ADDR).balanceOf(ALICE), amountOut);
    }

    function testFeesExceedingOutputRevert() public {
        // A malicious or buggy FeeCalculator claiming more fees than the swap
        // produced must revert instead of underflowing the fee accounting.
        _activateFeeCalculator(address(new OverchargingFeeCalculator()));

        uint256 amountIn = 1 ether;
        deal(WETH_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, amountIn);
        bytes memory protocolData =
            encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR);
        bytes memory swap = encodeSingleSwap(_uniswapV2Executor, protocolData);

        uint256 actualAmountOut = 2018817438608734439722;
        uint256 expectedAmountOut = 2000 * 1e18;
        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__FeesExceedOutput.selector,
                actualAmountOut + 1,
                actualAmountOut
            )
        );
        tychoRouter.singleSwap(
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            expectedAmountOut,
            expectedAmountOut * 9800 / 10000,
            ALICE,
            noClientFee(),
            swap
        );
        vm.stopPrank();
    }

    function testFeeBelowMinAmountOut() public {
        // The swap unwraps exactly minAmountOut, so any fee pushes the
        // receiver's amount below it.
        uint256 amountIn = 1 ether;
        uint256 feeAmount = 1;
        _activateFeeCalculator(
            address(new FixedFeeCalculator(address(0xFEE), feeAmount))
        );

        _unwrapWethExpectRevert(
            amountIn,
            abi.encodeWithSelector(
                TychoRouter__NegativeSlippage.selector,
                amountIn - feeAmount,
                amountIn
            )
        );
    }

    function testFeeRecipientRejectsEth() public {
        _activateFeeCalculator(
            address(new FixedFeeCalculator(address(new RevertingReceiver()), 1))
        );

        _unwrapWethExpectRevert(
            1 ether, abi.encodeWithSignature("Error(string)", "no ETH")
        );
    }

    function testFeeRecipientReentersSwap() public {
        bytes memory reentryCall = abi.encodeCall(
            tychoRouter.singleSwap,
            (1, WETH_ADDR, DAI_ADDR, 1, 1, ALICE, noClientFee(), "")
        );
        _activateFeeCalculator(
            address(
                new FixedFeeCalculator(
                    address(
                        new ReenteringFeeRecipient(tychoRouterAddr, reentryCall)
                    ),
                    1
                )
            )
        );

        _unwrapWethExpectRevert(
            1 ether,
            abi.encodeWithSelector(
                ReentrancyGuard.ReentrancyGuardReentrantCall.selector
            )
        );
    }

    function testFeeRecipientReentersCallback() public {
        _activateFeeCalculator(
            address(
                new FixedFeeCalculator(
                    address(
                        new ReenteringFeeRecipient(
                            tychoRouterAddr, hex"12345678"
                        )
                    ),
                    1
                )
            )
        );

        _unwrapWethExpectRevert(
            1 ether,
            abi.encodeWithSelector(
                Dispatcher__UnapprovedExecutor.selector, address(0)
            )
        );
    }

    function testFeeRecipientZeroAddress() public {
        _activateFeeCalculator(address(new FixedFeeCalculator(address(0), 1)));

        _unwrapWethExpectRevert(
            1 ether, abi.encodeWithSelector(TychoRouter__AddressZero.selector)
        );
    }

    function _activateFeeCalculator(address calculator) private {
        vm.startPrank(FEE_SETTER);
        tychoRouter.setFeeCalculator(calculator);
        vm.warp(block.timestamp + tychoRouter.DELAY_FEE_CALCULATOR_ACTIVATION());
        tychoRouter.activateFeeCalculator();
        vm.stopPrank();
    }

    /// @dev Swaps WETH for ETH to ALICE, with `amountIn` as both the expected
    ///      and the minimum output, and expects the swap to revert with
    ///      `revertData`.
    function _unwrapWethExpectRevert(uint256 amountIn, bytes memory revertData)
        private
    {
        deal(WETH_ADDR, ALICE, amountIn);
        bytes memory swap = encodeSingleSwap(
            _nativeWrapExecutor,
            abi.encodePacked(uint8(0)) // isWrapping = false
        );

        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, amountIn);
        vm.expectRevert(revertData);
        tychoRouter.singleSwap(
            amountIn,
            WETH_ADDR,
            ETH_ADDR,
            amountIn, // expected amount out
            amountIn, // min amount out
            ALICE,
            noClientFee(),
            swap
        );
        vm.stopPrank();
    }
}
