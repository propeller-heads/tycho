// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {SafeTransferLib} from "@solady/utils/SafeTransferLib.sol";
import {AccessControl} from "@openzeppelin/contracts/access/AccessControl.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {
    SafeERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {Address} from "@openzeppelin/contracts/utils/Address.sol";
import {Pausable} from "@openzeppelin/contracts/utils/Pausable.sol";
import {EIP712} from "@openzeppelin/contracts/utils/cryptography/EIP712.sol";
import {ECDSA} from "@openzeppelin/contracts/utils/cryptography/ECDSA.sol";
import {ISubsidyPayer, Subsidy} from "@interfaces/ISubsidyPayer.sol";
import {ISwapForwarder} from "@interfaces/ISwapForwarder.sol";
import {ETH_ADDRESS} from "../lib/NativeETH.sol";

error SubsidyPayer__NotRouter();
error SubsidyPayer__AddressZero();

/**
 * @title SubsidyPayer
 * @notice Holds the subsidy budget and pays one signed subsidy per nonce.
 * @dev Only TychoRouterV3 may call `pay`, and `pay` never reverts for it.
 *      Each skip emits `SubsidySkipped` and returns false, so the swap fills
 *      as it would without the subsidy.
 *
 *      No address holds `DEFAULT_ADMIN_ROLE`. Every role administers itself
 *      except `PAUSER_ROLE`, which `PAUSER_ADMIN_ROLE` administers. Pauser keys
 *      are hot, so a leaked one must not be able to revoke the other pausers.
 */
