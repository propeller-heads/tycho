// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {
    LibPrefixLengthEncodedByteArray
} from "../lib/bytes/LibPrefixLengthEncodedByteArray.sol";

import {AccessControl} from "@openzeppelin/contracts/access/AccessControl.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {
    SafeERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {
    IAllowanceTransfer
} from "@permit2/src/interfaces/IAllowanceTransfer.sol";
import {EIP712} from "@openzeppelin/contracts/utils/cryptography/EIP712.sol";
import {ECDSA} from "@openzeppelin/contracts/utils/cryptography/ECDSA.sol";
import {
    SignatureChecker
} from "@openzeppelin/contracts/utils/cryptography/SignatureChecker.sol";
import {
    ReentrancyGuard
} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";
import {Pausable} from "@openzeppelin/contracts/utils/Pausable.sol";
import {Dispatcher} from "./Dispatcher.sol";
import {LibSwap} from "../lib/LibSwap.sol";
import {ETH_ADDRESS} from "../lib/NativeETH.sol";
import {FeeRecipient, FeeInput} from "../lib/FeeStructs.sol";
import {IFeeCalculator} from "@interfaces/IFeeCalculator.sol";

//                                         ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                                   ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                             ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                          ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                       ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷   ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                   ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷       ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                 ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷      ✷✷✷✷✷✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷      ✷✷✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//              ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷    ✷✷✷✷✷✷✷✷✷✷✷✷✷
//             ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷      ✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷       ✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//            ✷✷✷✷✷✷✷✷✷✷✷✷           ✷✷✷✷✷✷✷✷✷✷✷✷✷     ✷✷✷     ✷✷✷✷✷✷✷✷✷         ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//            ✷✷✷✷✷✷✷✷✷✷✷✷                   ✷✷✷✷✷✷           ✷✷✷✷✷✷         ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//            ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷                                   ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//            ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷                  ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//            ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷                  ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//            ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷                                   ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//            ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷         ✷✷✷✷✷✷           ✷✷✷✷✷✷                   ✷✷✷✷✷✷✷✷✷✷✷✷
//            ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷         ✷✷✷✷✷✷✷✷✷     ✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷           ✷✷✷✷✷✷✷✷✷✷✷✷
//             ✷✷✷✷✷✷✷✷✷✷✷✷✷✷       ✷✷✷✷✷✷✷✷✷✷✷✷✷     ✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//              ✷✷✷✷✷✷✷✷✷✷✷✷✷    ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷      ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                 ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷      ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                   ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷      ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷    ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                       ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                          ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                             ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                                  ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//                                         ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//
//
//     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷   ✷✷✷✷✷✷       ✷✷✷✷✷✷       ✷✷✷✷✷✷✷         ✷✷✷✷✷✷      ✷✷✷✷✷✷         ✷✷✷✷✷✷✷
//     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷    ✷✷✷✷✷✷    ✷✷✷✷✷✷✷    ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷     ✷✷✷✷✷✷      ✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//           ✷✷✷✷✷✷           ✷✷✷✷✷✷ ✷✷✷✷✷✷     ✷✷✷✷✷✷     ✷✷✷✷✷✷✷   ✷✷✷✷✷✷      ✷✷✷✷✷✷    ✷✷✷✷✷✷     ✷✷✷✷✷✷✷
//           ✷✷✷✷✷✷            ✷✷✷✷✷✷✷✷✷✷      ✷✷✷✷✷✷✷               ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷   ✷✷✷✷✷✷✷      ✷✷✷✷✷✷
//           ✷✷✷✷✷✷              ✷✷✷✷✷✷✷        ✷✷✷✷✷✷      ✷✷✷✷✷✷   ✷✷✷✷✷✷      ✷✷✷✷✷✷    ✷✷✷✷✷✷      ✷✷✷✷✷✷
//           ✷✷✷✷✷✷               ✷✷✷✷✷          ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷    ✷✷✷✷✷✷      ✷✷✷✷✷✷     ✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷✷
//           ✷✷✷✷✷✷               ✷✷✷✷✷              ✷✷✷✷✷✷✷✷        ✷✷✷✷✷✷      ✷✷✷✷✷✷         ✷✷✷✷✷✷✷✷

error TychoRouter__AddressZero();
error TychoRouter__NotAContract(address addr);
error TychoRouter__EmptySwaps();
error TychoRouter__InvalidMsgValue(uint256 msgValue, uint256 expectedMsgValue);
error TychoRouter__NegativeSlippage(uint256 amount, uint256 minAmount);
error TychoRouter__AmountOutZero();
error TychoRouter__InvalidMinAmountOut(
    uint256 minAmountOut, uint256 expectedAmountOut
);
error TychoRouter__InvalidClientSignature();
error TychoRouter__InvalidReceiver(address receiver);
error TychoRouter__ExpiredClientSignature(
    uint256 deadline, uint256 blockTimestamp
);
error TychoRouter__ZeroInput();
error TychoRouter__InvalidClientFeeNonce(address client, uint256 nonce);

struct ClientFeeParams {
    uint32 clientFeeBps;
    // Receives the client fee and identifies the client for its custom
    // router fees.
    address clientFeeReceiver;
    // Single-use number of the signed authorization. One swap succeeds per
    // clientFeeReceiver and nonce, in any order.
    uint256 nonce;
    uint256 deadline;
    // EIP-712 signature by clientFeeReceiver: a 65-byte ECDSA signature when
    // the receiver is an EOA, or an ERC-1271 signature of any length when it
    // is a contract.
    bytes clientSignature;
}

error TychoRouter__TimelockNotExpired(
    uint256 activationTimestamp, uint256 blockTimestamp
);
error TychoRouter__NoPendingFeeCalculator();
error TychoRouter__FeesExceedOutput(uint256 totalFees, uint256 actualAmountOut);

/**
 * @title TychoRouterV3
 * @notice Swaps tokens through one or more protocols in a single
 *         transaction. The router holds no user balances: tokens sent to it,
 *         or left in it by a route, are lost to their owner, and any later
 *         swap can spend them. The swap receiver cannot be the router.
 */
