// SPDX-License-Identifier: AGPL-3.0-or-later
pragma solidity ^0.8.13;

import {BalanceLens} from "../balance-lenses/BalanceLens.sol";

/// @dev The DollarStore views the lens reads. Reserves and queue depths are in
/// normalized 6-decimal units; a token amount is units times the token's
/// scaling factor.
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
}

/// @title DollarStoreBalances
/// @notice What a DollarStore pair can pay out in each of its tokens: the
/// reserve a swap of the other token for it pays from, and the escrow of the
/// queue offering it, which such a swap fills first. A spoke to hub swap's
/// reserve is capped by the spoke's DLRS reserve above its minimum. The pause,
/// deposit and feed gates are not applied. Both amounts are 0 while either
/// token is unlisted. Pairs that pay from one reserve each report all of it.
/// The store is the pair's `balance_owner` attribute.
contract DollarStoreBalances is BalanceLens {
    function balances(
        bytes calldata,
        address[] calldata tokens,
        Attribute[] calldata attributes
    ) external view returns (uint256[] memory amounts) {
        IDollarStoreViews store = IDollarStoreViews(
            toAddress(attribute(attributes, "balance_owner"))
        );
        amounts = new uint256[](tokens.length);
        if (
            tokens.length != 2 || !store.isAssetListed(tokens[0])
                || !store.isAssetListed(tokens[1])
        ) {
            return amounts;
        }
        amounts[0] = payable_(store, tokens[1], tokens[0]);
        amounts[1] = payable_(store, tokens[0], tokens[1]);
    }

    /// @notice What a swap of `offer` for `want` can be paid, in `want`.
    function payable_(IDollarStoreViews store, address offer, address want)
        internal
        view
        returns (uint256)
    {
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
        uint256 escrow = store.getQueueDepth(want, offer);
        return (reserve + escrow) * store.assetScalingFactor(want);
    }
}
