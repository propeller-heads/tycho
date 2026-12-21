pragma solidity ^0.8.26;

import "../TestUtils.sol";
import "../TychoRouterTestSetup.sol";
import {
    EkuboV3LimitOrdersExecutor,
    EkuboV3LimitOrdersExecutor__CoreOnly,
    EkuboV3LimitOrdersExecutor__InvalidDataLength,
    EkuboV3LimitOrdersExecutor__NoOutput,
    EkuboV3LimitOrdersExecutor__UnknownCallback,
    EkuboV3LimitOrdersExecutor__ZeroLimitOrdersAddress
} from "@src/executors/ekubo_v3/EkuboV3LimitOrdersExecutor.sol";
import {CORE, CORE_ADDRESS} from "@src/executors/ekubo_v3/EkuboV3Executor.sol";
import {TransferManager} from "@src/TransferManager.sol";
import {TychoRouter__NegativeSlippage} from "@src/TychoRouterV3.sol";
import {ICore} from "@ekubo-v3/interfaces/ICore.sol";
import {
    IFlashAccountant,
    ILocker
} from "@ekubo-v3/interfaces/IFlashAccountant.sol";
import {IExposedStorage} from "@ekubo-v3/interfaces/IExposedStorage.sol";
import {ExposedStorageLib} from "@ekubo-v3/libraries/ExposedStorageLib.sol";
import {FlashAccountantLib} from "@ekubo-v3/libraries/FlashAccountantLib.sol";
import {NATIVE_TOKEN_ADDRESS} from "@ekubo-v3/math/constants.sol";
import {PoolBalanceUpdate} from "@ekubo-v3/types/poolBalanceUpdate.sol";
import {SafeTransferLib} from "@solady/utils/SafeTransferLib.sol";
import {LibCall} from "@solady/utils/LibCall.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {Math} from "@openzeppelin/contracts/utils/math/Math.sol";
import {SignedMath} from "@openzeppelin/contracts/utils/math/SignedMath.sol";
import {SafeCastLib} from "@solady/utils/SafeCastLib.sol";
import {
    Constants,
    ETH_ADDR,
    USDC_ADDR,
    USDS_ADDR,
    WBTC_ADDR
} from "../Constants.sol";
import {
    EKUBO_V3_LIMIT_ORDERS,
    EkuboV3LimitOrdersDeployment
} from "../deployments/EkuboV3LimitOrders.sol";
import {EkuboV3Deployment} from "../deployments/EkuboV3.sol";
import {DollarStoreDeployment} from "../deployments/DollarStore.sol";

// The block before the first fill of the book's first order (0x8068…9b3d, in
// block 26674533): the ETH/USDC book holds one ask of 0.0015 ETH at level
// -204355 and nothing else.
uint256 constant LIMIT_ORDERS_FORK_BLOCK = 26674532;

// The band of that level, the 256 levels of bitmap word 31969, which the
// Rust-encoded takes name as their window.
int24 constant BAND_MIN_LEVEL = -204544;
int24 constant BAND_MAX_LEVEL = -204289;

// The gas `EkuboV3LimitOrdersState` charges: `base_gas` for a take of part of
// one level, `exhausted_level_gas` more for each level it exhausts and
// `promoted_cohort_gas` more for each queued cohort it promotes. A test in
// tycho-simulation checks its constants against this file. `testGasOfTakes`
// fails if any is below what it measures, or more than
// `LIMIT_ORDERS_GAS_SLACK` above.
string constant LIMIT_ORDERS_GAS_FILE =
    "test/assets/ekubo_v3_limit_orders_gas.json";
uint256 constant LIMIT_ORDERS_GAS_SLACK = 1_000;

// `LimitOrdersStorageLayout`: the head of a level is at `bookId +
// LEVELS_OFFSET + (isToken1 << 25) + (levelIndex << 1)`, modulo 2**256, and
// its queued cohort in the next slot.
uint256 constant LIMIT_ORDERS_LEVELS_OFFSET =
    0xb82294549807ef52c6f5b5760b8d737ceb017955058f25534976edb072b412ef;
int256 constant LIMIT_ORDERS_LEVEL_INDEX_OFFSET = 0x800000;

/// What a take can fill at `level` of the `token0`/`token1` book, on the bids
/// (which sell token1) or the asks: what is left of the head cohort, the low
/// 112 bits of the level's head, and the size queued behind it.
function limitOrdersLevel(
    address token0,
    address token1,
    bool bids,
    int24 level
) view returns (uint256 remaining, uint256 queued) {
    uint256 offset = LIMIT_ORDERS_LEVELS_OFFSET + (bids ? uint256(1) << 25 : 0)
        + (uint256(level + LIMIT_ORDERS_LEVEL_INDEX_OFFSET) << 1);
    uint256 headSlot;
    unchecked {
        headSlot = uint256(keccak256(abi.encode(token0, token1))) + offset;
    }
    (bytes32 head, bytes32 queuedCohort) = ExposedStorageLib.sload(
        IExposedStorage(EKUBO_V3_LIMIT_ORDERS),
        bytes32(headSlot),
        bytes32(headSlot + 1)
    );
    remaining = uint256(head) & type(uint112).max;
    queued = uint256(queuedCohort);
}