contract TychoRouterV3 is
    AccessControl,
    ReentrancyGuard,
    Pausable,
    Dispatcher,
    EIP712
{
    address private _feeCalculator; // Fee calculator contract
    address private _pendingFeeCalculator;
    uint48 private _feeCalculatorActivationTimestamp;

    // Used client fee nonces, 256 per word. The key is the clientFeeReceiver
    // address, so an ERC-1271 wallet keeps its used nonces when its owner
    // changes.
    mapping(address client => mapping(uint248 wordPos => uint256 bitmap)) public
        clientFeeNonceBitmap;

    using SafeERC20 for IERC20;
    using LibPrefixLengthEncodedByteArray for bytes;
    using LibSwap for bytes;

    bytes32 public constant EXECUTOR_SETTER_ROLE =
        keccak256("EXECUTOR_SETTER_ROLE");
    bytes32 public constant PAUSER_ROLE = keccak256("PAUSER_ROLE");
    bytes32 public constant UNPAUSER_ROLE = keccak256("UNPAUSER_ROLE");
    bytes32 public constant ROUTER_FEE_SETTER_ROLE =
        keccak256("ROUTER_FEE_SETTER_ROLE");

    uint256 public constant DELAY_FEE_CALCULATOR_ACTIVATION = 1 days;

    bytes32 public constant CLIENT_FEE_TYPEHASH = keccak256(
        "ClientFee(uint32 clientFeeBps,address clientFeeReceiver,uint256 nonce,"
        "uint256 deadline,uint256 amountIn,address tokenIn,address tokenOut,"
        "uint256 expectedAmountOut,uint256 minAmountOut,address receiver,bytes swaps)"
    );

    event FeeCalculatorSet(
        address indexed feeCalculator, uint256 timelockExpiresAt
    );
    event FeeCalculatorActivated(
        address indexed oldCalculator, address indexed newCalculator
    );
    event FeesTaken(address indexed token, FeeRecipient[] fees);
    event ClientFeeNoncesInvalidated(
        address indexed client, uint248 indexed wordPos, uint256 mask
    );

    /**
     * @param permit2_ The Permit2 contract.
     * @param feeCalculator The fee calculator, active from deployment.
     * @param executors Executors approved from deployment, without the
     *  timelock that applies to executors added later with `setExecutors`.
     * @param pausers Holders of `PAUSER_ROLE`. `UNPAUSER_ROLE` administers
     *  the role, so these wallets can pause but not grant or revoke it.
     * @param unpauserAdmin Initial holder of `UNPAUSER_ROLE`.
     * @param executorSetterAdmin Initial holder of `EXECUTOR_SETTER_ROLE`.
     * @param routerFeeSetterAdmin Initial holder of `ROUTER_FEE_SETTER_ROLE`.
     */
    constructor(
        address permit2_,
        // forge-lint: disable-next-line(missing-zero-check) The code-length check rejects address(0).
        address feeCalculator,
        address[] memory executors,
        address[] memory pausers,
        address unpauserAdmin,
        address executorSetterAdmin,
        address routerFeeSetterAdmin
    ) Dispatcher(permit2_) EIP712("TychoRouter", "2") {
        if (feeCalculator.code.length == 0) {
            revert TychoRouter__NotAContract(feeCalculator);
        }
        _feeCalculator = feeCalculator;
        for (uint256 i = 0; i < executors.length; i++) {
            _setExecutor(executors[i], 0);
        }

        // Make each role its own admin so role holders can manage their own
        // role. Only unpausers grant and revoke PAUSER_ROLE, so a pauser key
        // cannot add pausers or remove the other pausers.
        _setRoleAdmin(PAUSER_ROLE, UNPAUSER_ROLE);
        _setRoleAdmin(UNPAUSER_ROLE, UNPAUSER_ROLE);
        _setRoleAdmin(EXECUTOR_SETTER_ROLE, EXECUTOR_SETTER_ROLE);
        _setRoleAdmin(ROUTER_FEE_SETTER_ROLE, ROUTER_FEE_SETTER_ROLE);

        // Grant initial roles
        for (uint256 i = 0; i < pausers.length; i++) {
            _grantRole(PAUSER_ROLE, pausers[i]);
        }
        _grantRole(UNPAUSER_ROLE, unpauserAdmin);
        _grantRole(EXECUTOR_SETTER_ROLE, executorSetterAdmin);
        _grantRole(ROUTER_FEE_SETTER_ROLE, routerFeeSetterAdmin);
    }

    /**
     * @notice Executes a swap operation based on a predefined swap graph, supporting internal token amount splits.
     *         This function enables multi-step swaps and validates the output amount against a user-specified minimum.
     *         Takes funds from the user's wallet using transferFrom.
     *
     * @dev
     * - Swaps are executed sequentially using the `_swap` function.
     * - Reverts with `TychoRouter__NegativeSlippage` if the final output is below `minAmountOut`
     *
     * @param amountIn The input token amount to be swapped.
     * @param tokenIn The address of the input token. Use `ETH_ADDRESS` for native ETH
     * @param tokenOut The address of the output token. Use `ETH_ADDRESS` for native ETH
     * @param expectedAmountOut The quoted output amount; used to detect positive slippage.
     * @param minAmountOut The minimum acceptable output amount (revert guardrail). Must be non-zero and not exceed `expectedAmountOut`.
     * @param nTokens The total number of tokens involved in the swap graph (used to initialize arrays for internal calculations).
     * @param receiver The address to receive the output tokens. Cannot be the router (reverts with `TychoRouter__InvalidReceiver`).
     * @param clientFeeParams Client fee parameters including fee bps, receiver, nonce, deadline and signature.
     * @param swaps Encoded swap graph data containing details of each swap.
     *
     * @return The total amount of the output token received by the receiver.
     */
    function splitSwap(
        uint256 amountIn,
        address tokenIn,
        address tokenOut,
        uint256 expectedAmountOut,
        uint256 minAmountOut,
        uint256 nTokens,
        address receiver,
        ClientFeeParams calldata clientFeeParams,
        bytes calldata swaps
    ) public payable nonReentrant whenNotPaused returns (uint256) {
        _verifyAndConsumeClientAuthorization(
            clientFeeParams,
            amountIn,
            tokenIn,
            tokenOut,
            expectedAmountOut,
            minAmountOut,
            receiver,
            swaps
        );
        _validateMsgValue(tokenIn, amountIn);
        _tstoreTransferFromInfo(tokenIn, amountIn, false);

        return _splitSwapChecked(
            amountIn,
            tokenIn,
            tokenOut,
            expectedAmountOut,
            minAmountOut,
            nTokens,
            receiver,
            clientFeeParams,
            swaps
        );
    }

    /**
     * @notice Executes a swap operation based on a predefined swap graph, supporting internal token amount splits.
     *         This function enables multi-step swaps and validates the output amount against a user-specified minimum.
     *
     * @dev
     * - Permit2 approves and transfers the input token from the caller to the router.
     * - Swaps are executed sequentially using the `_swap` function.
     * - Reverts with `TychoRouter__NegativeSlippage` if the final output is below `minAmountOut`.
     *
     * @param amountIn The input token amount to be swapped.
     * @param tokenIn The address of the input token. Native ETH is not accepted: use the method without Permit2 and send `msg.value`.
     * @param tokenOut The address of the output token. Use `ETH_ADDRESS` for native ETH
     * @param expectedAmountOut The quoted output amount; used to detect positive slippage.
     * @param minAmountOut The minimum acceptable output amount (revert guardrail). Must be non-zero and not exceed `expectedAmountOut`.
     * @param nTokens The total number of tokens involved in the swap graph (used to initialize arrays for internal calculations).
     * @param receiver The address to receive the output tokens. Cannot be the router (reverts with `TychoRouter__InvalidReceiver`).
     * @param clientFeeParams Client fee parameters including fee bps, receiver, nonce, deadline and signature.
     * @param permitSingle A Permit2 structure containing token approval details for the input token.
     * @param signature A valid signature authorizing the Permit2 approval.
     * @param swaps Encoded swap graph data containing details of each swap.
     *
     * @return The total amount of the output token received by the receiver.
     */
    function splitSwapPermit2(
        uint256 amountIn,
        address tokenIn,
        address tokenOut,
        uint256 expectedAmountOut,
        uint256 minAmountOut,
        uint256 nTokens,
        address receiver,
        ClientFeeParams calldata clientFeeParams,
        IAllowanceTransfer.PermitSingle calldata permitSingle,
        bytes calldata signature,
        bytes calldata swaps
    ) external nonReentrant whenNotPaused returns (uint256) {
        _verifyAndConsumeClientAuthorization(
            clientFeeParams,
            amountIn,
            tokenIn,
            tokenOut,
            expectedAmountOut,
            minAmountOut,
            receiver,
            swaps
        );
        _validateMsgValue(tokenIn, amountIn);
        permit2.permit(msg.sender, permitSingle, signature);
        _tstoreTransferFromInfo(tokenIn, amountIn, true);

        return _splitSwapChecked(
            amountIn,
            tokenIn,
            tokenOut,
            expectedAmountOut,
            minAmountOut,
            nTokens,
            receiver,
            clientFeeParams,
            swaps
        );
    }

    /**
     * @notice Executes a swap operation based on a predefined swap graph with no split routes.
     *         This function enables multi-step swaps and validates the output amount against a user-specified minimum.
     *         Takes funds from the user's wallet using transferFrom.
     *
     * @dev
     * - Swaps are executed sequentially using the `_swap` function.
     * - Reverts with `TychoRouter__NegativeSlippage` if the final output is below `minAmountOut`.
     *
     * @param amountIn The input token amount to be swapped.
     * @param tokenIn The address of the input token. Use `ETH_ADDRESS` for native ETH
     * @param tokenOut The address of the output token. Use `ETH_ADDRESS` for native ETH
     * @param expectedAmountOut The quoted output amount; used to detect positive slippage.
     * @param minAmountOut The minimum acceptable output amount (revert guardrail). Must be non-zero and not exceed `expectedAmountOut`.
     * @param receiver The address to receive the output tokens. Cannot be the router (reverts with `TychoRouter__InvalidReceiver`).
     * @param clientFeeParams Client fee parameters including fee bps, receiver, nonce, deadline and signature.
     * @param swaps Encoded swap graph data containing details of each swap.
     *
     * @return The total amount of the output token received by the receiver.
     */
    function sequentialSwap(
        uint256 amountIn,
        address tokenIn,
        address tokenOut,
        uint256 expectedAmountOut,
        uint256 minAmountOut,
        address receiver,
        ClientFeeParams calldata clientFeeParams,
        bytes calldata swaps
    ) public payable nonReentrant whenNotPaused returns (uint256) {
        _verifyAndConsumeClientAuthorization(
            clientFeeParams,
            amountIn,
            tokenIn,
            tokenOut,
            expectedAmountOut,
            minAmountOut,
            receiver,
            swaps
        );
        _validateMsgValue(tokenIn, amountIn);
        _tstoreTransferFromInfo(tokenIn, amountIn, false);

        return _sequentialSwapChecked(
            amountIn,
            tokenIn,
            tokenOut,
            expectedAmountOut,
            minAmountOut,
            receiver,
            clientFeeParams,
            swaps
        );
    }

    /**
     * @notice Executes a swap operation based on a predefined swap graph with no split routes.
     *         This function enables multi-step swaps and validates the output amount against a user-specified minimum.
     *
     * @dev
     * - Permit2 approves and transfers the input token from the caller to the router.
     * - Reverts with `TychoRouter__NegativeSlippage` if the final output is below `minAmountOut`.
     *
     * @param amountIn The input token amount to be swapped.
     * @param tokenIn The address of the input token. Native ETH is not accepted: use the method without Permit2 and send `msg.value`.
     * @param tokenOut The address of the output token. Use `ETH_ADDRESS` for native ETH
     * @param expectedAmountOut The quoted output amount; used to detect positive slippage.
     * @param minAmountOut The minimum acceptable output amount (revert guardrail). Must be non-zero and not exceed `expectedAmountOut`.
     * @param receiver The address to receive the output tokens. Cannot be the router (reverts with `TychoRouter__InvalidReceiver`).
     * @param clientFeeParams Client fee parameters including fee bps, receiver, nonce, deadline and signature.
     * @param permitSingle A Permit2 structure containing token approval details for the input token.
     * @param signature A valid signature authorizing the Permit2 approval.
     * @param swaps Encoded swap graph data containing details of each swap.
     *
     * @return The total amount of the output token received by the receiver.
     */
    function sequentialSwapPermit2(
        uint256 amountIn,
        address tokenIn,
        address tokenOut,
        uint256 expectedAmountOut,
        uint256 minAmountOut,
        address receiver,
        ClientFeeParams calldata clientFeeParams,
        IAllowanceTransfer.PermitSingle calldata permitSingle,
        bytes calldata signature,
        bytes calldata swaps
    ) external nonReentrant whenNotPaused returns (uint256) {
        _verifyAndConsumeClientAuthorization(
            clientFeeParams,
            amountIn,
            tokenIn,
            tokenOut,
            expectedAmountOut,
            minAmountOut,
            receiver,
            swaps
        );
        _validateMsgValue(tokenIn, amountIn);
        permit2.permit(msg.sender, permitSingle, signature);

        _tstoreTransferFromInfo(tokenIn, amountIn, true);

        return _sequentialSwapChecked(
            amountIn,
            tokenIn,
            tokenOut,
            expectedAmountOut,
            minAmountOut,
            receiver,
            clientFeeParams,
            swaps
        );
    }

    /**
     * @notice Executes a single swap operation.
     *         This function validates the output amount against a user-specified minimum.
     *         Takes funds from the user's wallet using transferFrom.
     *
     * @dev
     * - Reverts with `TychoRouter__NegativeSlippage` if the final output is below `minAmountOut`.
     *
     * @param amountIn The input token amount to be swapped.
     * @param tokenIn The address of the input token. Use `ETH_ADDRESS` for native ETH
     * @param tokenOut The address of the output token. Use `ETH_ADDRESS` for native ETH
     * @param expectedAmountOut The quoted output amount; used to detect positive slippage.
     * @param minAmountOut The minimum acceptable output amount (revert guardrail). Must be non-zero and not exceed `expectedAmountOut`.
     * @param receiver The address to receive the output tokens. Cannot be the router (reverts with `TychoRouter__InvalidReceiver`).
     * @param clientFeeParams Client fee parameters including fee bps, receiver, nonce, deadline and signature.
     * @param swapData Encoded swap details.
     *
     * @return The total amount of the output token received by the receiver.
     */
    function singleSwap(
        uint256 amountIn,
        address tokenIn,
        address tokenOut,
        uint256 expectedAmountOut,
        uint256 minAmountOut,
        address receiver,
        ClientFeeParams calldata clientFeeParams,
        bytes calldata swapData
    ) public payable nonReentrant whenNotPaused returns (uint256) {
        _verifyAndConsumeClientAuthorization(
            clientFeeParams,
            amountIn,
            tokenIn,
            tokenOut,
            expectedAmountOut,
            minAmountOut,
            receiver,
            swapData
        );
        _validateMsgValue(tokenIn, amountIn);
        _tstoreTransferFromInfo(tokenIn, amountIn, false);

        return _singleSwap(
            amountIn,
            tokenIn,
            tokenOut,
            expectedAmountOut,
            minAmountOut,
            receiver,
            clientFeeParams,
            swapData
        );
    }

    /**
     * @notice Executes a single swap operation.
     *         This function validates the output amount against a user-specified minimum.
     *
     * @dev
     * - Permit2 approves and transfers the input token from the caller to the router.
     * - Reverts with `TychoRouter__NegativeSlippage` if the final output is below `minAmountOut`.
     *
     * @param amountIn The input token amount to be swapped.
     * @param tokenIn The address of the input token. Native ETH is not accepted: use the method without Permit2 and send `msg.value`.
     * @param tokenOut The address of the output token. Use `ETH_ADDRESS` for native ETH
     * @param expectedAmountOut The quoted output amount; used to detect positive slippage.
     * @param minAmountOut The minimum acceptable output amount (revert guardrail). Must be non-zero and not exceed `expectedAmountOut`.
     * @param receiver The address to receive the output tokens. Cannot be the router (reverts with `TychoRouter__InvalidReceiver`).
     * @param clientFeeParams Client fee parameters including fee bps, receiver, nonce, deadline and signature.
     * @param permitSingle A Permit2 structure containing token approval details for the input token.
     * @param signature A valid signature authorizing the Permit2 approval.
     * @param swapData Encoded swap details.
     *
     * @return The total amount of the output token received by the receiver.
     */
    function singleSwapPermit2(
        uint256 amountIn,
        address tokenIn,
        address tokenOut,
        uint256 expectedAmountOut,
        uint256 minAmountOut,
        address receiver,
        ClientFeeParams calldata clientFeeParams,
        IAllowanceTransfer.PermitSingle calldata permitSingle,
        bytes calldata signature,
        bytes calldata swapData
    ) external nonReentrant whenNotPaused returns (uint256) {
        _verifyAndConsumeClientAuthorization(
            clientFeeParams,
            amountIn,
            tokenIn,
            tokenOut,
            expectedAmountOut,
            minAmountOut,
            receiver,
            swapData
        );
        _validateMsgValue(tokenIn, amountIn);
        permit2.permit(msg.sender, permitSingle, signature);
        _tstoreTransferFromInfo(tokenIn, amountIn, true);

        return _singleSwap(
            amountIn,
            tokenIn,
            tokenOut,
            expectedAmountOut,
            minAmountOut,
            receiver,
            clientFeeParams,
            swapData
        );
    }

    /**
     * @notice Internal implementation of the core swap logic shared between splitSwap() and splitSwapPermit2().
     *
     * @notice This function centralizes the swap execution logic.
     * @notice For detailed documentation on parameters and behavior, see the documentation for
     * splitSwap() and splitSwapPermit2() functions.
     *
     */
    // slither-disable-next-line reentrancy-benign State writes after external calls are safe: every entry point is nonReentrant.
    function _splitSwapChecked(
        uint256 amountIn,
        address tokenIn,
        address tokenOut,
        uint256 expectedAmountOut,
        uint256 minAmountOut,
        uint256 nTokens,
        address receiver,
        ClientFeeParams calldata clientFeeParams,
        bytes calldata swaps
    ) internal returns (uint256 amountOutAfterFees) {
        _validateAmounts(amountIn, expectedAmountOut, minAmountOut);
        _validateAddresses(receiver, tokenIn, tokenOut);

        address client = clientFeeParams.clientFeeReceiver;
        bool intercepting = IFeeCalculator(_feeCalculator)
            .mustOutputThroughRouter(
                clientFeeParams.clientFeeBps, client, tokenIn, tokenOut
            );

        uint256 actualAmountOut = _splitSwap(
            amountIn,
            nTokens,
            swaps,
            intercepting ? address(this) : receiver,
            tokenIn == tokenOut // isCyclical
        );

        amountOutAfterFees = _finalizeSwap(
            FeeInput({
                actualAmountOut: actualAmountOut,
                expectedAmountOut: expectedAmountOut,
                amountIn: amountIn,
                tokenIn: tokenIn,
                tokenOut: tokenOut,
                clientFeeBps: clientFeeParams.clientFeeBps,
                client: client
            }),
            intercepting,
            minAmountOut,
            receiver
        );
    }

    /**
     * @notice Internal implementation of the core swap logic shared between singleSwap() and singleSwapPermit2().
     *
     * @notice This function centralizes the swap execution logic.
     * @notice For detailed documentation on parameters and behavior, see the documentation for
     * singleSwap() and singleSwapPermit2() functions.
     *
     */
    // slither-disable-next-line reentrancy-benign State writes after external calls are safe: every entry point is nonReentrant.
    function _singleSwap(
        uint256 amountIn,
        address tokenIn,
        address tokenOut,
        uint256 expectedAmountOut,
        uint256 minAmountOut,
        address receiver,
        ClientFeeParams calldata clientFeeParams,
        bytes calldata swap_
    ) internal returns (uint256 amountOutAfterFees) {
        _validateAmounts(amountIn, expectedAmountOut, minAmountOut);
        _validateAddresses(receiver, tokenIn, tokenOut);

        address client = clientFeeParams.clientFeeReceiver;
        bool intercepting = IFeeCalculator(_feeCalculator)
            .mustOutputThroughRouter(
                clientFeeParams.clientFeeBps, client, tokenIn, tokenOut
            );

        uint256 actualAmountOut;
        {
            (address executor, bytes calldata protocolData) =
                swap_.decodeSingleSwap();
            actualAmountOut = _callSwapOnExecutor(
                executor,
                amountIn,
                protocolData,
                true,
                false,
                intercepting ? address(this) : receiver
            );
        }

        amountOutAfterFees = _finalizeSwap(
            FeeInput({
                actualAmountOut: actualAmountOut,
                expectedAmountOut: expectedAmountOut,
                amountIn: amountIn,
                tokenIn: tokenIn,
                tokenOut: tokenOut,
                clientFeeBps: clientFeeParams.clientFeeBps,
                client: client
            }),
            intercepting,
            minAmountOut,
            receiver
        );
    }

    /**
     * @notice Internal implementation of the core swap logic shared between sequentialSwap() and sequentialSwapPermit2().
     *
     * @notice This function centralizes the swap execution logic.
     * @notice For detailed documentation on parameters and behavior, see the documentation for
     * sequentialSwap() and sequentialSwapPermit2() functions.
     *
     */
    // slither-disable-next-line reentrancy-benign State writes after external calls are safe: every entry point is nonReentrant.
    function _sequentialSwapChecked(
        uint256 amountIn,
        address tokenIn,
        address tokenOut,
        uint256 expectedAmountOut,
        uint256 minAmountOut,
        address receiver,
        ClientFeeParams calldata clientFeeParams,
        bytes calldata swaps
    ) internal returns (uint256 amountOutAfterFees) {
        _validateAmounts(amountIn, expectedAmountOut, minAmountOut);
        _validateAddresses(receiver, tokenIn, tokenOut);
        if (swaps.length == 0) {
            revert TychoRouter__EmptySwaps();
        }

        address client = clientFeeParams.clientFeeReceiver;
        bool intercepting = IFeeCalculator(_feeCalculator)
            .mustOutputThroughRouter(
                clientFeeParams.clientFeeBps, client, tokenIn, tokenOut
            );

        uint256 actualAmountOut = _sequentialSwap(
            amountIn, swaps, intercepting ? address(this) : receiver
        );

        amountOutAfterFees = _finalizeSwap(
            FeeInput({
                actualAmountOut: actualAmountOut,
                expectedAmountOut: expectedAmountOut,
                amountIn: amountIn,
                tokenIn: tokenIn,
                tokenOut: tokenOut,
                clientFeeBps: clientFeeParams.clientFeeBps,
                client: client
            }),
            intercepting,
            minAmountOut,
            receiver
        );
    }

    /**
     * @dev Validates the swap amount inputs shared by all swap strategies.
     *      Reverts unless `amountIn` and `expectedAmountOut` are non-zero and
     *      `0 < minAmountOut <= expectedAmountOut`.
     */
    function _validateAmounts(
        uint256 amountIn,
        uint256 expectedAmountOut,
        uint256 minAmountOut
    ) internal pure {
        if (amountIn == 0) {
            revert TychoRouter__ZeroInput();
        }
        if (expectedAmountOut == 0) {
            revert TychoRouter__AmountOutZero();
        }
        if (minAmountOut == 0 || minAmountOut > expectedAmountOut) {
            revert TychoRouter__InvalidMinAmountOut(
                minAmountOut, expectedAmountOut
            );
        }
    }

    /**
     * @dev Validates the address inputs shared by all swap strategies.
     *      Output sent to the router is lost, so the router cannot be the
     *      receiver.
     */
    function _validateAddresses(
        address receiver,
        address tokenIn,
        address tokenOut
    ) internal view {
        if (
            receiver == address(0) || tokenIn == address(0)
                || tokenOut == address(0)
        ) {
            revert TychoRouter__AddressZero();
        }
        if (receiver == address(this)) {
            revert TychoRouter__InvalidReceiver(receiver);
        }
    }

    /**
     * @dev Shared post-swap finalization for all swap strategies. When the
     *      router intercepted the output, it takes the fees and transfers the
     *      rest to the receiver. Then it checks that the receiver got at
     *      least `minAmountOut`. It does not check the router's own balances:
     *      tokens that a route leaves in the router are lost to the user, and
     *      any later swap can spend them.
     *      `feeInput` doubles as the carrier for the swap context (amounts,
     *      tokens, client), keeping caller stacks flat.
     * @return amountOut The amount the receiver got.
     */
    function _finalizeSwap(
        FeeInput memory feeInput,
        bool intercepting,
        uint256 minAmountOut,
        address receiver
    ) internal returns (uint256 amountOut) {
        amountOut = feeInput.actualAmountOut;
        if (intercepting) {
            amountOut =
                _transferOut(feeInput.tokenOut, receiver, _takeFees(feeInput));
        }

        if (amountOut < minAmountOut) {
            revert TychoRouter__NegativeSlippage(amountOut, minAmountOut);
        }
    }

    /**
     * @dev Executes sequential swaps as defined by the provided swap graph.
     *
     * This function processes a series of swaps encoded in the `swaps_` byte array. Each swap operation determines:
     * - The indices of the input and output tokens (via `tokenInIndex()` and `tokenOutIndex()`).
     * - The portion of the available amount to be used for the swap, indicated by the `split` value.
     *
     * Four important notes:
     * - The contract assumes that token indexes follow a specific order: the sell token is at index 0, followed by any
     *  intermediary tokens, and finally the buy token.
     * - A `split` value of 0 is interpreted as 100% of the available amount (i.e., the entire remaining balance).
     *  This means that in scenarios without explicit splits the value should be 0, and when splits are present,
     *  the last swap should also have a split value of 0.
     * - In case of cyclic swaps, the output token is the same as the input token.
     *  `cyclicSwapAmountOut` is used to track the amount of the output token, and is updated when
     *  the `tokenOutIndex` is 0.
     * - The receiver of the hop is chosen depending on the position:
     *     - if it's any other than not the last hops (to the token out), the receiver is address(this)
     *     - if it's the last hops, the receiver will be the one passed in the input arguments. Note that for regular
     * split swaps, checking that the `tokenOutIndex` is the last value is enough for this but for cyclical split swaps
     * we need to rely on the `isCyclical` passed from the outside.
     *
     * @param amountIn The initial amount of the sell token to be swapped.
     * @param nTokens The total number of tokens involved in the swap path, used to initialize arrays for internal tracking.
     * @param swaps_ Encoded swap graph data containing the details of each swap operation.
     * @param receiver The address of the receiver of the swap
     * @param isCyclical Bool to determine if the swap is cyclical or not (token in == token out)
     *
     * @return The total amount of the buy token obtained after all swaps have been executed.
     */
    function _splitSwap(
        uint256 amountIn,
        uint256 nTokens,
        bytes calldata swaps_,
        address receiver,
        bool isCyclical
    ) internal returns (uint256) {
        if (swaps_.length == 0) {
            revert TychoRouter__EmptySwaps();
        }

        uint256[] memory remainingAmounts = new uint256[](nTokens);
        uint256[] memory amounts = new uint256[](nTokens);
        uint256 cyclicSwapAmountOut = 0;
        amounts[0] = amountIn;
        remainingAmounts[0] = amountIn;

        while (swaps_.length > 0) {
            bytes calldata swapData;
            (swapData, swaps_) = swaps_.next();

            (
                uint8 tokenInIndex,
                uint8 tokenOutIndex,
                uint24 split,
                address executor,
                bytes calldata protocolData
            ) = swapData.decodeSplitSwap();

            uint256 currentAmountIn = split > 0
                ? (amounts[tokenInIndex] * split) / 0xffffff
                : remainingAmounts[tokenInIndex];

            address swapReceiver = address(this);
            if (
                (tokenOutIndex == nTokens - 1 && !isCyclical)
                    || (isCyclical && tokenOutIndex == 0)
            ) {
                swapReceiver = receiver;
            }

            uint256 currentAmountOut = _callSwapOnExecutor(
                executor,
                currentAmountIn,
                protocolData,
                tokenInIndex == 0,
                true,
                swapReceiver
            );
            // Checks if the output token is the same as the input token
            if (tokenOutIndex == 0) {
                cyclicSwapAmountOut += currentAmountOut;
            } else {
                amounts[tokenOutIndex] += currentAmountOut;
            }
            remainingAmounts[tokenOutIndex] += currentAmountOut;
            remainingAmounts[tokenInIndex] -= currentAmountIn;
        }
        // For cyclic routes the output token is at index 0; for regular routes
        // it is at the last index (nTokens - 1).
        return isCyclical ? cyclicSwapAmountOut : amounts[nTokens - 1];
    }

    /**
     * @dev Executes sequential swaps as defined by the provided swap graph.
     *
     * @param amountIn The initial amount of the sell token to be swapped.
     * @param swaps_ Encoded swap graph data containing the details of each swap operation.
     * @param finalReceiver Address of the receiver of the last swap.
     *
     * @return calculatedAmount The total amount of the buy token obtained after all swaps have been executed.
     */
    function _sequentialSwap(
        uint256 amountIn,
        bytes calldata swaps_,
        address finalReceiver
    ) internal returns (uint256 calculatedAmount) {
        calculatedAmount = amountIn;
        uint256 swapCount = swaps_.size();
        bytes calldata remainingSwaps = swaps_;

        for (uint256 i = 0; i < swapCount; i++) {
            bytes calldata currentSwap;
            (currentSwap, remainingSwaps) = remainingSwaps.next();

            (address executor, bytes calldata protocolData) =
                currentSwap.decodeSequentialSwap();

            address receiver;
            bool isLastSwap = (i == swapCount - 1);

            if (isLastSwap) {
                receiver = finalReceiver;
            } else {
                bytes calldata nextSwap;
                // slither-disable-next-line unused-return This only peeks at the next swap; the loop advances remainingSwaps itself.
                (nextSwap,) = remainingSwaps.next();
                (address nextExecutor, bytes calldata nextProtocolData) =
                    nextSwap.decodeSequentialSwap();
                receiver =
                    _callFundsExpectedAddress(nextExecutor, nextProtocolData);
            }

            calculatedAmount = _callSwapOnExecutor(
                executor,
                calculatedAmount,
                protocolData,
                i == 0, // isFirstSwap
                false,
                receiver
            );
        }
    }

    /**
     * @dev We use the fallback function to allow flexibility on callback.
     */
    fallback(bytes calldata data)
        external
        whenNotPaused
        returns (bytes memory)
    {
        return _callHandleCallbackOnExecutor(data, msg.sender);
    }

    /**
     * @dev Pauses the contract. `withdraw` stays open, so users can always
     * take out their vault balances.
     */
    function pause() external onlyRole(PAUSER_ROLE) {
        _pause();
    }

    /**
     * @dev Unpauses the contract
     */
    function unpause() external onlyRole(UNPAUSER_ROLE) {
        _unpause();
    }

    /**
     * @dev Entrypoint to add approved executor contract addresses. Each
     *  executor can be used once `DELAY_EXECUTOR_ACTIVATION` has passed.
     * @param targets address of the executor contract
     */
    function setExecutors(address[] memory targets)
        external
        onlyRole(EXECUTOR_SETTER_ROLE)
        whenNotPaused
    {
        for (uint256 i = 0; i < targets.length; i++) {
            _setExecutor(targets[i], DELAY_EXECUTOR_ACTIVATION);
        }
    }

    /**
     * @dev Entrypoint to remove an approved executor contract address
     * @param target address of the executor contract
     */
    function removeExecutor(address target)
        external
        onlyRole(EXECUTOR_SETTER_ROLE)
    {
        _removeExecutor(target);
    }

    /**
     * @notice Queues a new fee calculator with a timelock delay.
     * @param feeCalculator The address of the fee calculator contract
     */
    // forge-lint: disable-next-line(missing-zero-check) The code-length check rejects address(0).
    function setFeeCalculator(address feeCalculator)
        external
        onlyRole(ROUTER_FEE_SETTER_ROLE)
        whenNotPaused
    {
        if (feeCalculator.code.length == 0) {
            revert TychoRouter__NotAContract(feeCalculator);
        }

        uint256 expiry = block.timestamp + DELAY_FEE_CALCULATOR_ACTIVATION;

        _pendingFeeCalculator = feeCalculator;
        // forge-lint: disable-next-line(unsafe-typecast) expiry is a timestamp a day ahead, which fits uint48.
        _feeCalculatorActivationTimestamp = uint48(expiry);
        emit FeeCalculatorSet(feeCalculator, expiry);
    }

    /**
     * @dev Returns the current fee calculator address
     */
    function getFeeCalculator() external view returns (address) {
        return _feeCalculator;
    }

    /**
     * @dev Returns the pending fee calculator and activation timestamp
     */
    function getPendingFeeCalculator()
        external
        view
        returns (address, uint256)
    {
        return (_pendingFeeCalculator, _feeCalculatorActivationTimestamp);
    }

    /**
     * @notice Activates the pending fee calculator once the timelock has expired.
     */
    function activateFeeCalculator() external onlyRole(ROUTER_FEE_SETTER_ROLE) {
        uint48 activationTs = _feeCalculatorActivationTimestamp;
        if (activationTs == 0) {
            revert TychoRouter__NoPendingFeeCalculator();
        }
        // forge-lint: disable-next-line(block-timestamp) A one-day timelock is unaffected by seconds of block-time drift.
        if (block.timestamp < activationTs) {
            revert TychoRouter__TimelockNotExpired(
                activationTs, block.timestamp
            );
        }
        address oldCalc = _feeCalculator;
        address pending = _pendingFeeCalculator;
        _feeCalculator = pending;
        _pendingFeeCalculator = address(0);
        _feeCalculatorActivationTimestamp = 0;
        emit FeeCalculatorActivated(oldCalc, pending);
    }

    /**
     * @notice Calculates and takes fees using the FeeCalculator
     * @param feeInput Fee calculation inputs (amounts, tokens, client)
     * @return amountOutAfterFees Amount remaining after fee deductions
     */
    function _takeFees(FeeInput memory feeInput)
        internal
        returns (uint256 amountOutAfterFees)
    {
        FeeRecipient[] memory fees =
            IFeeCalculator(_feeCalculator).calculateFee(feeInput);

        uint256 totalFees = 0;
        for (uint256 i = 0; i < fees.length; i++) {
            totalFees += fees[i].feeAmount;
        }
        if (totalFees > feeInput.actualAmountOut) {
            revert TychoRouter__FeesExceedOutput(
                totalFees, feeInput.actualAmountOut
            );
        }
        amountOutAfterFees = feeInput.actualAmountOut - totalFees;
        if (fees.length > 0) {
            emit FeesTaken(feeInput.tokenOut, fees);
        }

        for (uint256 i = 0; i < fees.length; i++) {
            if (fees[i].feeAmount > 0) {
                _transferFee(
                    feeInput.tokenOut, fees[i].recipient, fees[i].feeAmount
                );
            }
        }
    }

    /**
     * @dev Sends a fee to its recipient. Reverts if the recipient is
     *      address(0) or the transfer fails.
     */
    function _transferFee(address token, address recipient, uint256 amount)
        internal
    {
        if (recipient == address(0)) {
            // forge-lint: disable-next-line(require-revert-in-loop) A fee sent to address(0) would be lost, so the swap fails.
            revert TychoRouter__AddressZero();
        }
        _send(token, recipient, amount);
    }

    /**
     * @dev Allows this contract to receive native token with empty msg.data from contracts
     */
    receive() external payable whenNotPaused {
        require(
            msg.sender.code.length != 0, TychoRouter__NotAContract(msg.sender)
        );
    }

    /**
     * @dev Reverts unless `msg.value` equals `amountIn` for native ETH input,
     *      and is zero for any other input. The Permit2 entry points are not
     *      payable, so they reject native ETH input.
     */
    function _validateMsgValue(address tokenIn, uint256 amountIn)
        internal
        view
    {
        uint256 expectedMsgValue = tokenIn == ETH_ADDRESS ? amountIn : 0;
        if (msg.value != expectedMsgValue) {
            revert TychoRouter__InvalidMsgValue(msg.value, expectedMsgValue);
        }
    }

    /**
     * @notice Marks nonces of the caller as used, so that no client fee
     *         authorization signed with one of them can execute.
     * @dev Works while the router is paused. Sets bits only, and only for
     *      the caller.
     * @param wordPos The bitmap word, equal to `nonce >> 8`.
     * @param mask The bits to set in that word; bit `nonce & 0xff` stands
     *        for `nonce`.
     */
    function invalidateClientFeeNonces(uint248 wordPos, uint256 mask) external {
        clientFeeNonceBitmap[msg.sender][wordPos] |= mask;
        emit ClientFeeNoncesInvalidated(msg.sender, wordPos, mask);
    }

    /**
     * @dev Marks a client fee nonce as used and reverts when it already was.
     *      Same unordered bitmap as Permit2: the write comes before the
     *      check, and the revert undoes the write.
     * @param client The clientFeeReceiver that owns the nonce.
     * @param nonce The nonce to use.
     */
    function _useClientFeeNonce(address client, uint256 nonce) internal {
        // forge-lint: disable-next-line(unsafe-typecast) nonce >> 8 fits in 248 bits.
        uint248 wordPos = uint248(nonce >> 8);
        // forge-lint: disable-next-line(unsafe-typecast) The low 8 bits of the nonce select the bit.
        uint256 bit = 1 << uint8(nonce);
        uint256 flipped = clientFeeNonceBitmap[client][wordPos] ^= bit;

        if (flipped & bit == 0) {
            revert TychoRouter__InvalidClientFeeNonce(client, nonce);
        }
    }

    /**
     * @dev Verifies the client's EIP-712 signature over the fee parameters,
     *      the core swap parameters, and the encoded swap routing bytes, and
     *      uses the signed nonce, so that one authorization pays for at most
     *      one swap. A revert later in the swap frees the nonce again.
     *      When clientFeeReceiver is address(0), no signature is required and
     *      every other field must be zero or empty.
     *      An EOA receiver signs with ECDSA; a contract receiver validates the
     *      signature itself through ERC-1271. Contract signatures are
     *      revocable, so a signature that verifies in one block may stop
     *      verifying in the next.
     * @param p The client fee parameters including the signature to verify.
     * @param amountIn The input token amount.
     * @param tokenIn The input token address.
     * @param tokenOut The output token address.
     * @param expectedAmountOut The quoted output amount.
     * @param minAmountOut The minimum acceptable output amount.
     * @param receiver The address to receive the output tokens.
     * @param swapData The encoded swap routing data.
     */
    function _verifyAndConsumeClientAuthorization(
        ClientFeeParams calldata p,
        uint256 amountIn,
        address tokenIn,
        address tokenOut,
        uint256 expectedAmountOut,
        uint256 minAmountOut,
        address receiver,
        bytes calldata swapData
    ) internal {
        if (p.clientFeeReceiver == address(0)) {
            if (
                p.clientFeeBps > 0 || p.nonce > 0 || p.deadline > 0
                    || p.clientSignature.length > 0
            ) {
                revert TychoRouter__AddressZero();
            }
            return;
        }
        // forge-lint: disable-next-line(block-timestamp) A signed deadline expires to the second; seconds of block-time drift are harmless.
        if (block.timestamp > p.deadline) {
            revert TychoRouter__ExpiredClientSignature(
                p.deadline, block.timestamp
            );
        }
        _useClientFeeNonce(p.clientFeeReceiver, p.nonce);
        bytes32 digest = _hashTypedDataV4(
            keccak256(
                abi.encode(
                    CLIENT_FEE_TYPEHASH,
                    p.clientFeeBps,
                    p.clientFeeReceiver,
                    p.nonce,
                    p.deadline,
                    amountIn,
                    tokenIn,
                    tokenOut,
                    expectedAmountOut,
                    minAmountOut,
                    receiver,
                    keccak256(swapData)
                )
            )
        );
        // ECDSA runs before ERC-1271 so that an EOA carrying delegated code
        // (EIP-7702) keeps signing with its own key. tryRecover's third return
        // value only describes the error, which err already reports.
        // slither-disable-next-line unused-return tryRecover's third return value only describes the error, which err already reports.
        (address recovered, ECDSA.RecoverError err,) =
            ECDSA.tryRecoverCalldata(digest, p.clientSignature);
        if (
            err == ECDSA.RecoverError.NoError
                && recovered == p.clientFeeReceiver
        ) {
            return;
        }
        // A contract receiver validates the digest itself
        if (!SignatureChecker.isValidERC1271SignatureNowCalldata(
                p.clientFeeReceiver, digest, p.clientSignature
            )) {
            revert TychoRouter__InvalidClientSignature();
        }
    }
}
