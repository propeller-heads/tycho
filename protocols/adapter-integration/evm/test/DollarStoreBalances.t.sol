// SPDX-License-Identifier: AGPL-3.0-or-later
pragma solidity ^0.8.13;

import "forge-std/Test.sol";
import {IBalanceLens} from "src/balance-lenses/IBalanceLens.sol";
import {DollarStoreBalances} from "src/dollarstore/DollarStoreBalances.sol";

/// The balances the package's Readme quotes in its Balances section, read on
/// chain. `ethereum-dollarstore/src/tests.rs`
/// (`balances_match_the_readme_scenarios`) derives the same numbers from the
/// recorded storage.
contract DollarStoreBalancesTest is Test {
    address constant STORE = 0x825e1e13D804816b8ccdA405F1a7B7915461dDc4;
    address constant USDC = 0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48;
    address constant USDS = 0xdC035D45d973E3EC169d2276DDab16f1e407384F;
    address constant USDG = 0xe343167631d89B6Ffc58B88d6b7fB0228795491D;
    address constant PYUSD = 0x6c3ea9036406852006290770BEdFcAbA0e23A0e8;

    DollarStoreBalances lens;

    /// Forks at `blockNumber` and deploys the lens there.
    function at(uint256 blockNumber) internal {
        vm.createSelectFork(vm.rpcUrl("mainnet"), blockNumber);
        lens = new DollarStoreBalances();
    }

    function balances(address a, address b)
        internal
        view
        returns (uint256, uint256)
    {
        address[] memory tokens = new address[](2);
        tokens[0] = a;
        tokens[1] = b;
        IBalanceLens.Attribute[] memory attributes =
            new IBalanceLens.Attribute[](1);
        attributes[0] =
            IBalanceLens.Attribute("balance_owner", abi.encodePacked(STORE));
        uint256[] memory amounts = lens.balances("", tokens, attributes);
        assertEq(amounts.length, 2);
        return (amounts[0], amounts[1]);
    }

    /// Block 26400200: the hub's USDC, uncapped through USDC/USDS and capped
    /// by the USDG spoke's DLRS reserve through USDC/USDG; the USDG spoke's
    /// reserve in both of its pairs; nothing through the PYUSD pairs.
    function testSharedReservesAt26400200() public {
        at(26400200);
        (uint256 usdc, uint256 usds) = balances(USDC, USDS);
        assertEq(usdc, 2_498_271_499_674);
        assertEq(usds, 616_153_959_846e12);
        (uint256 usdcCapped, uint256 usdg) = balances(USDC, USDG);
        assertEq(usdcCapped, 1_109_731_054_239);
        assertEq(usdg, 890_317_625_761);
        (, uint256 usdgToo) = balances(USDS, USDG);
        assertEq(usdgToo, 890_317_625_761);
        (uint256 pyusd, uint256 usdcOfPyusd) = balances(PYUSD, USDC);
        assertEq(pyusd, 0);
        assertEq(usdcOfPyusd, 0);
    }

    /// Block 26299700: 49 USDG of reserve, plus 101 escrowed by a queued
    /// USDG -> USDC position, which only USDC -> USDG swaps fill.
    function testEscrowBelongsToOnePairAt26299700() public {
        at(26299700);
        (, uint256 usdg) = balances(USDC, USDG);
        assertEq(usdg, 150e6);
        (, uint256 usdgReserveOnly) = balances(USDS, USDG);
        assertEq(usdgReserveOnly, 49e6);
    }

    /// The amounts follow the order of `tokens`.
    function testAmountsFollowTheTokensOrder() public {
        at(26400200);
        (uint256 usdg, uint256 usdc) = balances(USDG, USDC);
        assertEq(usdg, 890_317_625_761);
        assertEq(usdc, 1_109_731_054_239);
    }
}