/// The executor as its own locker. It stands in for the router, whose
/// Dispatcher moves an ERC20 input to Core before it delegatecalls
/// `handleCallback`.
contract EkuboV3LimitOrdersExecutorStandalone is
    EkuboV3LimitOrdersExecutor,
    ILocker
{
    constructor(address limitOrders_)
        EkuboV3LimitOrdersExecutor(limitOrders_)
    {}

    function locked_6416899205(
        uint256 /* id */
    )
        external
    {
        // msg.data: selector(4) | id(32) | amountIn(16) | receiver(20) |
        // tokenIn(20) | ...
        uint256 amount = uint128(bytes16(msg.data[36:52]));
        address tokenIn = address(bytes20(msg.data[72:92]));

        (TransferManager.TransferType transferType, address receiver) =
            this.getCallbackTransferData(msg.data, tokenIn, msg.sender);
        if (transferType == TransferManager.TransferType.Transfer) {
            SafeTransferLib.safeTransfer(tokenIn, receiver, amount);
        }
        handleCallback(msg.data);
    }

    // The native input the tests fund the executor with.
    receive() external payable {}
}

/// Acts on the book for the tests, as a maker and as the taker of an exact
/// output: it forwards a payload to the book inside its own lock, and settles
/// what the book reports from and to its own balances, which the tests deal
/// it.
contract LimitOrdersActor is ILocker {
    using FlashAccountantLib for ICore;

    /// Rests `size` of the side's sell token at `level` as the actor's order
    /// `salt`. Bids sell token1, asks token0.
    function place(
        address token0,
        address token1,
        bytes32 salt,
        bool bids,
        int24 level,
        uint112 size
    ) external {
        // SetParameters: isToken1 (bit 136) | level (int24, bits 135..112) |
        // size (uint112).
        uint256 params =
            (bids ? uint256(1) << 136 : 0) | (_bits(level) << 112) | size;
        _lock(abi.encode(token0, token1, salt, params));
    }

    /// Takes exactly `amount` of the side's sell token from `level`, at its
    /// price.
    function fill(
        address token0,
        address token1,
        bool bids,
        int24 level,
        uint128 amount
    ) external {
        // TakeParameters: amount (int128, bits 255..128, negative for an
        // exact output) | isToken1 (bit 48) | startLevel (int24, bits 47..24)
        // | limitLevel (int24).
        uint256 params = ((~uint256(amount) + 1) << 128)
            | (bids ? uint256(1) << 48 : 0) | (_bits(level) << 24)
            | _bits(level);
        _lock(abi.encode(token0, token1, params));
    }

    function locked_6416899205(
        uint256 /* id */
    )
        external
    {
        // msg.data: selector(4) | id(32) | token0(32) | token1(32) | payload
        (address token0, address token1) =
            abi.decode(msg.data[36:100], (address, address));
        PoolBalanceUpdate update = abi.decode(
            CORE.forward(EKUBO_V3_LIMIT_ORDERS, msg.data[36:]),
            (PoolBalanceUpdate)
        );
        _settle(token0, update.delta0());
        _settle(token1, update.delta1());
    }

    // The native token Core pays the actor.
    receive() external payable {}

    function _lock(bytes memory payload) private {
        LibCall.callContract(
            CORE_ADDRESS,
            abi.encodePacked(IFlashAccountant.lock.selector, payload)
        );
    }

    /// Pays Core what the actor owes of `token`, or withdraws what it is
    /// owed.
    function _settle(address token, int128 delta) private {
        uint128 amount = SafeCastLib.toUint128(SignedMath.abs(delta));
        if (delta > 0) {
            if (token == NATIVE_TOKEN_ADDRESS) {
                SafeTransferLib.safeTransferETH(CORE_ADDRESS, amount);
            } else {
                CORE.pay(token, amount);
            }
        } else if (delta < 0) {
            CORE.withdraw(token, address(this), amount);
        }
    }

    /// The 24 bits of a level, as the book's parameters hold it.
    function _bits(int24 level) private pure returns (uint256) {
        return uint24(bytes3(abi.encodePacked(level)));
    }
}

/// Stands in for TychoRouter around one `executor.swap`: in one external
/// call, it does what the router has done by the time the executor runs, then
/// measures the swap. With `isolate` on, as `testGasOfTakes` pins it, forge
/// runs each call from a test contract as its own transaction, so the meter's
/// call starts with cold accounts and storage.
contract TakeMeter {
    /// Gas of `executor.swap(amountIn, data, receiver)` and what it pays the
    /// receiver, after the steps a routed swap takes before it, in the same
    /// transaction:
    /// - the input reaches the router (here a transfer from the meter; in a
    ///   route the user's `transferFrom`, the previous hop's payout or the
    ///   call's value);
    /// - the Dispatcher calls the executor (`getTransferData`), which warms
    ///   it, and reads the receiver's balance of the output token.
    /// The swap includes the callback's transfer of the input to Core, as the
    /// Dispatcher makes it for a callback-based protocol.
    function measure(
        EkuboV3LimitOrdersExecutorStandalone executor,
        uint256 amountIn,
        bytes calldata data,
        address receiver
    ) external returns (uint256 gasUsed, uint256 amountOut) {
        (,, address tokenIn, address tokenOut,) = executor.getTransferData(data);
        if (tokenIn == ETH_ADDR) {
            SafeTransferLib.safeTransferETH(address(executor), amountIn);
        } else {
            SafeTransferLib.safeTransfer(tokenIn, address(executor), amountIn);
        }
        uint256 held = _balance(tokenOut, receiver);
        uint256 before = gasleft();
        executor.swap(amountIn, data, receiver);
        gasUsed = before - gasleft();
        amountOut = _balance(tokenOut, receiver) - held;
    }

    function _balance(address token, address owner)
        private
        view
        returns (uint256)
    {
        return
            token == ETH_ADDR ? owner.balance : IERC20(token).balanceOf(owner);
    }

    // The native input the test deals the meter.
    receive() external payable {}
}