contract SubsidyPayer is ISubsidyPayer, AccessControl, Pausable, EIP712 {
    using SafeERC20 for IERC20;

    struct Roles {
        address signerSetter;
        address budgetManager;
        address routerSetter;
        address pauserAdmin;
        address unpauser;
        address[] pausers;
    }

    // Gates `setSigner` and `invalidateNonces`
    bytes32 public constant SIGNER_SETTER_ROLE =
        keccak256("SIGNER_SETTER_ROLE");
    // Gates `withdraw`
    bytes32 public constant BUDGET_ROLE = keccak256("BUDGET_ROLE");
    // Gates `setRouter` and `setForwarder`
    bytes32 public constant ROUTER_SETTER_ROLE =
        keccak256("ROUTER_SETTER_ROLE");
    // Gates `unpause`
    bytes32 public constant UNPAUSER_ROLE = keccak256("UNPAUSER_ROLE");
    // Grants and revokes `PAUSER_ROLE`
    bytes32 public constant PAUSER_ADMIN_ROLE = keccak256("PAUSER_ADMIN_ROLE");
    // Gates `pause`
    bytes32 public constant PAUSER_ROLE = keccak256("PAUSER_ROLE");

    bytes32 public constant SUBSIDY_TYPEHASH = keccak256(
        "Subsidy(address boundTo,address token,uint256 amount,"
        "uint256 minAmountIn,bytes32 innerSwapHash,uint256 nonce,"
        "uint256 deadline)"
    );

    // Gas forwarded with a native ETH subsidy, on top of the 2300 the EVM
    // adds to a call with value. On a mainnet fork with cold state,
    // receiving ETH costs a Safe (1.3.0 and 1.4.1, plain and L2) 4029 gas and
    // a Coinbase Smart Wallet 2507. The cap stops a gas-burning receiver from
    // running the swap out of gas.
    uint256 private constant _ETH_TRANSFER_GAS = 20_000;

    // The only address allowed to call `pay`. Changes with `setRouter` when
    // the router is redeployed, so the payer and its executor carry over.
    address public router;
    address public signer;

    // Unordered nonces: word `nonce >> 8`, bit `nonce & 0xff`
    mapping(uint256 => uint256) private _nonceBitmap;

    // Contracts trusted to report the sender of the swap they send to the
    // router, through `ISwapForwarder.swapSender`
    mapping(address => bool) public isForwarder;

    event SignerUpdated(address indexed oldSigner, address indexed newSigner);
    event RouterUpdated(address indexed oldRouter, address indexed newRouter);
    event ForwarderUpdated(address indexed forwarder, bool trusted);
    event NoncesInvalidated(uint256 indexed word, uint256 mask);
    event Withdrawal(
        address indexed token, uint256 amount, address indexed receiver
    );

    /**
     * @param router_ The initial `router`, the only address allowed to call
     *        `pay`
     * @param signer_ The initial `signer`, whose signatures `pay` accepts
     * @param roles Initial holder of each role
     */
    constructor(address router_, address signer_, Roles memory roles)
        EIP712("TychoSubsidyPayer", "1")
    {
        if (
            router_ == address(0) || signer_ == address(0)
                || roles.signerSetter == address(0)
                || roles.budgetManager == address(0)
                || roles.routerSetter == address(0)
                || roles.pauserAdmin == address(0)
                || roles.unpauser == address(0)
        ) {
            revert SubsidyPayer__AddressZero();
        }
        router = router_;
        emit RouterUpdated(address(0), router_);
        signer = signer_;
        emit SignerUpdated(address(0), signer_);

        _setRoleAdmin(SIGNER_SETTER_ROLE, SIGNER_SETTER_ROLE);
        _setRoleAdmin(BUDGET_ROLE, BUDGET_ROLE);
        _setRoleAdmin(ROUTER_SETTER_ROLE, ROUTER_SETTER_ROLE);
        _setRoleAdmin(UNPAUSER_ROLE, UNPAUSER_ROLE);
        _setRoleAdmin(PAUSER_ADMIN_ROLE, PAUSER_ADMIN_ROLE);
        _setRoleAdmin(PAUSER_ROLE, PAUSER_ADMIN_ROLE);

        _grantRole(SIGNER_SETTER_ROLE, roles.signerSetter);
        _grantRole(BUDGET_ROLE, roles.budgetManager);
        _grantRole(ROUTER_SETTER_ROLE, roles.routerSetter);
        _grantRole(UNPAUSER_ROLE, roles.unpauser);
        _grantRole(PAUSER_ADMIN_ROLE, roles.pauserAdmin);
        for (uint256 i = 0; i < roles.pausers.length; i++) {
            if (roles.pausers[i] == address(0)) {
                // forge-lint: disable-next-line(require-revert-in-loop) Deployment fails on a zero pauser, as on any other zero role.
                revert SubsidyPayer__AddressZero();
            }
            _grantRole(PAUSER_ROLE, roles.pausers[i]);
        }
    }

    /// @notice Funds the native ETH budget.
    receive() external payable {}

    /// @inheritdoc ISubsidyPayer
    function pay(
        Subsidy calldata subsidy,
        uint256 hopAmountIn,
        address routerMsgSender,
        address to,
        bytes calldata signature
    ) external returns (bool paid) {
        if (msg.sender != router) revert SubsidyPayer__NotRouter();

        uint256 nonce = subsidy.nonce;
        SkipReason reason =
            _skipReason(subsidy, hopAmountIn, routerMsgSender, signature);
        if (reason != SkipReason.None) {
            emit SubsidySkipped(nonce, reason);
            return false;
        }

        // Mark the nonce used before the transfer, so a receiver that
        // re-enters the router cannot claim it twice
        (uint256 word, uint256 bit) = _nonceBit(nonce);
        _nonceBitmap[word] |= bit;
        if (!_transfer(subsidy.token, to, subsidy.amount)) {
            _nonceBitmap[word] &= ~bit;
            emit SubsidySkipped(nonce, SkipReason.TransferFailed);
            return false;
        }
        // Emitted after the transfer on purpose: only then is it paid. A
        // re-entering receiver cannot pay twice, because the nonce is
        // marked first and only the nonReentrant router can call `pay`.
        // slither-disable-next-line reentrancy-events The event follows the transfer on purpose, see above.
        emit SubsidyPaid(
            nonce, subsidy.boundTo, to, subsidy.token, subsidy.amount
        );
        return true;
    }

    /**
     * @notice Replaces `signer`. Reverts on the zero address; pause the
     *         contract to stop subsidies.
     */
    function setSigner(address newSigner)
        external
        onlyRole(SIGNER_SETTER_ROLE)
    {
        if (newSigner == address(0)) {
            revert SubsidyPayer__AddressZero();
        }
        emit SignerUpdated(signer, newSigner);
        signer = newSigner;
    }

    /// @notice Sets the router allowed to call `pay`, for a router redeploy.
    function setRouter(address newRouter)
        external
        onlyRole(ROUTER_SETTER_ROLE)
    {
        if (newRouter == address(0)) {
            revert SubsidyPayer__AddressZero();
        }
        emit RouterUpdated(router, newRouter);
        router = newRouter;
    }

    /**
     * @notice Trusts or distrusts `forwarder` to report the sender of the
     *         swap it sends to the router. A trusted forwarder decides who
     *         earns the subsidies of the swaps it sends, so trust only a
     *         contract that reports its own caller.
     */
    function setForwarder(address forwarder, bool trusted)
        external
        onlyRole(ROUTER_SETTER_ROLE)
    {
        if (forwarder == address(0)) {
            revert SubsidyPayer__AddressZero();
        }
        isForwarder[forwarder] = trusted;
        emit ForwarderUpdated(forwarder, trusted);
    }

    /// @notice Sends `amount` of `token` from the budget to `to`. Use
    ///         ETH_ADDRESS for native ETH.
    function withdraw(address token, address to, uint256 amount)
        external
        onlyRole(BUDGET_ROLE)
    {
        if (to == address(0)) revert SubsidyPayer__AddressZero();
        emit Withdrawal(token, amount, to);
        if (token == ETH_ADDRESS) {
            // forge-lint: disable-next-line(arbitrary-send-eth) Only BUDGET_ROLE withdraws, to the recipient it names.
            Address.sendValue(payable(to), amount);
        } else {
            IERC20(token).safeTransfer(to, amount);
        }
    }

    /**
     * @notice Marks nonces used, cancelling signatures that leaked but have
     *         not been paid yet.
     * @param word The bitmap word, `nonce >> 8`
     * @param mask The bits to set, `1 << (nonce & 0xff)` for each nonce
     */
    function invalidateNonces(uint256 word, uint256 mask)
        external
        onlyRole(SIGNER_SETTER_ROLE)
    {
        _nonceBitmap[word] |= mask;
        emit NoncesInvalidated(word, mask);
    }

    function pause() external onlyRole(PAUSER_ROLE) {
        _pause();
    }

    function unpause() external onlyRole(UNPAUSER_ROLE) {
        _unpause();
    }

    function isNonceUsed(uint256 nonce) public view returns (bool) {
        (uint256 word, uint256 bit) = _nonceBit(nonce);
        return _nonceBitmap[word] & bit != 0;
    }

    function _nonceBit(uint256 nonce)
        private
        pure
        returns (uint256 word, uint256 bit)
    {
        word = nonce >> 8;
        bit = 1 << (nonce & 0xff);
    }

    /**
     * @dev Returns the `SkipReason` of the first check `subsidy` fails, or
     *      `None` when it can be paid.
     */
    function _skipReason(
        Subsidy calldata subsidy,
        uint256 hopAmountIn,
        address routerMsgSender,
        bytes calldata signature
    ) private view returns (SkipReason) {
        // Checks `paused()` instead of using `whenNotPaused`, which reverts:
        // a pause must only skip the subsidy, so swaps still fill without it
        // and pausing never disrupts swap flow
        if (paused()) {
            return SkipReason.Paused;
        }
        // forge-lint: disable-next-line(block-timestamp) A signed deadline expires to the second; seconds of block-time drift are harmless.
        if (block.timestamp > subsidy.deadline) {
            return SkipReason.Expired;
        }
        if (!_isSignedBySigner(subsidy, signature)) {
            return SkipReason.InvalidSignature;
        }
        // Pays only when the quoted sender (`boundTo`) is sending this swap:
        // - `routerMsgSender` is whoever called the router, not the router
        //   itself. The subsidy executor runs by delegatecall, so it passes
        //   the router's own msg.sender, and only the router may call `pay`:
        //   no caller can set it. It covers EOAs, smart wallets and
        //   integrator contracts that call the router directly.
        // - `tx.origin` covers a user EOA that calls the router through an
        //   integrator contract, so the router's caller is the integrator.
        // - A trusted forwarder's `swapSender` covers any sender, EOA or
        //   contract, that calls the router through the forwarder.
        // A copied signature sent by anyone else matches none of them and is
        // skipped without using the nonce.
        // tx.origin only decides who earns the subsidy; it guards no funds.
        bool sentByOrigin = subsidy.boundTo == tx.origin;
        if (
            subsidy.boundTo != routerMsgSender && !sentByOrigin
                && !_isForwardedFor(routerMsgSender, subsidy.boundTo)
        ) {
            return SkipReason.CallerMismatch;
        }
        if (hopAmountIn < subsidy.minAmountIn) {
            return SkipReason.BelowMinAmountIn;
        }
        if (isNonceUsed(subsidy.nonce)) return SkipReason.NonceUsed;
        if (_balanceOf(subsidy.token) < subsidy.amount) {
            return SkipReason.InsufficientBalance;
        }
        return SkipReason.None;
    }

    /// @dev Whether `forwarder` is trusted and reports `boundTo` as the sender
    ///      of the swap it sends. False when the call reverts or returns fewer
    ///      than 32 bytes, so `pay` skips instead of reverting.
    function _isForwardedFor(address forwarder, address boundTo)
        private
        view
        returns (bool)
    {
        if (!isForwarder[forwarder]) return false;
        bytes memory call = abi.encodeCall(ISwapForwarder.swapSender, ());
        // forge-lint: disable-next-line(low-level-calls) A low-level call, so malformed return data skips the subsidy instead of reverting the swap.
        (bool ok, bytes memory sender) = forwarder.staticcall(call);
        return ok && sender.length >= 32
            && abi.decode(sender, (uint256)) == uint256(uint160(boundTo));
    }

    function _isSignedBySigner(
        Subsidy calldata subsidy,
        bytes calldata signature
    ) private view returns (bool) {
        // Every Subsidy field is static, so `abi.encode` lays them out in
        // order, as EIP-712 `encodeData` requires
        bytes32 structHash = keccak256(abi.encode(SUBSIDY_TYPEHASH, subsidy));
        // slither-disable-next-line unused-return The third return value only adds detail to err, and err alone decides.
        (address recovered, ECDSA.RecoverError err,) =
            ECDSA.tryRecoverCalldata(_hashTypedDataV4(structHash), signature);
        return err == ECDSA.RecoverError.NoError && recovered == signer;
    }

    /// @dev Returns zero when `token` has no code, or its `balanceOf` reverts
    ///      or returns fewer than 32 bytes, so `pay` skips instead of
    ///      reverting.
    function _balanceOf(address token)
        private
        view
        returns (uint256 tokenBalance)
    {
        if (token == ETH_ADDRESS) return address(this).balance;
        return SafeTransferLib.balanceOf(token, address(this));
    }

    /// @dev Sends `amount` of `token` to `to`; returns false instead of
    ///      reverting on failure.
    function _transfer(address token, address to, uint256 amount)
        private
        returns (bool success)
    {
        if (token != ETH_ADDRESS) {
            return IERC20(token).trySafeTransfer(to, amount);
        }
        // The gas cap means a receiver that reverts, burns gas or returns a
        // huge payload only loses its subsidy: it cannot spend more than the
        // cap, which also bounds the return data copied back
        // (testPayEthFailingReceiver measures that copy).
        // forge-lint: disable-next-line(arbitrary-send-eth, low-level-calls, return-bomb) Only the router calls pay, and `to` is where it measures the hop's output.
        (success,) = to.call{value: amount, gas: _ETH_TRANSFER_GAS}("");
    }
}
