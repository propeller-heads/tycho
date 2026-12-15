// SPDX-License-Identifier: AGPL-3.0-or-later
pragma solidity ^0.8.13;

import {Strings} from "openzeppelin-contracts/contracts/utils/Strings.sol";
import {BalanceLens} from "./BalanceLens.sol";

/// @dev The DollarStore views the lens reads. Reserves, queue depths and
/// position amounts are in normalized 6-decimal units; a token amount is units
/// times the token's scaling factor.
interface IDollarStoreViews {
    function isAssetListed(address asset) external view returns (bool);
    function assetPoolId(address asset) external view returns (uint16);
    function assetScalingFactor(address asset) external view returns (uint64);
    function getReserve(uint16 poolId, address asset)
        external
        view
        returns (uint256);
    function getDlrsReserve(uint16 poolId) external view returns (uint256);
    function getMinDlrsReserve(uint16 poolId) external view returns (uint256);
    function getQueueDepth(address offerAsset, address wantAsset)
        external
        view
        returns (uint256);
    function getQueuePosition(uint256 positionId)
        external
        view
        returns (
            address owner,
            address offerAsset,
            address wantAsset,
            uint256 amount,
            uint256 timestamp,
            uint16 poolId
        );
    function isQueuePositionParked(uint256 positionId)
        external
        view
        returns (bool);
}

/// @title DollarStoreBalances
/// @notice What a DollarStore pair can pay out in each of its tokens: what
/// `getSwapQuote` gives for an unbounded swap of the other token, as the
/// store's `fillableUnits` computes it, without the gates the package's README
/// lists under Balances. That is the escrow of the queue offering the token,
/// which the swap fills first, plus the reserve the swap pays from once it has
/// settled up to `MAX_INLINE_SETTLE` earlier same-direction positions from it.
/// When those positions do not clear, the swap gets the escrow alone. A spoke
/// to hub swap's reserve is capped by the spoke's DLRS reserve above its
/// minimum. Both amounts are 0 while either token is unlisted. Pairs that
/// pay from one reserve each report all of it. The store is the pair's
/// `balance_owner` attribute.
/// @dev The store has no view of a queue's order, so the walk takes position
/// ids from the pair's `q01_head`/`q10_head` and `pos_<id>_next` attributes.
/// It reads everything else from the store: each position's amount, line and
/// parked flag, and the queue's depth once the walk clears it. The lens
/// reverts with `DollarStoreBalances__QueueMismatch` when an id names no
/// position of the queue, and, when the walk clears the queue, with
/// `DollarStoreBalances__QueueDepthMismatch` when the ids leave out positions
/// the store holds.
contract DollarStoreBalances is BalanceLens {
    /// @notice `SwapRouteLib.MAX_INLINE_SETTLE`.
    uint256 private constant MAX_INLINE_SETTLE = 8;

    /// @notice The component does not have exactly two tokens.
    error DollarStoreBalances__NotTwoTokens(uint256 count);

    /// @notice The queue attributes name a position that is not in the
    /// `offer` -> `want` queue.
    error DollarStoreBalances__QueueMismatch(
        address offer, address want, uint256 positionId
    );

    /// @notice The positions the queue attributes name, walked to the end of
    /// the `offer` -> `want` queue, hold `walked` units, but the store reports
    /// `depth`: the attributes leave out positions it holds.
    error DollarStoreBalances__QueueDepthMismatch(
        address offer, address want, uint256 walked, uint256 depth
    );

    function balances(
        bytes calldata,
        address[] calldata tokens,
        Attribute[] calldata attributes
    ) external view returns (uint256[] memory amounts) {
        IDollarStoreViews store = IDollarStoreViews(
            toAddress(attribute(attributes, "balance_owner"))
        );
        if (tokens.length != 2) {
            revert DollarStoreBalances__NotTwoTokens(tokens.length);
        }
        amounts = new uint256[](2);
        if (!store.isAssetListed(tokens[0]) || !store.isAssetListed(tokens[1]))
        {
            return amounts;
        }
        amounts[0] = payable_(store, attributes, tokens[1], tokens[0]);
        amounts[1] = payable_(store, attributes, tokens[0], tokens[1]);
    }

    /// @notice What a swap of `offer` for `want` can be paid, in `want`.
    function payable_(
        IDollarStoreViews store,
        Attribute[] calldata attributes,
        address offer,
        address want
    ) internal view returns (uint256) {
        uint16 wantPool = store.assetPoolId(want);
        uint16 offerPool = store.assetPoolId(offer);
        uint256 reserve = store.getReserve(wantPool, want);
        if (wantPool == 0 && offerPool != 0) {
            uint256 dlrs = store.getDlrsReserve(offerPool);
            uint256 minimum = store.getMinDlrsReserve(offerPool);
            uint256 aboveMinimum = dlrs > minimum ? dlrs - minimum : 0;
            if (aboveMinimum < reserve) {
                reserve = aboveMinimum;
            }
        }
        uint16 line = offerPool != 0 ? offerPool : wantPool;
        reserve =
            afterSameDirection(store, attributes, offer, want, line, reserve);
        uint256 escrow = store.getQueueDepth(want, offer);
        return (reserve + escrow) * store.assetScalingFactor(want);
    }

    /// @notice What is left of `available` once a swap of `offer` for `want`
    /// settles up to `MAX_INLINE_SETTLE` queued `offer` -> `want` positions
    /// from it, or 0 if they do not clear.
    function afterSameDirection(
        IDollarStoreViews store,
        Attribute[] calldata attributes,
        address offer,
        address want,
        uint16 line,
        uint256 available
    ) internal view returns (uint256) {
        // Tokens are named by their place in the sorted pair.
        string memory queue = offer < want ? "q01" : "q10";
        uint256 current =
            toUint(attribute(attributes, string.concat(queue, "_head")));
        uint256 walked;
        for (uint256 n; current != 0 && n < MAX_INLINE_SETTLE; ++n) {
            (, address o, address w, uint256 amount,, uint16 pool) =
                store.getQueuePosition(current);
            if (
                o != offer || w != want || pool != line
                    || store.isQueuePositionParked(current)
            ) {
                revert DollarStoreBalances__QueueMismatch(offer, want, current);
            }
            if (amount > available) {
                return 0;
            }
            available -= amount;
            walked += amount;
            current = toUint(
                attribute(
                    attributes,
                    string.concat("pos_", Strings.toString(current), "_next")
                )
            );
        }
        if (current != 0) {
            return 0;
        }
        uint256 depth = store.getQueueDepth(offer, want);
        if (walked != depth) {
            revert DollarStoreBalances__QueueDepthMismatch(
                offer, want, walked, depth
            );
        }
        return available;
    }
}
