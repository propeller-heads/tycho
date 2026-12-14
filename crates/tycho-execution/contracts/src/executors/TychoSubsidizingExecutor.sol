// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {TransientSlot} from "@openzeppelin/contracts/utils/TransientSlot.sol";
import {LowLevelCall} from "@openzeppelin/contracts/utils/LowLevelCall.sol";
import {IExecutor} from "@interfaces/IExecutor.sol";
import {ISubsidyPayer, Subsidy} from "@interfaces/ISubsidyPayer.sol";
import {CURRENTLY_SWAPPING_EXECUTOR_SLOT, Dispatcher} from "../Dispatcher.sol";
import {TransferManager} from "../TransferManager.sol";

error TychoSubsidizingExecutor__InvalidDataLength();
error TychoSubsidizingExecutor__NonContractPayer();
error TychoSubsidizingExecutor__UnapprovedInnerExecutor(address executor);

/**
 * @title TychoSubsidizingExecutor
 * @notice Runs a hop through an inner executor the router approved, then asks
 *         the subsidy payer to pay a signed subsidy in the hop's output token
 *         to where the Dispatcher measures the hop's output.
 * @dev Swap data:
 *      [boundTo: 20][amount: 32][minAmountIn: 32][nonce: 32][deadline: 6]
 *      [signature: 65][innerExecutor: 20][innerData: ...]
 *
 *      The Dispatcher counts the subsidy as hop output, so fees, slippage
 *      capture, `minAmountOut` and later hops treat it like any other output.
 *      A quote's `expectedAmountOut` must include the subsidy, or positive
 *      slippage capture takes it.
 *
 *      The payer holds the budget, the signer and the nonces. This executor
 *      runs by delegatecall in the router, so it writes no storage, and a
 *      payment from tokens the router already holds would not raise the
 *      balance the Dispatcher measures.
 */
contract TychoSubsidizingExecutor is IExecutor {
    // One directive per slot type: Slither 0.11.6 can fail to analyse a
    // contract that uses `using TransientSlot for *`.
    using TransientSlot for TransientSlot.AddressSlot;
    ISubsidyPayer public immutable payer;
    address private immutable _self;

    /// @notice Emitted from the router's address, since the router
    ///         delegatecalls swap.
    event SubsidyPayerReverted(uint256 indexed nonce, bytes reason);

    constructor(ISubsidyPayer payer_) {
        if (address(payer_).code.length == 0) {
            revert TychoSubsidizingExecutor__NonContractPayer();
        }
        payer = payer_;
        _self = address(this);
    }

    function swap(uint256 amountIn, bytes calldata data, address receiver)
        external
        payable
    {
        (IExecutor inner, bytes calldata innerData) = _decodeInner(data);
        _checkInnerExecutorApproval(address(inner), address(this));
        // slither-disable-next-line unused-return Only tokenOut and outputToRouter decide where the subsidy is paid.
        (,,, address tokenOut, bool outputToRouter) =
            inner.getTransferData(innerData);

        // The router's fallback sends pool callbacks to the executor in this
        // slot, so callbacks during the inner swap reach the inner executor.
        CURRENTLY_SWAPPING_EXECUTOR_SLOT.tstore(address(inner));

        // The router approved the inner executor, and the Dispatcher sets
        // receiver.
        if (!LowLevelCall.delegatecallNoReturn(
                address(inner),
                abi.encodeCall(IExecutor.swap, (amountIn, innerData, receiver))
            )) {
            LowLevelCall.bubbleRevert();
        }

        // The payer calls out to `subsidyReceiver`; nothing may reach the inner
        // executor through the router's fallback from there.
        CURRENTLY_SWAPPING_EXECUTOR_SLOT.tstore(address(0));

        // Must equal the Dispatcher's measureAt in _callSwapOnExecutor, so the
        // Dispatcher counts the subsidy as hop output.
        address subsidyReceiver = outputToRouter ? address(this) : receiver;
        _addSubsidy(data, tokenOut, amountIn, subsidyReceiver);
    }

    function getTransferData(bytes calldata data)
        external
        view
        returns (
            TransferManager.TransferType transferType,
            address receiver,
            address tokenIn,
            address tokenOut,
            bool outputToRouter
        )
    {
        (IExecutor inner, bytes calldata innerData) = _decodeInner(data);
        _checkInnerExecutorApproval(address(inner), msg.sender);
        (transferType, receiver, tokenIn, tokenOut, outputToRouter) =
            inner.getTransferData(innerData);
        // The inner executor names its caller, this contract, to mean the
        // router.
        if (receiver == address(this)) receiver = msg.sender;
    }

    function fundsExpectedAddress(bytes calldata data)
        external
        view
        returns (address receiver)
    {
        (IExecutor inner, bytes calldata innerData) = _decodeInner(data);
        _checkInnerExecutorApproval(address(inner), msg.sender);
        receiver = inner.fundsExpectedAddress(innerData);
        // The inner executor names its caller, this contract, to mean the
        // router.
        if (receiver == address(this)) receiver = msg.sender;
    }

    /// @dev Asks the payer to pay the subsidy encoded in `data` to `receiver`.
    ///      A payer revert emits SubsidyPayerReverted instead of reverting the
    ///      swap; the payer emits SubsidyPaid and SubsidySkipped. Return data
    ///      that does not decode as a bool reverts the swap.
    function _addSubsidy(
        bytes calldata data,
        address token,
        uint256 amountIn,
        address receiver
    ) internal {
        Subsidy memory subsidy = Subsidy({
            boundTo: address(bytes20(data[0:20])),
            token: token,
            amount: uint256(bytes32(data[20:52])),
            minAmountIn: uint256(bytes32(data[52:84])),
            innerSwapHash: keccak256(data[187:]),
            nonce: uint256(bytes32(data[84:116])),
            deadline: uint48(bytes6(data[116:122]))
        });
        // msg.sender is the router's caller: the router delegatecalls swap.
        // The payer only matches it against the signed boundTo; the subsidy
        // goes to receiver.
        // slither-disable-next-line unused-return A skipped subsidy is not an error: the payer emits SubsidySkipped and the swap fills.
        try payer.pay(subsidy, amountIn, msg.sender, receiver, data[122:187]) {}
        catch (bytes memory reason) {
            // slither-disable-next-line reentrancy-events Reentrancy cannot happen: every router entry point is nonReentrant.
            emit SubsidyPayerReverted(subsidy.nonce, reason);
        }
    }

    function _decodeInner(bytes calldata data)
        internal
        pure
        returns (IExecutor inner, bytes calldata innerData)
    {
        if (data.length < 207) {
            revert TychoSubsidizingExecutor__InvalidDataLength();
        }
        inner = IExecutor(address(bytes20(data[187:207])));
        innerData = data[207:];
    }

    /// @dev Reverts unless `router` approved `inner`, its timelock passed, and
    ///      `inner` is not this contract.
    function _checkInnerExecutorApproval(address inner, address router)
        internal
        view
    {
        uint256 activation =
            Dispatcher(router).executorsActivationTimestamp(inner);
        if (activation == 0 || inner == _self) {
            revert TychoSubsidizingExecutor__UnapprovedInnerExecutor(inner);
        }
        // forge-lint: disable-next-line(block-timestamp) A one-day timelock is unaffected by seconds of block-time drift.
        if (block.timestamp < activation) {
            revert TychoSubsidizingExecutor__UnapprovedInnerExecutor(inner);
        }
    }
}