/// The ETH/USDC book of the fork block and the levels the tests add to it.
abstract contract EthUsdcBook is Constants, TestUtils {
    // The levels of each side from the best price on. The asks start at the
    // mainnet order's level.
    int24[3] internal _askLevels =
        [int24(-204355), int24(-204354), int24(-204300)];
    int24[3] internal _bidLevels =
        [int24(-204400), int24(-204401), int24(-204544)];

    LimitOrdersActor internal _actor;

    /// Deploys the actor, which the tests place orders with, on the selected
    /// fork.
    function _deployActor() internal {
        _actor = new LimitOrdersActor();
        deal(address(_actor), 1 ether);
        deal(USDC_ADDR, address(_actor), 1_000e6);
    }

    /// Adds two levels to the mainnet ask, so that the asks are, in wei:
    /// -204355: 1.5e15; -204354: 2e15 left of a cohort takers filled part of
    /// and 5e14 queued behind it; -204300: 1e15.
    function _buildAsks() internal {
        _place("ask head", false, _askLevels[1], 2e15 + 1e12);
        _actor.fill(NATIVE_TOKEN_ADDRESS, USDC_ADDR, false, _askLevels[1], 1e12);
        _place("ask queued", false, _askLevels[1], 5e14);
        _place("ask far", false, _askLevels[2], 1e15);
        _assertLevels(false, [uint256(1.5e15), 0, 2e15, 5e14, 1e15, 0]);
    }

    /// Places bids so that they are, in USDC units: -204400: 3e6; -204401:
    /// 2e6 left of a cohort takers filled part of and 1e6 queued behind it;
    /// -204544: 7e6.
    function _buildBids() internal {
        _place("bid best", true, _bidLevels[0], 3e6);
        _place("bid head", true, _bidLevels[1], 2e6 + 1e3);
        _actor.fill(NATIVE_TOKEN_ADDRESS, USDC_ADDR, true, _bidLevels[1], 1e3);
        _place("bid queued", true, _bidLevels[1], 1e6);
        _place("bid far", true, _bidLevels[2], 7e6);
        _assertLevels(true, [uint256(3e6), 0, 2e6, 1e6, 7e6, 0]);
    }

    function _place(bytes32 salt, bool bids, int24 level, uint112 size)
        internal
    {
        _actor.place(NATIVE_TOKEN_ADDRESS, USDC_ADDR, salt, bids, level, size);
    }

    /// Checks the three levels of a side against `sizes`: for each level,
    /// from the best price on, what is left of its head and what is queued.
    function _assertLevels(bool bids, uint256[6] memory sizes) internal view {
        int24[3] memory levels = bids ? _bidLevels : _askLevels;
        for (uint256 i = 0; i < levels.length; i++) {
            (uint256 remaining, uint256 queued) = limitOrdersLevel(
                NATIVE_TOKEN_ADDRESS, USDC_ADDR, bids, levels[i]
            );
            assertEq(remaining, sizes[2 * i], "remaining");
            assertEq(queued, sizes[2 * i + 1], "queued");
        }
    }

    /// How many of the three levels of a side have nothing left, and how
    /// many have a queued cohort.
    function _levelCounts(bool bids)
        internal
        view
        returns (uint256 exhausted, uint256 withQueue)
    {
        int24[3] memory levels = bids ? _bidLevels : _askLevels;
        for (uint256 i = 0; i < levels.length; i++) {
            (uint256 remaining, uint256 queued) = limitOrdersLevel(
                NATIVE_TOKEN_ADDRESS, USDC_ADDR, bids, levels[i]
            );
            if (remaining == 0) exhausted++;
            if (queued != 0) withQueue++;
        }
    }
}

/// A take of a side of the ETH/USDC book and what it leaves: the output, and
/// the sizes `EthUsdcBook._assertLevels` checks.
struct TakeCase {
    uint256 amountIn;
    uint256 amountOut;
    uint256[6] sizes;
}

/// A take `testGasOfTakes` measures: its input, what it pays out, the levels
/// it exhausts and the queued cohorts it promotes.
struct GasCase {
    string name;
    uint256 amountIn;
    uint256 amountOut;
    uint256 exhausted;
    uint256 promoted;
}

/// The figures of `LIMIT_ORDERS_GAS_FILE`.
struct GasModel {
    uint256 base;
    uint256 exhaustedLevel;
    uint256 promotedCohort;
}

