// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {
    SafeERC20,
    IERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {
    IERC20Metadata
} from "@openzeppelin/contracts/token/ERC20/extensions/IERC20Metadata.sol";
import {Address} from "@openzeppelin/contracts/utils/Address.sol";
import {Constants} from "../Constants.sol";
import {TestUtils} from "../TestUtils.sol";
import {IExecutor} from "@interfaces/IExecutor.sol";
import {IPropAMM} from "@interfaces/IPropAMM.sol";

interface IEfficientPropDoor {
    /// The door's `quote` where its listing fills nothing in the block.
    error NoFill();

    /// The listing door's base token, the pair's first.
    function BASE() external view returns (address);
}

/// @notice Fills an Efficient PropAMM listing door on Ethereum through the
/// PropAMMExecutor deployed there, both directions: the executor pushes the
/// input into the door and calls its `swap` with `block.timestamp` as the
/// deadline, which the door takes. On Ethereum a fill reads the maker's quote
/// only in the block the maker's update landed in (and the next where the
/// listing and the quote carry), and reverts `NoWord` in any other.
///
/// Runs against `EFFICIENT_PROP_ETH_RPC`, an Ethereum node or fork whose
/// latest block carries the update of `EFFICIENT_PROP_ETH_DOOR`'s quote
/// contract, and is skipped without either. A fork test runs in the latest
/// block's number and time, after its transactions, so each fill here is the
/// first of its side behind the update in that block. Each fill pays exactly
/// the door's quote and costs the gas measured for the listing, within a
/// band. A figure is net of the refund a fill earns as the only fill of its
/// transaction, which no call can read: this frame meters the call before
/// refunds and is held to the figure plus that refund
/// (`CUSTODY_FILL_REFUND`, or a routed fill's own in
/// `EFFICIENT_PROP_ETH_SELL_REFUND` and `EFFICIENT_PROP_ETH_BUY_REFUND`).
/// `EFFICIENT_PROP_ETH_BASE_IN` and `EFFICIENT_PROP_ETH_QUOTE_IN`
/// are the amounts sold each way, at or above the listing's least fill.
/// `EFFICIENT_PROP_ETH_SELL_GAS` and `EFFICIENT_PROP_ETH_BUY_GAS` are the
/// figures, or, where they are not set, `SELL_BASE_PRINT_SWAP_GAS` and
/// `BUY_BASE_PRINT_SWAP_GAS` below. tycho-simulation charges no listing its
/// own: every fill is charged its kind's figure, under the least measured
/// (in its `efficient_prop/state.rs` and `steps.rs`). What a routed fill
/// spends follows its pool's state:
/// `EFFICIENT_PROP_ETH_SELL_OVER` and
/// `EFFICIENT_PROP_ETH_BUY_OVER` widen the band above the figure for it. With
/// `EFFICIENT_PROP_ETH_NO_UPDATE` true, the latest block carries no update of
/// that quote contract: the door then quotes nothing and every fill reverts
/// `NoWord`.
contract EfficientPropDoorEthereumForkTest is TestUtils, Constants {
    using SafeERC20 for IERC20;

    /// The PropAMMExecutor `executor_addresses.json` lists for Ethereum.
    address constant EXECUTOR = 0xc196f22d69d41A2B1DbF6ef8d28C09bc2CA4E4fa;
    /// The gas a fill selling the door's base and one buying it are held to
    /// where `EFFICIENT_PROP_ETH_SELL_GAS` and `EFFICIENT_PROP_ETH_BUY_GAS`
    /// are not set: the least measured at Ethereum block 26,685,860 on a
    /// listing that reads a price print and has no credit mode.
    uint256 constant SELL_BASE_PRINT_SWAP_GAS = 109_596;
    uint256 constant BUY_BASE_PRINT_SWAP_GAS = 107_457;
    /// `OWN_TOKENS_GAS` in tycho-simulation's `efficient_prop/state.rs`: the
    /// least a book charges a fill sent direct, so no fill may cost less.
    uint256 constant OWN_TOKENS_GAS = 91_000;
    /// How far a fill's gas may fall under the measured gas and its refund.
    /// Each figure is the least first fill seen across runs in real
    /// transactions, where same-size first fills vary by up to about 500 gas
    /// from run to run. This frame meters the same call its own way: its
    /// same-size fills have varied by up to about 750 from run to run, and
    /// have come in up to about 340 under the figure.
    uint256 constant BAND_UNDER = 600;
    /// How far it may rise over that: this frame's swing, and other
    /// sizes costing up to about 1,100 more.
    uint256 constant BAND_OVER = 1500;
    /// What a custody fill earns back at its transaction's end as the only
    /// fill there: the router's transfer writes the door's balance of the
    /// input from zero and the fill clears it. Read from traces of real
    /// transactions on the fork, the same on wstETH, WETH, USDC and USDT.
    uint256 constant CUSTODY_FILL_REFUND = 19_900;
    /// `NoWord()`: the front's refusal of a fill in a block without the
    /// quote's update.
    bytes4 constant NO_WORD = bytes4(keccak256("NoWord()"));

    /// A taker no earlier call in a test touched.
    address constant RECEIVER =
        address(uint160(uint256(keccak256("efficient-prop-receiver"))));

    /// The listing door filled, `EFFICIENT_PROP_ETH_DOOR`.
    address door;
    /// The door's base and quote tokens.
    address base;
    address quoteToken;
    /// The amounts sold each way.
    uint256 baseIn;
    uint256 quoteIn;
    /// Whether the latest block carries no update of the door's quote.
    bool noUpdate;
    /// The measured gas the fills are held to.
    uint256 sellGas;
    uint256 buyGas;
    /// The refund each fill earns, which its measured gas is net of.
    uint256 sellRefund;
    uint256 buyRefund;
    /// How far each fill may rise over its measured gas and refund.
    uint256 sellOver;
    uint256 buyOver;

    function setUp() public virtual {
        string memory rpc = vm.envOr("EFFICIENT_PROP_ETH_RPC", string(""));
        door = vm.envOr("EFFICIENT_PROP_ETH_DOOR", address(0));
        if (bytes(rpc).length == 0 || door == address(0)) {
            vm.skip(true);
            return;
        }
        baseIn = vm.envUint("EFFICIENT_PROP_ETH_BASE_IN");
        quoteIn = vm.envUint("EFFICIENT_PROP_ETH_QUOTE_IN");
        noUpdate = vm.envOr("EFFICIENT_PROP_ETH_NO_UPDATE", false);
        sellGas =
            vm.envOr("EFFICIENT_PROP_ETH_SELL_GAS", SELL_BASE_PRINT_SWAP_GAS);
        buyGas = vm.envOr("EFFICIENT_PROP_ETH_BUY_GAS", BUY_BASE_PRINT_SWAP_GAS);
        sellRefund =
            vm.envOr("EFFICIENT_PROP_ETH_SELL_REFUND", CUSTODY_FILL_REFUND);
        buyRefund =
            vm.envOr("EFFICIENT_PROP_ETH_BUY_REFUND", CUSTODY_FILL_REFUND);
        sellOver = vm.envOr("EFFICIENT_PROP_ETH_SELL_OVER", BAND_OVER);
        buyOver = vm.envOr("EFFICIENT_PROP_ETH_BUY_OVER", BAND_OVER);
        vm.createSelectFork(rpc);
        _readPair();
    }

    function _readPair() internal {
        base = IEfficientPropDoor(door).BASE();
        IPropAMM.TokenPair memory pair = IPropAMM(door).getPairs()[0];
        quoteToken = pair.token0 == base ? pair.token1 : pair.token0;
    }

    function testExecutorIsDeployed() public view {
        assertEq(block.chainid, 1);
        assertGt(EXECUTOR.code.length, 0);
        assertGt(door.code.length, 0);
        // The executor names the door as the address the router funds, and
        // takes the input pushed there.
        (
            uint8 transferType,
            address funded,
            address tokenIn,
            address tokenOut,
            bool outputToRouter
        ) = _transferData(abi.encodePacked(door, base, quoteToken));
        // TransferType.Transfer: the router sends its input to the door.
        assertEq(transferType, 0);
        assertEq(funded, door);
        assertEq(tokenIn, base);
        assertEq(tokenOut, quoteToken);
        assertFalse(outputToRouter);
    }

    function testSellBaseMatchesQuote() public {
        _assertSwap(base, quoteToken, baseIn, sellGas, sellRefund, sellOver);
    }

    function testBuyBaseMatchesQuote() public {
        _assertSwap(quoteToken, base, quoteIn, buyGas, buyRefund, buyOver);
    }

    function _transferData(bytes memory data)
        internal
        view
        returns (
            uint8 transferType,
            address funded,
            address tokenIn,
            address tokenOut,
            bool outputToRouter
        )
    {
        bytes memory answer = Address.functionStaticCall(
            EXECUTOR, abi.encodeCall(IExecutor.getTransferData, (data))
        );
        (transferType, funded, tokenIn, tokenOut, outputToRouter) =
            abi.decode(answer, (uint8, address, address, address, bool));
    }

    function _assertSwap(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 measuredSwapGas,
        uint256 refund,
        uint256 over
    ) internal {
        // The encoder's layout: the door, then the two tokens.
        bytes memory data = abi.encodePacked(door, tokenIn, tokenOut);
        // The router holds the input, and the receiver already holds some of
        // the output, as a returning taker does.
        deal(tokenIn, address(this), amountIn);
        deal(tokenOut, RECEIVER, 10 ** IERC20Metadata(tokenOut).decimals());

        // The fill first, so that it runs on accounts and slots no earlier
        // call in this transaction touched, as a route's first fill does.
        uint256 beforeFill = vm.snapshotState();
        if (noUpdate) {
            try this.hop(data, amountIn) {
                revert("a fill in a block without the update filled");
            } catch (bytes memory reason) {
                assertEq(bytes4(reason), NO_WORD);
            }
            vm.revertToState(beforeFill);
            vm.expectRevert(IEfficientPropDoor.NoFill.selector);
            IPropAMM(door).quote(tokenIn, tokenOut, amountIn);
            return;
        }
        (uint256 amountOut, uint256 swapGas) = this.hop(data, amountIn);
        vm.revertToState(beforeFill);
        uint256 quoted = IPropAMM(door).quote(tokenIn, tokenOut, amountIn);

        emit log_named_uint("executor swap gas", swapGas);
        assertGt(quoted, 0);
        assertEq(amountOut, quoted);
        // What the fill costs its transaction is this frame's gas less the
        // refund the fill earns there.
        assertGe(swapGas, OWN_TOKENS_GAS + refund);
        assertGe(swapGas + BAND_UNDER, measuredSwapGas + refund);
        assertLe(swapGas, measuredSwapGas + refund + over);
    }

    /// The router's hop around the executor, as `Dispatcher` makes it: the
    /// executor's transfer data, the receiver's output balance, the input sent
    /// to the address the executor names, then a delegatecall of the
    /// executor's `swap`. Only that delegatecall is metered: the part of a
    /// swap tycho-simulation charges for, the router's own transfers being
    /// charged on top of it. A test calls it through `this`, so that it runs
    /// in a fresh frame, as the router's does.
    function hop(bytes calldata data, uint256 amountIn)
        external
        returns (uint256 amountOut, uint256 swapGas)
    {
        (, address funded, address tokenIn, address tokenOut,) =
            _transferData(data);
        uint256 balanceBefore = IERC20(tokenOut).balanceOf(RECEIVER);
        IERC20(tokenIn).safeTransfer(funded, amountIn);

        uint256 gasBefore = gasleft();
        // forge-lint: disable-next-item(low-level-calls) Solidity has no high-level delegatecall.
        (bool success, bytes memory result) = EXECUTOR.delegatecall(
            abi.encodeCall(IExecutor.swap, (amountIn, data, RECEIVER))
        );
        swapGas = gasBefore - gasleft();
        Address.verifyCallResult(success, result);
        amountOut = IERC20(tokenOut).balanceOf(RECEIVER) - balanceBefore;
    }
}

