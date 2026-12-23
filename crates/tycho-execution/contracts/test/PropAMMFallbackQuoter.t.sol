// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {Test, Vm} from "forge-std/Test.sol";
import {MockERC20} from "forge-std/mocks/MockERC20.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {IPoolManager} from "@uniswap/v4-core/src/interfaces/IPoolManager.sol";
import {IUniswapV3StaticQuoter} from "@interfaces/IUniswapV3StaticQuoter.sol";
import {IPropAMMRouter} from "@interfaces/IPropAMMRouter.sol";
import {TychoFallbackRouter} from "../src/fallback/TychoFallbackRouter.sol";
import {PropAMMFallbackRouter} from "../src/fallback/PropAMMFallbackRouter.sol";

/// @notice Quotes and pays a fixed `amountOut`. A zero `amountOut` reverts the quote; `fails`
/// reverts the swap.
contract FixedPropAMM {
    uint256 public amountOut;
    bool public fails;

    function set(uint256 amountOut_, bool fails_) external {
        amountOut = amountOut_;
        fails = fails_;
    }

    function quote(address, address, uint256) external view returns (uint256) {
        require(amountOut != 0, "FixedPropAMM: inactive");
        return amountOut;
    }

    function swap(
        address,
        address tokenOut,
        uint256,
        uint256,
        address to,
        uint256
    ) external returns (uint256) {
        require(!fails, "FixedPropAMM: failed");
        IERC20(tokenOut).transfer(to, amountOut);
        return amountOut;
    }
}

/// @notice Stands for lambdaclass's router: names a fixed venue and quote. A zero quote reverts,
/// as `quoteV1` does when no venue quotes.
contract FixedPammQuoter {
    address public constant fallbackSwapRouter = address(0x5E11);
    uint256 public bestQuote;
    address public venue;

    function set(uint256 bestQuote_, address venue_) external {
        bestQuote = bestQuote_;
        venue = venue_;
    }

    function quoteV1(address, address, uint256)
        external
        view
        returns (uint256, address)
    {
        require(bestQuote != 0, "NoQuotesAvailable");
        return (bestQuote, venue);
    }
}

/// @notice A Uniswap V2 pair over fixed reserves that pays out of its own balance.
contract FixedReservePair {
    address immutable token0;
    address immutable token1;
    uint112 immutable reserve0;
    uint112 immutable reserve1;

    constructor(
        address tokenA,
        address tokenB,
        uint112 reserveA,
        uint112 reserveB
    ) {
        bool aFirst = tokenA < tokenB;
        token0 = aFirst ? tokenA : tokenB;
        token1 = aFirst ? tokenB : tokenA;
        reserve0 = aFirst ? reserveA : reserveB;
        reserve1 = aFirst ? reserveB : reserveA;
    }

    function getReserves() external view returns (uint112, uint112, uint32) {
        return (reserve0, reserve1, 0);
    }

    function swap(
        uint256 amount0Out,
        uint256 amount1Out,
        address to,
        bytes calldata
    ) external {
        if (amount0Out > 0) IERC20(token0).transfer(to, amount0Out);
        if (amount1Out > 0) IERC20(token1).transfer(to, amount1Out);
    }
}

