pragma solidity ^0.8.33;

import {Test} from "forge-std/Test.sol";
import {Vm} from "forge-std/Vm.sol";
import {
    ERC20,
    IZeroSeedLaunch,
    ZeroSeedLaunch,
    ZeroSeedLaunchPeriphery,
    ICore,
    PoolBalanceUpdate,
    PoolKey,
    LaunchSwapper,
    createSwapParameters,
    SqrtRatio
} from "../../lib/ekubo-v3/test/extensions/ZeroSeedLaunch.t.sol";
import {Core} from "@ekubo-v3/Core.sol";
import {ILocker} from "@ekubo-v3/interfaces/IFlashAccountant.sol";
import {PoolBalanceUpdate} from "@ekubo-v3/types/poolBalanceUpdate.sol";
import {SwapParameters} from "@ekubo-v3/types/swapParameters.sol";
import {SafeTransferLib} from "@solady/utils/SafeTransferLib.sol";
import {
    EkuboV3Executor,
    CORE_ADDRESS,
    ZERO_SEED_LAUNCH_ADDRESS
} from "@src/executors/ekubo_v3/EkuboV3Executor.sol";
import {
    EkuboV3RobinhoodExecutor
} from "@src/executors/ekubo_v3/EkuboV3RobinhoodExecutor.sol";
import {ETH_ADDRESS} from "../../lib/NativeETH.sol";
import {CoreLib} from "@ekubo-v3/libraries/CoreLib.sol";
import {PoolId} from "@ekubo-v3/types/poolId.sol";
import {PoolState} from "@ekubo-v3/types/poolState.sol";
import {TychoRouterTestSetup} from "../TychoRouterTestSetup.sol";

// The zero-seed launch periphery, deployed next to the extension at the same
// address on every chain with Core.
address constant ZERO_SEED_LAUNCH_PERIPHERY_ADDRESS =
    0x52378E3Cf26554bc83bBA4fa9ADe6d70Cfa23921;
address constant LAUNCH_SIGNED_EXCLUSIVE_SWAP =
    0x550CFe1292d0D9c0d28f232b3F42Edb4439B1D09;

/// Settles the executor's lock the way the router does: in the callback it
/// pays the ERC-20 input to Core, then runs the executor's hops.
abstract contract LaunchLocker is EkuboV3Executor, ILocker {
    function locked_6416899205(uint256) external {
        address tokenIn = address(bytes20(msg.data[72:92]));
        if (tokenIn != ETH_ADDRESS) {
            SafeTransferLib.safeTransfer(
                tokenIn, msg.sender, uint128(bytes16(msg.data[36:52]))
            );
        }
        bytes memory result = handleCallback(msg.data);
        assembly ("memory-safe") {
            return(add(result, 32), mload(result))
        }
    }

    receive() external payable {}
}

contract LaunchExecutorLocker is LaunchLocker {
    constructor() EkuboV3Executor(LAUNCH_SIGNED_EXCLUSIVE_SWAP) {}
}

contract LaunchRobinhoodExecutorLocker is
    EkuboV3RobinhoodExecutor,
    LaunchLocker
{
    constructor() EkuboV3RobinhoodExecutor(LAUNCH_SIGNED_EXCLUSIVE_SWAP) {}

    // Diamond-inheritance disambiguation only; super resolves to
    // EkuboV3RobinhoodExecutor, which defers launch hops to EkuboV3Executor.
    function _swapHop(
        PoolKey memory poolKey,
        SwapParameters swapParameters,
        bytes calldata swapData,
        uint256 offset
    )
        internal
        override(EkuboV3Executor, EkuboV3RobinhoodExecutor)
        returns (PoolBalanceUpdate, uint256)
    {
        return super._swapHop(poolKey, swapParameters, swapData, offset);
    }
}