/// @notice The same fills at a block in which a listing's quote stood: one that
/// its pool pays with a further loan at Morpho Blue, and one that it pays from
/// its own tokens by its own swap. What each spends in the executor, net of its
/// refund, lies within a fifth of what tycho-simulation charges it. The loan
/// spends less than its charge, in part as one earlier in the block had already
/// added the market's interest. The other's pool held none of the token it
/// takes: `FIRST_BALANCE_GAS`, which a pool that holds some doesn't pay, comes
/// on top.
contract EfficientPropDoorPinnedEthereumForkTest is
    EfficientPropDoorEthereumForkTest
{
    uint256 constant FORK_BLOCK = 26_730_221;
    address constant LISTING_DOOR = 0x375230cbF28B7F505ed3DC7D4AD26f0B1E7B2628;
    /// tycho-simulation's charges on Ethereum: a further loan at Morpho Blue in
    /// `efficient_prop/steps.rs`, and `own_tokens_route_gas` in `state.rs`.
    uint256 constant MORPHO_FURTHER_LOAN_GAS = 550_000;
    uint256 constant OWN_TOKENS_ROUTE_GAS = 255_000;
    /// What the loan's fill earns back at its transaction's end.
    uint256 constant LOAN_FILL_REFUND = 59_700;
    /// What writing a balance from zero costs over writing a standing one:
    /// 20,000 against 2,900.
    uint256 constant FIRST_BALANCE_GAS = 17_100;
    uint256 constant AMOUNT_IN = 0.1 ether;

    function setUp() public override {
        vm.createSelectFork(vm.rpcUrl("mainnet"), FORK_BLOCK);
        door = LISTING_DOOR;
        _readPair();
        (baseIn, quoteIn) = (AMOUNT_IN, AMOUNT_IN);
        (sellGas, sellOver) = _within(MORPHO_FURTHER_LOAN_GAS);
        (buyGas, buyOver) = _within(OWN_TOKENS_ROUTE_GAS);
        buyGas += FIRST_BALANCE_GAS;
        (sellRefund, buyRefund) = (LOAN_FILL_REFUND, CUSTODY_FILL_REFUND);
    }

    /// The least a fill charged `charge` may spend, and how far over that.
    function _within(uint256 charge)
        internal
        pure
        returns (uint256 least, uint256 over)
    {
        return (charge * 4 / 5, charge * 2 / 5);
    }
}