contract PropAMMFallbackQuoterTest is Test {
    uint256 constant AMOUNT_IN = 1e18;
    // What the pair pays for AMOUNT_IN: 1000:2000 reserves, 30 bps fee.
    uint256 constant PAIR_AMOUNT_OUT = 1_992_013_962_079_806_432;

    MockERC20 tokenIn;
    MockERC20 tokenOut;
    FixedPammQuoter quoter;
    PropAMMFallbackRouter router;
    FixedReservePair pair;
    // The pAMM the solver picked, and a second pAMM that only the quoter knows.
    FixedPropAMM solverPamm;
    FixedPropAMM otherPamm;
    address receiver = makeAddr("receiver");

    function setUp() public {
        tokenIn = new MockERC20();
        tokenIn.initialize("In", "IN", 18);
        tokenOut = new MockERC20();
        tokenOut.initialize("Out", "OUT", 18);
        quoter = new FixedPammQuoter();
        router = _deployRouter(address(quoter));
        pair = new FixedReservePair(
            address(tokenIn), address(tokenOut), 1000e18, 2000e18
        );
        deal(address(tokenOut), address(pair), 100e18);
        solverPamm = new FixedPropAMM();
        otherPamm = new FixedPropAMM();
        deal(address(tokenOut), address(solverPamm), 100e18);
        deal(address(tokenOut), address(otherPamm), 100e18);
    }

    function testRunsVenueTheQuoterNames() public {
        solverPamm.set(2.0e18, false);
        otherPamm.set(2.1e18, false);
        quoter.set(2.1e18, address(otherPamm));
        vm.recordLogs();
        _swap(router);
        assertEq(tokenOut.balanceOf(receiver), 2.1e18);
        assertEq(tokenIn.balanceOf(address(otherPamm)), AMOUNT_IN);
        _assertNoFallbackSwap();
    }

    function testQuoterRevertRunsFallbackWithoutSolverPammQuote() public {
        solverPamm.set(2.1e18, false);
        _expectFallbackSwap(
            address(solverPamm),
            TychoFallbackRouter.FallbackReason.FallbackQuotedHigher
        );
        _swap(router);
        assertEq(tokenOut.balanceOf(receiver), PAIR_AMOUNT_OUT);
    }

    function testQuoterUniswapVenueRunsFallback() public {
        solverPamm.set(2.0e18, false);
        quoter.set(2.2e18, quoter.fallbackSwapRouter());
        _expectFallbackSwap(
            address(solverPamm),
            TychoFallbackRouter.FallbackReason.FallbackQuotedHigher
        );
        _swap(router);
        assertEq(tokenOut.balanceOf(receiver), PAIR_AMOUNT_OUT);
        assertEq(tokenIn.balanceOf(quoter.fallbackSwapRouter()), 0);
    }

    function testVenueBelowFallbackQuoteRunsFallback() public {
        otherPamm.set(1.8e18, false);
        quoter.set(1.8e18, address(otherPamm));
        _expectFallbackSwap(
            address(otherPamm),
            TychoFallbackRouter.FallbackReason.FallbackQuotedHigher
        );
        _swap(router);
        assertEq(tokenOut.balanceOf(receiver), PAIR_AMOUNT_OUT);
    }

    function testVenueEqualToFallbackQuoteRunsVenue() public {
        otherPamm.set(PAIR_AMOUNT_OUT, false);
        quoter.set(PAIR_AMOUNT_OUT, address(otherPamm));
        _swap(router);
        assertEq(tokenIn.balanceOf(address(otherPamm)), AMOUNT_IN);
    }

    /// Kaliber's case: the quoter names a pAMM that reverts for this router.
    function testVenueSwapFailureRunsFallback() public {
        otherPamm.set(2.1e18, true);
        quoter.set(2.1e18, address(otherPamm));
        _expectFallbackSwap(
            address(otherPamm), TychoFallbackRouter.FallbackReason.PrimaryFailed
        );
        _swap(router);
        assertEq(tokenOut.balanceOf(receiver), PAIR_AMOUNT_OUT);
        assertEq(tokenIn.balanceOf(address(otherPamm)), 0);
    }

    function testNoQuoterQuotesSolverPamm() public {
        PropAMMFallbackRouter noQuoter = _deployRouter(address(0));
        solverPamm.set(2.1e18, false);
        _swap(noQuoter);
        assertEq(tokenOut.balanceOf(receiver), 2.1e18);
        assertEq(tokenIn.balanceOf(address(solverPamm)), AMOUNT_IN);
    }

    function _deployRouter(address quoter_)
        internal
        returns (PropAMMFallbackRouter)
    {
        return new PropAMMFallbackRouter(
            IPoolManager(address(0)),
            address(0),
            IUniswapV3StaticQuoter(address(0)),
            IPropAMMRouter(quoter_)
        );
    }

    function _swap(PropAMMFallbackRouter router_) internal {
        // The executor's caller pays the router first.
        deal(address(tokenIn), address(router_), AMOUNT_IN);
        router_.swap(
            TychoFallbackRouter.Swap({
                tokenIn: address(tokenIn),
                tokenOut: address(tokenOut),
                amountIn: AMOUNT_IN,
                receiver: receiver
            }),
            address(solverPamm),
            abi.encodePacked(
                uint8(TychoFallbackRouter.FallbackProtocol.UniswapV2),
                address(pair),
                uint8(30)
            )
        );
    }

    function _expectFallbackSwap(
        address venue,
        TychoFallbackRouter.FallbackReason reason
    ) internal {
        vm.expectEmit(true, true, true, true, address(router));
        emit TychoFallbackRouter.FallbackSwap(
            venue,
            address(tokenIn),
            address(tokenOut),
            AMOUNT_IN,
            TychoFallbackRouter.FallbackProtocol.UniswapV2,
            reason
        );
    }

    function _assertNoFallbackSwap() internal {
        Vm.Log[] memory logs = vm.getRecordedLogs();
        for (uint256 i = 0; i < logs.length; i++) {
            assertFalse(
                logs[i].emitter == address(router)
                    && logs[i].topics[0]
                        == TychoFallbackRouter.FallbackSwap.selector,
                "FallbackSwap emitted"
            );
        }
    }
}