contract EkuboV3LimitOrdersExecutorTest is EthUsdcBook {
    EkuboV3LimitOrdersExecutorStandalone executor;
    TakeMeter meter;

    // Rust-encoded takes of the band of the mainnet order: USDC for ETH over
    // the asks, and ETH for USDC over the bids.
    bytes asksData;
    bytes bidsData;

    function setUp() public {
        vm.createSelectFork(vm.rpcUrl("mainnet"), LIMIT_ORDERS_FORK_BLOCK);
        executor =
            new EkuboV3LimitOrdersExecutorStandalone(EKUBO_V3_LIMIT_ORDERS);
        meter = new TakeMeter();
        _deployActor();
        asksData =
            loadCallDataFromFile("test_encode_ekubo_v3_limit_orders_take_asks");
        bidsData =
            loadCallDataFromFile("test_encode_ekubo_v3_limit_orders_take_bids");
    }

    function testConstructorConfig() public view {
        assertEq(executor.limitOrders(), EKUBO_V3_LIMIT_ORDERS);
    }

    function testConstructorRevertsOnZeroAddress() public {
        vm.expectRevert(
            EkuboV3LimitOrdersExecutor__ZeroLimitOrdersAddress.selector
        );
        new EkuboV3LimitOrdersExecutorStandalone(address(0));
    }

    function testRustEncodedTakesFollowTheSwapDataLayout() public view {
        assertEq(
            asksData,
            abi.encodePacked(
                USDC_ADDR, ETH_ADDR, BAND_MIN_LEVEL, BAND_MAX_LEVEL
            )
        );
        assertEq(
            bidsData,
            abi.encodePacked(
                ETH_ADDR, USDC_ADDR, BAND_MAX_LEVEL, BAND_MIN_LEVEL
            )
        );
    }

    function testGetTransferData() public view {
        (
            TransferManager.TransferType transferType,
            address receiver,
            address tokenIn,
            address tokenOut,
            bool outputToRouter
        ) = executor.getTransferData(asksData);
        assertEq(uint8(transferType), uint8(TransferManager.TransferType.None));
        assertEq(receiver, address(0));
        assertEq(tokenIn, USDC_ADDR);
        assertEq(tokenOut, ETH_ADDR);
        assertFalse(outputToRouter);
    }

    function testGetTransferDataRejectsShortData() public {
        vm.expectRevert(EkuboV3LimitOrdersExecutor__InvalidDataLength.selector);
        executor.getTransferData(
            abi.encodePacked(USDC_ADDR, ETH_ADDR, BAND_MIN_LEVEL, int16(0))
        );
    }

    function testSwapRejectsLongData() public {
        vm.expectRevert(EkuboV3LimitOrdersExecutor__InvalidDataLength.selector);
        executor.swap(1, abi.encodePacked(asksData, uint8(0)), BOB);
    }

    function testFundsExpectedAddress() public view {
        assertEq(executor.fundsExpectedAddress(asksData), address(this));
    }

    function testGetCallbackTransferData() public view {
        (TransferManager.TransferType transferType, address receiver) =
            executor.getCallbackTransferData("", USDC_ADDR, address(0));
        assertEq(
            uint8(transferType), uint8(TransferManager.TransferType.Transfer)
        );
        assertEq(receiver, CORE_ADDRESS);

        (transferType, receiver) =
            executor.getCallbackTransferData("", ETH_ADDR, address(0));
        assertEq(
            uint8(transferType),
            uint8(TransferManager.TransferType.TransferNativeInExecutor)
        );
        assertEq(receiver, CORE_ADDRESS);
    }

    function testCallbackRejectsOtherCallers() public {
        bytes memory raw =
            abi.encodeWithSelector(ILocker.locked_6416899205.selector, 0);
        vm.expectRevert(EkuboV3LimitOrdersExecutor__CoreOnly.selector);
        executor.handleCallback(raw);
        vm.expectRevert(EkuboV3LimitOrdersExecutor__CoreOnly.selector);
        executor.verifyCallback(raw);
    }

    function testCallbackRejectsOtherSelectors() public {
        vm.prank(CORE_ADDRESS);
        vm.expectRevert(EkuboV3LimitOrdersExecutor__UnknownCallback.selector);
        executor.handleCallback(
            abi.encodeWithSelector(IFlashAccountant.lock.selector, 0)
        );
    }

    /// The first fill of the order on mainnet, in the next block: 1.538098
    /// USDC bought 1153465089675384 wei and left 346534910324616 wei of the
    /// order's 1.5e15.
    function testTakeOfTheMainnetOrder() public {
        assertEq(_take(1_538_098, asksData), 1_153_465_089_675_384);
        (uint256 remaining, uint256 queued) = limitOrdersLevel(
            NATIVE_TOKEN_ADDRESS, USDC_ADDR, false, _askLevels[0]
        );
        assertEq(remaining, 346_534_910_324_616);
        assertEq(queued, 0);
    }

    /// 2000188 units is the most the mainnet book takes: it buys the whole
    /// order, and the book keeps what is left of it, less than the price of
    /// one more wei.
    function testTakeOfTheWholeMainnetOrder() public {
        assertEq(_take(2_000_188, asksData), 1.5e15);
        (uint256 remaining,) = limitOrdersLevel(
            NATIVE_TOKEN_ADDRESS, USDC_ADDR, false, _askLevels[0]
        );
        assertEq(remaining, 0);
    }

    /// One unit more than the book takes: the book charges only what it
    /// used, so the payment of the whole input leaves Core a debt and the
    /// lock reverts.
    function testTakeOfMoreThanTheBookHoldsReverts() public {
        deal(USDC_ADDR, address(executor), 2_000_189);
        vm.expectPartialRevert(IFlashAccountant.DebtsNotZeroed.selector);
        executor.swap(2_000_189, asksData, BOB);
    }

    /// The mainnet book has no bids at the fork block.
    function testTakeOfAnEmptySideReverts() public {
        deal(address(executor), 1e15);
        vm.expectRevert(EkuboV3LimitOrdersExecutor__NoOutput.selector);
        executor.swap(1e15, bidsData, BOB);
    }

    /// Takes of the asks with USDC, from one unit to the most the three
    /// levels take. `EkuboV3LimitOrdersState`'s tests in tycho-simulation
    /// quote the same book to the same amounts.
    function testTakesOfTheAsks() public {
        _buildAsks();
        TakeCase[] memory cases = new TakeCase[](7);
        // One unit buys part of the first level.
        cases[0] = TakeCase(
            1,
            749_929_516,
            [uint256(1_499_999_250_070_484), 0, 2e15, 5e14, 1e15, 0]
        );
        cases[1] = TakeCase(
            1_538_098,
            1_153_465_089_675_384,
            [uint256(346_534_910_324_616), 0, 2e15, 5e14, 1e15, 0]
        );
        // One unit past the first level buys at the second.
        cases[2] = TakeCase(
            2_000_189,
            1_500_000_749_854_527,
            [uint256(0), 0, 1_999_999_250_145_473, 5e14, 1e15, 0]
        );
        cases[3] = TakeCase(
            3_000_000,
            2_249_713_554_817_968,
            [uint256(0), 0, 1_250_286_445_182_032, 5e14, 1e15, 0]
        );
        // Through the head of the second level into its queued cohort, which
        // becomes the head.
        cases[4] = TakeCase(
            5_334_000,
            3_999_874_021_930_922,
            [uint256(0), 0, 125_978_069_078, 0, 1e15, 0]
        );
        cases[5] = TakeCase(
            6_000_000,
            4_496_587_565_079_161,
            [uint256(0), 0, 0, 0, 503_412_434_920_839, 0]
        );
        // The most the asks take.
        cases[6] = TakeCase(6_674_982, 5e15, [uint256(0), 0, 0, 0, 0, 0]);
        _assertTakes(false, asksData, cases);

        deal(USDC_ADDR, address(executor), 6_674_983);
        vm.expectPartialRevert(IFlashAccountant.DebtsNotZeroed.selector);
        executor.swap(6_674_983, asksData, BOB);
    }

    /// The quoted input buys one USDC unit at the best bid, but none if
    /// another taker gets there first. A split's other legs could still meet
    /// the route minimum, so this leg must revert on its own.
    function testStaleBidCannotConsumeInputForZeroOutput() public {
        _buildBids();
        uint256 input = 753_311_803;
        uint256 snapshot = vm.snapshotState();
        assertEq(_take(input, bidsData), 1);
        vm.revertToState(snapshot);

        assertEq(_take(2_259_935_406_607_252, bidsData), 3e6);
        deal(address(executor), input);
        vm.expectRevert(EkuboV3LimitOrdersExecutor__NoOutput.selector);
        executor.swap(input, bidsData, BOB);
        assertEq(address(executor).balance, input);
        _assertLevels(true, [uint256(0), 0, 2e6, 1e6, 7e6, 0]);
    }

    /// Takes of the bids with ETH, from the cost of one USDC unit to the
    /// most the three levels take.
    function testTakesOfTheBids() public {
        _buildBids();
        // One wei below the first accepted input.
        deal(address(executor), 753_311_802);
        vm.expectRevert(EkuboV3LimitOrdersExecutor__NoOutput.selector);
        executor.swap(753_311_802, bidsData, BOB);
        TakeCase[] memory cases = new TakeCase[](6);
        cases[0] =
            TakeCase(753_311_803, 1, [uint256(2_999_999), 0, 2e6, 1e6, 7e6, 0]);
        cases[1] = TakeCase(
            1e15, 1_327_471, [uint256(1_672_529), 0, 2e6, 1e6, 7e6, 0]
        );
        cases[2] =
            TakeCase(3e15, 3_982_316, [uint256(0), 0, 1_017_684, 1e6, 7e6, 0]);
        // Through the head of the second level into its queued cohort.
        cases[3] =
            TakeCase(4.5e15, 5_973_324, [uint256(0), 0, 26_676, 0, 7e6, 0]);
        cases[4] =
            TakeCase(9e15, 11_861_921, [uint256(0), 0, 0, 0, 1_138_079, 0]);
        // The most the bids take.
        cases[5] =
            TakeCase(9_869_763_346_062_909, 13e6, [uint256(0), 0, 0, 0, 0, 0]);
        _assertTakes(true, bidsData, cases);

        deal(address(executor), 9_869_763_346_062_910);
        vm.expectPartialRevert(IFlashAccountant.DebtsNotZeroed.selector);
        executor.swap(9_869_763_346_062_910, bidsData, BOB);
    }

    /// A book between two ERC20s, WBTC (token0) and USDC, in the band of
    /// levels 512 to 767: an ask of 0.01 WBTC at level 669 and a bid of 1,000
    /// USDC at level 668.
    function testTakesBetweenErc20s() public {
        deal(WBTC_ADDR, address(_actor), 1e6);
        _actor.place(WBTC_ADDR, USDC_ADDR, "ask", false, 669, 1e6);
        _actor.place(WBTC_ADDR, USDC_ADDR, "bid", true, 668, 1_000e6);

        // 0.5 USDC over the asks.
        assertEq(
            _take(
                500_000,
                abi.encodePacked(USDC_ADDR, WBTC_ADDR, int24(512), int24(767))
            ),
            467_644
        );
        (uint256 remaining,) =
            limitOrdersLevel(WBTC_ADDR, USDC_ADDR, false, 669);
        assertEq(remaining, 532_356);

        // 0.005 WBTC over the bids.
        assertEq(
            _take(
                500_000,
                abi.encodePacked(WBTC_ADDR, USDC_ADDR, int24(767), int24(512))
            ),
            534_540
        );
        (remaining,) = limitOrdersLevel(WBTC_ADDR, USDC_ADDR, true, 668);
        assertEq(remaining, 999_465_460);
    }

    /// Measures the gas `EkuboV3LimitOrdersState` charges, on both sides of
    /// the three-level books: a take of part of the best level, takes that
    /// exhaust one, two and all three levels, and takes into the cohort
    /// queued behind a head cohort, which they promote. Each take is measured
    /// as it runs inside a route (`TakeMeter`) and checked against what the
    /// state charges for it. The three figures are the dearest take of part
    /// of a level, and what the same take costs more once it exhausts a level
    /// and moves to the next, or promotes a queued cohort.
    /// forge-config: default.isolate = true
    function testGasOfTakes() public {
        string memory gasJson = vm.readFile(LIMIT_ORDERS_GAS_FILE);
        GasModel memory model = GasModel(
            vm.parseJsonUint(gasJson, ".base_gas"),
            vm.parseJsonUint(gasJson, ".exhausted_level_gas"),
            vm.parseJsonUint(gasJson, ".promoted_cohort_gas")
        );
        _buildAsks();
        _buildBids();
        // The receiver already holds both tokens, as most swappers do.
        deal(BOB, 1);
        deal(USDC_ADDR, BOB, 1);

        GasCase[] memory cases = new GasCase[](5);
        cases[0] = GasCase(
            "part of the first ask", 1_538_098, 1_153_465_089_675_384, 0, 0
        );
        cases[1] = GasCase(
            "into the second ask", 3_000_000, 2_249_713_554_817_968, 1, 0
        );
        cases[2] = GasCase(
            "into the second ask's queue",
            5_334_000,
            3_999_874_021_930_922,
            1,
            1
        );
        cases[3] = GasCase(
            "into the third ask", 6_000_000, 4_496_587_565_079_161, 2, 1
        );
        cases[4] = GasCase("every ask", 6_674_982, 5e15, 3, 1);
        uint256[] memory asks = _gasOfTakes(false, cases, model);

        cases[0] = GasCase("part of the first bid", 1e15, 1_327_471, 0, 0);
        cases[1] = GasCase("into the second bid", 3e15, 3_982_316, 1, 0);
        cases[2] =
            GasCase("into the second bid's queue", 4.5e15, 5_973_324, 1, 1);
        cases[3] = GasCase("into the third bid", 9e15, 11_861_921, 2, 1);
        cases[4] = GasCase("every bid", 9_869_763_346_062_909, 13e6, 3, 1);
        uint256[] memory bids = _gasOfTakes(true, cases, model);

        // Take the first level of each side, so that the level with a queued
        // cohort is the best one.
        _take(2_000_188, asksData);
        _take(2_259_935_406_607_252, bidsData);
        cases = new GasCase[](2);
        cases[0] = GasCase(
            "part of the ask with a queue", 1_000_000, 749_854_527_469_132, 0, 0
        );
        cases[1] = GasCase(
            "into the best ask's queue", 3_000_000, 2_249_563_582_407_396, 0, 1
        );
        uint256[] memory queuedAsk = _gasOfTakes(false, cases, model);
        cases[0] =
            GasCase("part of the bid with a queue", 1e15, 1_327_338, 0, 0);
        cases[1] = GasCase("into the best bid's queue", 2e15, 2_654_677, 0, 1);
        uint256[] memory queuedBid = _gasOfTakes(true, cases, model);

        uint256 base = Math.max(
            Math.max(asks[0], bids[0]), Math.max(queuedAsk[0], queuedBid[0])
        );
        uint256 level = Math.max(asks[1] - asks[0], bids[1] - bids[0]);
        uint256 promotion =
            Math.max(queuedAsk[1] - queuedAsk[0], queuedBid[1] - queuedBid[0]);
        emit log_named_uint("dearest take of part of a level", base);
        emit log_named_uint("most an exhausted level adds", level);
        emit log_named_uint("most a promoted cohort adds", promotion);
        assertLe(base, model.base);
        assertGe(base + LIMIT_ORDERS_GAS_SLACK, model.base);
        assertLe(level, model.exhaustedLevel);
        assertGe(level + LIMIT_ORDERS_GAS_SLACK, model.exhaustedLevel);
        assertLe(promotion, model.promotedCohort);
        assertGe(promotion + LIMIT_ORDERS_GAS_SLACK, model.promotedCohort);
    }

    /// Measures `cases` from the same book, and checks that each pays out
    /// and changes the book as it says and costs no more than `model` charges
    /// for it.
    function _gasOfTakes(
        bool bids,
        GasCase[] memory cases,
        GasModel memory model
    ) internal returns (uint256[] memory measured) {
        measured = new uint256[](cases.length);
        (uint256 exhaustedBefore, uint256 queuedBefore) = _levelCounts(bids);
        for (uint256 i = 0; i < cases.length; i++) {
            GasCase memory take = cases[i];
            uint256 snapshot = vm.snapshotState();
            if (bids) {
                deal(address(meter), take.amountIn);
            } else {
                deal(USDC_ADDR, address(meter), take.amountIn);
            }
            uint256 amountOut;
            (measured[i], amountOut) = meter.measure(
                executor, take.amountIn, bids ? bidsData : asksData, BOB
            );
            (uint256 exhausted, uint256 queued) = _levelCounts(bids);
            vm.revertToState(snapshot);

            emit log_named_uint(take.name, measured[i]);
            assertEq(amountOut, take.amountOut, take.name);
            assertEq(exhausted - exhaustedBefore, take.exhausted, take.name);
            assertEq(queuedBefore - queued, take.promoted, take.name);
            assertLe(
                measured[i],
                model.base + take.exhausted * model.exhaustedLevel
                    + take.promoted * model.promotedCohort,
                take.name
            );
        }
    }

    /// Runs each case from the same book and checks what it pays out and
    /// leaves at the three levels of the side.
    function _assertTakes(bool bids, bytes memory data, TakeCase[] memory cases)
        internal
    {
        for (uint256 i = 0; i < cases.length; i++) {
            uint256 snapshot = vm.snapshotState();
            assertEq(
                _take(cases[i].amountIn, data), cases[i].amountOut, "amount out"
            );
            _assertLevels(bids, cases[i].sizes);
            vm.revertToState(snapshot);
        }
    }

    /// Funds the executor with `amountIn` of the take's input, as the router
    /// holds it when the executor runs, swaps it to BOB and returns what BOB
    /// received. Core takes the whole input and pays the output.
    function _take(uint256 amountIn, bytes memory data)
        internal
        returns (uint256 amountOut)
    {
        (,, address tokenIn, address tokenOut,) = executor.getTransferData(data);
        if (tokenIn == ETH_ADDR) {
            deal(address(executor), amountIn);
        } else {
            deal(tokenIn, address(executor), amountIn);
        }
        uint256 coreInBefore = _balance(tokenIn, CORE_ADDRESS);
        uint256 coreOutBefore = _balance(tokenOut, CORE_ADDRESS);
        uint256 bobBefore = _balance(tokenOut, BOB);

        executor.swap(amountIn, data, BOB);

        amountOut = _balance(tokenOut, BOB) - bobBefore;
        assertEq(_balance(tokenIn, CORE_ADDRESS) - coreInBefore, amountIn);
        assertEq(coreOutBefore - _balance(tokenOut, CORE_ADDRESS), amountOut);
        assertEq(_balance(tokenIn, address(executor)), 0);
    }

    function _balance(address token, address owner)
        internal
        view
        returns (uint256)
    {
        return
            token == ETH_ADDR ? owner.balance : IERC20(token).balanceOf(owner);
    }
}