/// Swaps on zero-seed launch pools through the Ekubo V3 executor's ordinary
/// 52-byte hop, which forwards them through Core to the extension.
///
/// Every launch uses the parameters of the frozen evm-contracts vectors
/// (`test/vectors/zero-seed-launch.json` at
/// 1d74ed414a5a91100440b128ef07fbe15acf37a5, the source the extension is
/// deployed from): 1e9 tokens from ask 1e-6 quote per token to 100x that,
/// 5% decaying to 0.3% over a one-day half-life, traded at the trading start.
/// The amounts below are those vectors, which tycho-simulation reproduces
/// (`ekubo_v3::pool::zero_seed_launch::tests`). A Tycho hop is exact input
/// only, so the exact-output step of each vector sequence is a forwarded Core
/// swap made by a plain locker; every exact-input step goes through the
/// executor.
abstract contract EkuboV3LaunchRoutes is Test {
    using CoreLib for ICore;

    struct Vector {
        bool tokenIs0;
        uint8 decimals;
        // Exact-input buy through the executor.
        uint128 quoteIn;
        uint128 bought;
        // The creator fee it books, in the launch token.
        uint128 buyFee;
        // Exact-output buy of `bought` (forwarded Core swap).
        uint128 paid;
        // Exact-input sell of `bought` through the executor.
        uint128 sold;
    }

    ICore constant CORE = ICore(CORE_ADDRESS);
    ZeroSeedLaunch constant LAUNCH = ZeroSeedLaunch(ZERO_SEED_LAUNCH_ADDRESS);
    ZeroSeedLaunchPeriphery constant PERIPHERY =
        ZeroSeedLaunchPeriphery(ZERO_SEED_LAUNCH_PERIPHERY_ADDRESS);

    uint64 constant FEE_5 = 922337203685477580;
    uint64 constant FEE_03 = 55340232221128654;
    uint64 constant FEE_MAX = type(uint64).max;
    uint64 constant DECAY_RATE = 68913100933;
    int32 constant WIDTH = 4605200;
    int32 constant ASK_18_18 = -13815500;
    int32 constant ASK_18_6 = -41446500;
    uint128 constant SUPPLY = 1_000_000_000e18;
    bytes32 constant NAME =
        0x095a65726f205365656400000000000000000000000000000000000000000000;
    bytes32 constant SYMBOL =
        0x045a45524f000000000000000000000000000000000000000000000000000000;
    bytes32 constant LAUNCH_SWAPPED = keccak256(
        "LaunchSwapped(bytes32,address,int128,int128,uint64,uint128,bool)"
    );

    /// A quote at the top of the address space makes the launch token token0;
    /// native ETH (address 0) or a quote at 0x10000 makes it token1.
    address constant QUOTE_HIGH = address(type(uint160).max);
    address constant QUOTE_LOW = address(0x10000);

    address creator = makeAddr("creator");
    LaunchLocker executor;
    LaunchSwapper swapper;

    function _newExecutor() internal virtual returns (LaunchLocker) {
        return new LaunchExecutorLocker();
    }

    function _setUpRoutes() internal {
        assertGt(address(CORE).code.length, 0, "Core");
        assertGt(address(LAUNCH).code.length, 0, "extension");
        assertEq(address(PERIPHERY.LAUNCH()), address(LAUNCH), "periphery");
        executor = _newExecutor();
        swapper = new LaunchSwapper(CORE);
        vm.deal(address(swapper), type(uint128).max);
    }

    function _vectors() internal pure returns (Vector[4] memory) {
        return [
            Vector(
                true,
                18,
                1e18,
                932986871256060603263574,
                49104572171371610653250,
                1001724835881546318,
                904056664383095550
            ),
            Vector(
                true,
                6,
                1e6,
                934484255350952965119991,
                49183381860576471803516,
                1001729,
                904058
            ),
            Vector(
                false,
                18,
                1e18,
                932986871256060603067126,
                49104572171371610642911,
                1001724835881546317,
                904056664383095550
            ),
            Vector(
                false,
                6,
                1e6,
                934483764936307894582149,
                49183356049279362827840,
                1001728,
                904058
            )
        ];
    }

    /// Creates a launch through the periphery with the vector parameters.
    /// tokenIs0 with 18 decimals and both 6-decimal orders use a plain ERC-20
    /// quote; the 18-decimal token1 order uses native ETH.
    function _create(bool tokenIs0, uint8 decimals_, uint64 initialFee)
        internal
        returns (IZeroSeedLaunch.Installation memory inst)
    {
        address quote = address(0);
        if (tokenIs0 || decimals_ != 18) {
            quote = tokenIs0 ? QUOTE_HIGH : QUOTE_LOW;
            deployCodeTo(
                "ZeroSeedLaunch.t.sol:DecimalsToken",
                abi.encode(address(this), decimals_),
                quote
            );
            ERC20(quote).approve(address(swapper), type(uint256).max);
        }
        int32 ask = decimals_ == 18 ? ASK_18_18 : ASK_18_6;
        IZeroSeedLaunch.LaunchParameters memory p =
            IZeroSeedLaunch.LaunchParameters({
                name: NAME,
                symbol: SYMBOL,
                supply: SUPPLY,
                quoteToken: quote,
                askTick: ask,
                upperTick: ask + WIDTH,
                tradingStart: uint64(vm.getBlockTimestamp()),
                decayRateX32: DECAY_RATE,
                initialFee: initialFee,
                finalFee: FEE_03,
                salt: bytes32(uint256(1))
            });
        vm.prank(creator);
        inst = PERIPHERY.create(p, "");
        assertEq(inst.poolKey.token0 == inst.token, tokenIs0, "token order");
        assertEq(inst.poolKey.config.extension(), address(LAUNCH), "extension");
        assertEq(inst.poolKey.config.fee(), 0, "Core fee");
        ERC20(inst.token).approve(address(swapper), type(uint256).max);
    }

    function _quoteToken(IZeroSeedLaunch.Installation memory inst)
        internal
        pure
        returns (address)
    {
        return inst.poolKey.token0 == inst.token
            ? inst.poolKey.token1
            : inst.poolKey.token0;
    }

    function _balance(address token) internal view returns (uint256) {
        return token == address(0)
            ? address(this).balance
            : ERC20(token).balanceOf(address(this));
    }

    function _hop(IZeroSeedLaunch.Installation memory inst, address input)
        internal
        pure
        returns (bytes memory)
    {
        address output = input == inst.poolKey.token0
            ? inst.poolKey.token1
            : inst.poolKey.token0;
        return abi.encodePacked(
            input == address(0) ? ETH_ADDRESS : input,
            output == address(0) ? ETH_ADDRESS : output,
            inst.poolKey.config
        );
    }

    function _fund(address input, uint256 amount) internal {
        if (input == address(0)) vm.deal(address(executor), amount);
        else SafeTransferLib.safeTransfer(input, address(executor), amount);
    }

    /// One exact-input hop through the executor; returns what this contract
    /// received.
    function _execute(
        IZeroSeedLaunch.Installation memory inst,
        address input,
        uint128 amount
    ) internal returns (uint256 received) {
        address output = input == inst.poolKey.token0
            ? inst.poolKey.token1
            : inst.poolKey.token0;
        _fund(input, amount);
        uint256 before = _balance(output);
        executor.swap(amount, _hop(inst, input), address(this));
        received = _balance(output) - before;
        assertEq(
            input == address(0)
                ? address(executor).balance
                : ERC20(input).balanceOf(address(executor)),
            0,
            "input fully spent"
        );
    }

    function _tokenFee(IZeroSeedLaunch.Installation memory inst)
        internal
        view
        returns (uint128 tokenFee, uint128 quoteFee)
    {
        (uint128 f0, uint128 f1) = LAUNCH.creatorFees(inst.poolKey);
        return inst.poolKey.token0 == inst.token ? (f0, f1) : (f1, f0);
    }

    function _checkVector(Vector memory v) internal {
        uint256 snapshot = vm.snapshotState();
        IZeroSeedLaunch.Installation memory inst =
            _create(v.tokenIs0, v.decimals, FEE_5);
        address quote = _quoteToken(inst);

        vm.recordLogs();
        assertEq(_execute(inst, quote, v.quoteIn), v.bought, "buy exact in");
        (uint128 tokenFee,) = _tokenFee(inst);
        assertEq(tokenFee, v.buyFee, "buy creator fee");
        _assertForwarded(inst, v.buyFee);

        PoolBalanceUpdate u = swapper.forwardSwap(
            inst.poolKey,
            createSwapParameters(
                SqrtRatio.wrap(0),
                -int128(v.bought),
                inst.poolKey.token1 == inst.token,
                0
            )
        );
        assertEq(
            inst.poolKey.token0 == inst.token ? u.delta1() : u.delta0(),
            int128(v.paid),
            "buy exact out"
        );

        assertEq(_execute(inst, inst.token, v.bought), v.sold, "sell exact in");
        assertTrue(vm.revertToState(snapshot));
    }

    /// The buy was forwarded to the extension by the executor, which charged
    /// the launch fee: Core recorded the executor as the locker.
    function _assertForwarded(
        IZeroSeedLaunch.Installation memory inst,
        uint128 fee
    ) internal {
        Vm.Log[] memory logs = vm.getRecordedLogs();
        uint256 found;
        for (uint256 i; i < logs.length; ++i) {
            if (
                logs[i].emitter == address(LAUNCH)
                    && logs[i].topics[0] == LAUNCH_SWAPPED
            ) {
                assertEq(
                    logs[i].topics[1],
                    PoolId.unwrap(inst.poolKey.toPoolId()),
                    "pool"
                );
                assertEq(
                    address(uint160(uint256(logs[i].topics[2]))),
                    address(executor),
                    "locker"
                );
                (,, uint64 rate, uint128 loggedFee,) = abi.decode(
                    logs[i].data, (int128, int128, uint64, uint128, bool)
                );
                assertEq(
                    rate,
                    LAUNCH.feeAt(
                        inst.poolKey.toPoolId(), vm.getBlockTimestamp()
                    )
                );
                assertEq(loggedFee, fee, "logged fee");
                ++found;
            }
        }
        assertEq(found, 1, "one LaunchSwapped event");
    }

    /// The maximum creator fee (2**64 - 1): one raw quote unit buys nothing,
    /// a whole unit buys `bought`, the exact-output buy of that amount costs
    /// 2**64 and selling everything returns nothing. From the frozen vectors'
    /// `max_rate` trades.
    function _checkMaxFee(bool tokenIs0, uint8 decimals_, uint128 bought)
        internal
    {
        uint256 snapshot = vm.snapshotState();
        IZeroSeedLaunch.Installation memory inst =
            _create(tokenIs0, decimals_, FEE_MAX);
        address quote = _quoteToken(inst);

        assertEq(_execute(inst, quote, 1), 0, "one raw unit");
        assertEq(
            _execute(inst, quote, uint128(10 ** decimals_)),
            bought,
            "one whole unit"
        );
        PoolBalanceUpdate u = swapper.forwardSwap(
            inst.poolKey,
            createSwapParameters(
                SqrtRatio.wrap(0),
                -int128(bought),
                inst.poolKey.token1 == inst.token,
                0
            )
        );
        assertEq(
            inst.poolKey.token0 == inst.token ? u.delta1() : u.delta0(),
            int128(1 << 64),
            "exact out at the maximum fee"
        );
        assertEq(_execute(inst, inst.token, 2 * bought), 0, "sell all");
        assertTrue(vm.revertToState(snapshot));
    }

    /// An input beyond the launch range fills only partly. The executor pays
    /// the whole input, which Core does not accept for a partial fill, so the
    /// swap reverts and leaves the pool and fee ledger untouched.
    function _checkPartialFillReverts(bool tokenIs0, uint8 decimals_) internal {
        uint256 snapshot = vm.snapshotState();
        IZeroSeedLaunch.Installation memory inst =
            _create(tokenIs0, decimals_, FEE_5);
        address quote = _quoteToken(inst);
        PoolId id = inst.poolKey.toPoolId();
        bytes32 stateBefore = PoolState.unwrap(CORE.poolState(id));

        uint128 amount = uint128(type(int128).max);
        _fund(quote, amount);
        bytes memory hop = _hop(inst, quote);
        vm.expectRevert();
        executor.swap(amount, hop, address(this));

        assertEq(ERC20(inst.token).balanceOf(address(this)), 0, "no output");
        (uint128 tokenFee, uint128 quoteFee) = _tokenFee(inst);
        assertEq(tokenFee, 0, "no token fee");
        assertEq(quoteFee, 0, "no quote fee");
        assertEq(
            PoolState.unwrap(CORE.poolState(id)), stateBefore, "pool state"
        );
        assertTrue(vm.revertToState(snapshot));
    }

    function testLaunchVectors() public {
        Vector[4] memory vectors = _vectors();
        for (uint256 i; i < vectors.length; ++i) {
            _checkVector(vectors[i]);
        }
    }

    function testLaunchMaxFee() public {
        _checkMaxFee(true, 18, 53239);
        _checkMaxFee(true, 6, 53324);
        _checkMaxFee(false, 18, 53239);
        _checkMaxFee(false, 6, 53324);
    }

    function testLaunchPartialFillReverts() public {
        _checkPartialFillReverts(true, 18);
        _checkPartialFillReverts(false, 18);
    }

    receive() external payable {}
}

