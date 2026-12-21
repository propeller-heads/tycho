// SPDX-License-Identifier: AGPL-3.0-or-later
pragma solidity ^0.8.13;

import {BalanceLens} from "./BalanceLens.sol";

/// @dev Ekubo's `IExposedStorage`: the calldata after the selector is one
/// 32-byte slot per word, and the return data is their values, concatenated.
interface IExposedStorage {
    function sload() external view;
}

/// @title EkuboV3LimitOrdersBalances
/// @notice For a band of an Ekubo v3 LimitOrders book: what its levels sell
/// of each token. Asks sell token0 and bids sell token1, and a level sells
/// what takers have not filled of its head cohort plus the size of the cohort
/// queued behind it.
/// @notice Core holds the tokens of every book in one saved balance of the
/// LimitOrders contract, together with the proceeds makers have not
/// collected, so no token balance is a band's. The lens reads the sizes from
/// the contract's own accounting.
/// @dev Reads the LimitOrders contract named by the component's
/// `limit_orders` attribute through its `sload`, at the slots of
/// `LimitOrdersStorageLayout`: the head word of the level with index
/// `level + LEVEL_INDEX_OFFSET` on side `s` (0 asks, 1 bids) is at
/// `bookId + LEVELS_OFFSET + (s << 25) + (index << 1)`, with `remaining` in
/// its low 112 bits, and the queued size is the next slot. Expects the
/// tokens to be the book's two, the `min_level` and `max_level` attributes as
/// big-endian `int32`, and the id to be
/// `keccak256(abi.encode(limitOrders, token0, token1, word))` for the bitmap
/// word the levels are in.
/// @dev Cost: one call that reads four cold slots per level, about 2.8M gas
/// for a band of 256 levels (`testGasOfAFullBand`).
contract EkuboV3LimitOrdersBalances is BalanceLens {
    /// @notice `LimitOrdersStorageLayout.LEVELS_OFFSET`.
    uint256 private constant LEVELS_OFFSET =
        0xb82294549807ef52c6f5b5760b8d737ceb017955058f25534976edb072b412ef;
    /// @notice `LimitOrdersStorageLayout.LEVEL_INDEX_OFFSET`.
    int256 private constant LEVEL_INDEX_OFFSET = 0x800000;
    /// @notice `MIN_LEVEL` and `MAX_LEVEL` of `math/levels.sol`.
    int256 private constant MIN_LEVEL = -887228;
    int256 private constant MAX_LEVEL = 887228;
    /// @notice The bits of a head word that hold `remaining`
    /// (`types/levelHead.sol`).
    uint256 private constant REMAINING_MASK = (1 << 112) - 1;

    /// @notice The component does not have exactly two tokens.
    error EkuboV3LimitOrdersBalances__NotTwoTokens(uint256 count);

    /// @notice A level attribute is not a 4-byte `int32`.
    error EkuboV3LimitOrdersBalances__NotALevel(bytes value);

    /// @notice The levels are not a window of one bitmap word within the
    /// contract's range.
    error EkuboV3LimitOrdersBalances__InvalidWindow(
        int256 minLevel, int256 maxLevel
    );

    /// @notice The id is not the one the contract, the tokens and the levels
    /// give, `expected`.
    error EkuboV3LimitOrdersBalances__NotTheBand(bytes id, bytes32 expected);

    /// @notice The contract's `sload` failed or returned `returned` bytes for
    /// `slots` slots.
    error EkuboV3LimitOrdersBalances__StorageReadFailed(
        uint256 slots, uint256 returned
    );

    function balances(
        bytes calldata id,
        address[] calldata tokens,
        Attribute[] calldata attributes
    ) external view returns (uint256[] memory amounts) {
        if (tokens.length != 2) {
            revert EkuboV3LimitOrdersBalances__NotTwoTokens(tokens.length);
        }
        address limitOrders = toAddress(attribute(attributes, "limit_orders"));
        int256 minLevel = toLevel(attribute(attributes, "min_level"));
        int256 maxLevel = toLevel(attribute(attributes, "max_level"));
        if (minLevel > maxLevel || minLevel < MIN_LEVEL || maxLevel > MAX_LEVEL)
        {
            revert EkuboV3LimitOrdersBalances__InvalidWindow(minLevel, maxLevel);
        }
        // Both are positive: MIN_LEVEL is above -LEVEL_INDEX_OFFSET.
        uint256 firstIndex = uint256(minLevel + LEVEL_INDEX_OFFSET);
        uint256 lastIndex = uint256(maxLevel + LEVEL_INDEX_OFFSET);
        if (firstIndex >> 8 != lastIndex >> 8) {
            revert EkuboV3LimitOrdersBalances__InvalidWindow(minLevel, maxLevel);
        }

        // A book orders its tokens by address: token0 is the lower.
        bool firstIsToken0 = tokens[0] < tokens[1];
        address token0 = firstIsToken0 ? tokens[0] : tokens[1];
        address token1 = firstIsToken0 ? tokens[1] : tokens[0];
        bytes32 band =
            keccak256(abi.encode(limitOrders, token0, token1, firstIndex >> 8));
        if (id.length != 32 || bytes32(id) != band) {
            revert EkuboV3LimitOrdersBalances__NotTheBand(id, band);
        }

        (uint256 asks, uint256 bids) = sizes(
            limitOrders,
            uint256(keccak256(abi.encode(token0, token1))),
            firstIndex,
            lastIndex
        );
        amounts = new uint256[](2);
        amounts[0] = firstIsToken0 ? asks : bids;
        amounts[1] = firstIsToken0 ? bids : asks;
    }

    /// @notice What the levels with indexes `firstIndex` to `lastIndex` of
    /// the book `bookId` sell on each side: `remaining` of the head cohort
    /// plus the queued size, summed over the levels.
    function sizes(
        address limitOrders,
        uint256 bookId,
        uint256 firstIndex,
        uint256 lastIndex
    ) internal view returns (uint256 asks, uint256 bids) {
        uint256 levels = lastIndex - firstIndex + 1;
        // Per level: the asks' head and queued slots, then the bids'.
        uint256[] memory slots = new uint256[](levels * 4);
        for (uint256 i = 0; i < levels; i++) {
            uint256 head;
            // The layout adds modulo 2^256.
            unchecked {
                head = bookId + LEVELS_OFFSET + ((firstIndex + i) << 1);
                slots[i * 4] = head;
                slots[i * 4 + 1] = head + 1;
                slots[i * 4 + 2] = head + (1 << 25);
                slots[i * 4 + 3] = head + (1 << 25) + 1;
            }
        }
        (bool success, bytes memory returned) = limitOrders.staticcall(
            abi.encodePacked(IExposedStorage.sload.selector, slots)
        );
        if (!success || returned.length != slots.length * 32) {
            revert EkuboV3LimitOrdersBalances__StorageReadFailed(
                slots.length, returned.length
            );
        }
        // The values, with the head of an ABI-encoded array before them.
        uint256[] memory values = abi.decode(
            abi.encodePacked(uint256(32), slots.length, returned), (uint256[])
        );
        for (uint256 i = 0; i < levels; i++) {
            asks += (values[i * 4] & REMAINING_MASK) + values[i * 4 + 1];
            bids += (values[i * 4 + 2] & REMAINING_MASK) + values[i * 4 + 3];
        }
    }

    /// @notice `value` as a level: a 4-byte big-endian `int32`. Reverts with
    /// `EkuboV3LimitOrdersBalances__NotALevel` otherwise.
    function toLevel(bytes calldata value) internal pure returns (int256) {
        if (value.length != 4) {
            revert EkuboV3LimitOrdersBalances__NotALevel(value);
        }
        return int32(uint32(bytes4(value)));
    }
}