contract EkuboV3LimitOrdersRouterTest is
    TychoRouterTestSetup,
    EkuboV3LimitOrdersDeployment,
    EkuboV3Deployment,
    DollarStoreDeployment,
    EthUsdcBook
{
    // What the oracle pool pays for the 0.8 USDC of the split at the fork
    // block.
    uint256 constant SPLIT_POOL_AMOUNT_OUT = 520_074_588_582_966;

    function getForkBlock() public pure override returns (uint256) {
        return LIMIT_ORDERS_FORK_BLOCK;
    }

    /// The first fill of the order on mainnet, routed: 1.538098 USDC buys
    /// 1153465089675384 wei, which is also the route's minimum.
    function testSingleSwapUsdcToEth() public {
        uint256 ethBefore = BOB.balance;
        _swapUsdc(
            1_538_098,
            "test_single_encoding_strategy_ekubo_v3_limit_orders_usdc_eth"
        );

        assertEq(BOB.balance - ethBefore, 1_153_465_089_675_384);
        _assertBestAsk(346_534_910_324_616);
        assertEq(IERC20(USDC_ADDR).balanceOf(BOB), 0);
        assertEq(IERC20(USDC_ADDR).balanceOf(tychoRouterAddr), 0);
        assertEq(tychoRouterAddr.balance, 0);
    }

    /// The native token in: 0.001 ETH, sent as the call's value, buys
    /// 1.327471 USDC from a bid of 3 USDC at level -204400.
    function testSingleSwapEthToUsdc() public {
        _deployActor();
        _place("bid", true, _bidLevels[0], 3e6);
        uint256 amountIn = 1e15;
        deal(BOB, amountIn);
        uint256 usdcBefore = IERC20(USDC_ADDR).balanceOf(BOB);

        vm.prank(BOB);
        (bool success,) = tychoRouterAddr.call{value: amountIn}(
            loadCallDataFromFile(
                "test_single_encoding_strategy_ekubo_v3_limit_orders_eth_usdc"
            )
        );

        assertTrue(success, "Call Failed");
        assertEq(IERC20(USDC_ADDR).balanceOf(BOB) - usdcBefore, 1_327_471);
        (uint256 remaining,) = limitOrdersLevel(
            NATIVE_TOKEN_ADDRESS, USDC_ADDR, true, _bidLevels[0]
        );
        assertEq(remaining, 1_672_529);
        assertEq(BOB.balance, 0);
        assertEq(tychoRouterAddr.balance, 0);
        assertEq(IERC20(USDC_ADDR).balanceOf(tychoRouterAddr), 0);
    }

    /// USDS -> USDC on the DollarStore hub, then USDC -> ETH on the book: the
    /// take is funded only by the 1.5 USDC the first hop pays the router.
    function testSequentialSwapUsdsToUsdcToEth() public {
        uint256 amountIn = 1.5e18;
        deal(USDS_ADDR, BOB, amountIn);
        uint256 ethBefore = BOB.balance;

        vm.startPrank(BOB);
        IERC20(USDS_ADDR).approve(tychoRouterAddr, amountIn);
        (bool success,) = tychoRouterAddr.call(
            loadCallDataFromFile(
                "test_sequential_encoding_strategy_ekubo_v3_limit_orders_usds_usdc_eth"
            )
        );
        vm.stopPrank();

        assertTrue(success, "Call Failed");
        assertEq(BOB.balance - ethBefore, 1_124_894_274_950_670);
        _assertBestAsk(375_105_725_049_330);
        assertEq(IERC20(USDS_ADDR).balanceOf(BOB), 0);
        assertEq(IERC20(USDS_ADDR).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(USDC_ADDR).balanceOf(tychoRouterAddr), 0);
        assertEq(tychoRouterAddr.balance, 0);
    }

    /// The client takes 1% of the output into the router's vault, so Core
    /// pays the router rather than Bob. Bob's minimum output is exactly what
    /// is left, so the slippage check binds.
    function testSingleSwapUsdcToEthWithClientFee() public {
        uint256 ethBefore = BOB.balance;
        _swapUsdc(
            1_538_098,
            "test_single_encoding_strategy_ekubo_v3_limit_orders_usdc_eth_with_client_fee"
        );

        assertEq(BOB.balance - ethBefore, 1_141_930_438_778_631);
        assertEq(
            tychoRouter.balanceOf(
                clientFeeReceiver, uint256(uint160(ETH_ADDR))
            ),
            11_534_650_896_753
        );
        assertEq(tychoRouterAddr.balance, 11_534_650_896_753);
        _assertBestAsk(346_534_910_324_616);
        assertEq(IERC20(USDC_ADDR).balanceOf(tychoRouterAddr), 0);
    }

    /// The same trade asking for one wei more than it delivers after the
    /// client fee.
    function testSingleSwapUsdcToEthRefusesOneWeiMore() public {
        uint256 amountIn = 1_538_098;
        deal(USDC_ADDR, BOB, amountIn);
        vm.startPrank(BOB);
        IERC20(USDC_ADDR).approve(tychoRouterAddr, amountIn);
        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__NegativeSlippage.selector,
                1_141_930_438_778_631,
                1_141_930_438_778_632
            )
        );
        (bool success,) = tychoRouterAddr.call(
            loadCallDataFromFile(
                "test_single_encoding_strategy_ekubo_v3_limit_orders_usdc_eth_min_out_one_above"
            )
        );
        vm.stopPrank();
        // With an expected revert, the low-level call reports success once the
        // revert matched.
        assertTrue(success, "Call did not revert as expected");
    }

    /// 2 USDC -> ETH, 60% through the book and the rest through the Ekubo V3
    /// ETH/USDC oracle pool, each in its own lock of Core: the take is funded
    /// with 1.2 USDC, which buys 899915419960536 wei.
    function testSplitSwapUsdcToEthWithEkuboV3Pool() public {
        uint256 ethBefore = BOB.balance;
        uint256 coreUsdc = IERC20(USDC_ADDR).balanceOf(CORE_ADDRESS);
        _swapUsdc(
            2_000_000,
            "test_split_encoding_strategy_ekubo_v3_limit_orders_ekubo_v3_usdc_eth"
        );

        _assertBestAsk(1.5e15 - 899_915_419_960_536);
        assertEq(
            BOB.balance - ethBefore, 899_915_419_960_536 + SPLIT_POOL_AMOUNT_OUT
        );
        assertEq(
            IERC20(USDC_ADDR).balanceOf(CORE_ADDRESS) - coreUsdc, 2_000_000
        );
        assertEq(IERC20(USDC_ADDR).balanceOf(BOB), 0);
        assertEq(IERC20(USDC_ADDR).balanceOf(tychoRouterAddr), 0);
        assertEq(tychoRouterAddr.balance, 0);
    }

    /// Bob swaps `amountIn` USDC through the router with the Rust-encoded
    /// route `route`.
    function _swapUsdc(uint256 amountIn, string memory route) internal {
        deal(USDC_ADDR, BOB, amountIn);
        vm.startPrank(BOB);
        IERC20(USDC_ADDR).approve(tychoRouterAddr, amountIn);
        (bool success,) = tychoRouterAddr.call(loadCallDataFromFile(route));
        vm.stopPrank();
        assertTrue(success, "Call Failed");
    }

    /// What is left of the mainnet order, the only ask.
    function _assertBestAsk(uint256 expected) internal view {
        (uint256 remaining,) = limitOrdersLevel(
            NATIVE_TOKEN_ADDRESS, USDC_ADDR, false, _askLevels[0]
        );
        assertEq(remaining, expected);
    }
}