/// Local Core, extension and periphery compiled from the deployed source and
/// placed at their deployed addresses.
contract EkuboV3LaunchTest is EkuboV3LaunchRoutes {
    function setUp() public {
        vm.warp(1000);
        deployCodeTo("Core.sol:Core", CORE_ADDRESS);
        deployCodeTo(
            "ZeroSeedLaunch.sol:ZeroSeedLaunch",
            abi.encode(CORE_ADDRESS),
            ZERO_SEED_LAUNCH_ADDRESS
        );
        deployCodeTo(
            "ZeroSeedLaunchPeriphery.sol:ZeroSeedLaunchPeriphery",
            abi.encode(CORE_ADDRESS, ZERO_SEED_LAUNCH_ADDRESS),
            ZERO_SEED_LAUNCH_PERIPHERY_ADDRESS
        );
        _setUpRoutes();
    }
}

/// The Robinhood executor adds Ve33 and defers launch hops to the
/// chain-agnostic executor.
contract EkuboV3RobinhoodLaunchTest is EkuboV3LaunchTest {
    function _newExecutor() internal override returns (LaunchLocker) {
        return new LaunchRobinhoodExecutorLocker();
    }
}

/// The deployed Core, extension and periphery on Ethereum, just after the
/// extension's deployment (block 26572476).
contract EkuboV3LaunchEthereumForkTest is EkuboV3LaunchRoutes {
    function setUp() public {
        vm.createSelectFork(vm.rpcUrl("mainnet"), 26572500);
        _setUpRoutes();
    }
}

/// The deployed contracts on Base (extension block 66928056).
contract EkuboV3LaunchBaseForkTest is EkuboV3LaunchRoutes {
    function setUp() public {
        vm.createSelectFork(vm.rpcUrl("base"), 66928100);
        _setUpRoutes();
    }
}

/// The deployed contracts on BNB Smart Chain (extension block 137798202).
contract EkuboV3LaunchBscForkTest is EkuboV3LaunchRoutes {
    function setUp() public {
        vm.createSelectFork(vm.rpcUrl("bsc"), 137798300);
        _setUpRoutes();
    }
}

/// The deployed contracts on Robinhood (extension block 106030313), through
/// the Robinhood executor.
contract EkuboV3LaunchRobinhoodForkTest is EkuboV3LaunchRoutes {
    function setUp() public {
        vm.createSelectFork(vm.rpcUrl("robinhood"), 106030400);
        _setUpRoutes();
    }

    function _newExecutor() internal override returns (LaunchLocker) {
        return new LaunchRobinhoodExecutorLocker();
    }
}

/// The route the Rust encoder builds for an ETH -> launch token swap
/// (`test_single_encoding_strategy_ekubo_v3_zero_seed_launch`), executed
/// through TychoRouter on Ethereum with the frozen vector's amount (native
/// quote, launch token1, 1 ETH in at the trading start) as the minimum out.
contract TychoRouterForEkuboV3LaunchTest is TychoRouterTestSetup {
    // The launch token is a CREATE2 deployment of the extension, salted by
    // the controller (the periphery), the creator and the creator's salt, so
    // the Rust test can name it.
    address constant LAUNCH_TOKEN = 0xF0fC679048BC2AF87ccDCb62B98e7e52fc5F9d94;

    function getForkBlock() public pure override returns (uint256) {
        return 26572500;
    }

    function setUp() public virtual override {
        super.setUp();
        // Remove delegations
        vm.etch(ALICE, "");
    }

    function testSingleEkuboV3LaunchIntegration() public {
        IZeroSeedLaunch.LaunchParameters memory p =
            IZeroSeedLaunch.LaunchParameters({
                name: 0x095a65726f205365656400000000000000000000000000000000000000000000,
                symbol: 0x045a45524f000000000000000000000000000000000000000000000000000000,
                supply: 1_000_000_000e18,
                quoteToken: address(0),
                askTick: -13815500,
                upperTick: -13815500 + 4605200,
                tradingStart: uint64(vm.getBlockTimestamp()),
                decayRateX32: 68913100933,
                initialFee: 922337203685477580,
                finalFee: 55340232221128654,
                salt: bytes32(uint256(1))
            });
        vm.prank(makeAddr("creator"));
        IZeroSeedLaunch.Installation memory inst = ZeroSeedLaunchPeriphery(
                ZERO_SEED_LAUNCH_PERIPHERY_ADDRESS
            )
            .create(p, "");
        assertEq(inst.token, LAUNCH_TOKEN, "launch token");

        deal(ALICE, 1 ether);
        vm.prank(ALICE);
        (bool success,) = tychoRouterAddr.call{value: 1 ether}(
            loadCallDataFromFile(
                "test_single_encoding_strategy_ekubo_v3_zero_seed_launch"
            )
        );
        assertTrue(success, "call failed");
        assertEq(ERC20(LAUNCH_TOKEN).balanceOf(ALICE), 932986871256060603067126);
        assertEq(ERC20(LAUNCH_TOKEN).balanceOf(tychoRouterAddr), 0);
        assertEq(tychoRouterAddr.balance, 0);
    }
}
