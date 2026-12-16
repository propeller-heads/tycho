// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {
    IAccessControl
} from "@openzeppelin/contracts/access/IAccessControl.sol";
import {Ownable} from "@openzeppelin/contracts/access/Ownable.sol";
import {
    TimelockController
} from "@openzeppelin/contracts/governance/TimelockController.sol";
import {
    ERC1967Utils
} from "@openzeppelin/contracts/proxy/ERC1967/ERC1967Utils.sol";
import {
    ProxyAdmin
} from "@openzeppelin/contracts/proxy/transparent/ProxyAdmin.sol";
import {
    ITransparentUpgradeableProxy,
    TransparentUpgradeableProxy
} from "@openzeppelin/contracts/proxy/transparent/TransparentUpgradeableProxy.sol";
import {
    Initializable
} from "@openzeppelin/contracts/proxy/utils/Initializable.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import "./TychoRouterTestSetup.sol";
import {ALICE, DAI_ADDR, WETH_ADDR} from "./Constants.sol";
import {
    DAI_WETH_UNIV2_POOL,
    UniswapV2Deployment
} from "./deployments/UniswapV2.sol";

contract TychoRouterUpgradeTest is TychoRouterTestSetup, UniswapV2Deployment {
    bytes32 constant UPGRADE_SALT = keccak256("upgrade");

    function _readProxyAdmin() internal view returns (ProxyAdmin) {
        return ProxyAdmin(
            address(
                uint160(
                    uint256(vm.load(tychoRouterAddr, ERC1967Utils.ADMIN_SLOT))
                )
            )
        );
    }

    function _readImplementation() internal view returns (address) {
        return address(
            uint160(
                uint256(
                    vm.load(tychoRouterAddr, ERC1967Utils.IMPLEMENTATION_SLOT)
                )
            )
        );
    }

    function _encodeUpgradeCall(address newImplementation)
        internal
        view
        returns (bytes memory)
    {
        return abi.encodeCall(
            ProxyAdmin.upgradeAndCall,
            (
                ITransparentUpgradeableProxy(tychoRouterAddr),
                newImplementation,
                ""
            )
        );
    }

    function _scheduleUpgrade(address newImplementation)
        internal
        returns (bytes32 operationId)
    {
        bytes memory upgradeCall = _encodeUpgradeCall(newImplementation);
        address proxyAdmin = address(_readProxyAdmin());
        uint256 delay = upgradeTimelock.getMinDelay();
        vm.prank(EXECUTOR_SETTER);
        upgradeTimelock.schedule(
            proxyAdmin, 0, upgradeCall, bytes32(0), UPGRADE_SALT, delay
        );
        return upgradeTimelock.hashOperation(
            proxyAdmin, 0, upgradeCall, bytes32(0), UPGRADE_SALT
        );
    }

    function _executeUpgrade(address newImplementation) internal {
        address proxyAdmin = address(_readProxyAdmin());
        bytes memory upgradeCall = _encodeUpgradeCall(newImplementation);
        vm.prank(EXECUTOR_SETTER);
        upgradeTimelock.execute(
            proxyAdmin, 0, upgradeCall, bytes32(0), UPGRADE_SALT
        );
    }

    function _upgradeThroughTimelock(address newImplementation) internal {
        _scheduleUpgrade(newImplementation);
        vm.warp(vm.getBlockTimestamp() + upgradeTimelock.getMinDelay());
        _executeUpgrade(newImplementation);
    }

    function _expectNotReady(bytes32 operationId) internal {
        vm.expectRevert(
            abi.encodeWithSelector(
                TimelockController.TimelockUnexpectedOperationState.selector,
                operationId,
                bytes32(1 << uint8(TimelockController.OperationState.Ready))
            )
        );
    }

    function testUpgradeThroughTimelockAfterDelay() public {
        address newImplementation =
            address(new TychoRouterExposed(PERMIT2_ADDRESS));

        _upgradeThroughTimelock(newImplementation);

        assertEq(_readImplementation(), newImplementation);
    }

    function testUpgradeExecutedBeforeDelayEnds() public {
        address newImplementation =
            address(new TychoRouterExposed(PERMIT2_ADDRESS));
        bytes32 operationId = _scheduleUpgrade(newImplementation);
        assertEq(upgradeTimelock.getMinDelay(), 3 days);

        vm.warp(vm.getBlockTimestamp() + 3 days - 1);
        _expectNotReady(operationId);
        _executeUpgrade(newImplementation);

        assertEq(_readImplementation(), address(routerImplementation));
    }

    function testUpgradeCancelledByPauser() public {
        address newImplementation =
            address(new TychoRouterExposed(PERMIT2_ADDRESS));
        bytes32 operationId = _scheduleUpgrade(newImplementation);

        vm.prank(PAUSER);
        upgradeTimelock.cancel(operationId);
        vm.warp(vm.getBlockTimestamp() + upgradeTimelock.getMinDelay());
        _expectNotReady(operationId);
        _executeUpgrade(newImplementation);

        assertEq(_readImplementation(), address(routerImplementation));
    }

    function testCancelByPauserRevokedByUnpauser() public {
        address newImplementation =
            address(new TychoRouterExposed(PERMIT2_ADDRESS));
        bytes32 operationId = _scheduleUpgrade(newImplementation);
        bytes32 cancellerRole = upgradeTimelock.CANCELLER_ROLE();

        vm.prank(UNPAUSER);
        upgradeTimelock.revokeRole(cancellerRole, PAUSER);

        vm.prank(PAUSER);
        vm.expectRevert(
            abi.encodeWithSelector(
                IAccessControl.AccessControlUnauthorizedAccount.selector,
                PAUSER,
                cancellerRole
            )
        );
        upgradeTimelock.cancel(operationId);
    }

    function testScheduleWithoutProposerRole() public {
        bytes memory upgradeCall =
            _encodeUpgradeCall(address(routerImplementation));
        address proxyAdmin = address(_readProxyAdmin());
        bytes32 proposerRole = upgradeTimelock.PROPOSER_ROLE();

        vm.prank(PAUSER);
        vm.expectRevert(
            abi.encodeWithSelector(
                IAccessControl.AccessControlUnauthorizedAccount.selector,
                PAUSER,
                proposerRole
            )
        );
        upgradeTimelock.schedule(
            proxyAdmin, 0, upgradeCall, bytes32(0), UPGRADE_SALT, 3 days
        );
    }

    function testUpgradeOnProxyAdminBypassingTimelock() public {
        address newImplementation =
            address(new TychoRouterExposed(PERMIT2_ADDRESS));
        ProxyAdmin proxyAdmin = _readProxyAdmin();
        assertEq(proxyAdmin.owner(), address(upgradeTimelock));

        vm.prank(EXECUTOR_SETTER);
        vm.expectRevert(
            abi.encodeWithSelector(
                Ownable.OwnableUnauthorizedAccount.selector, EXECUTOR_SETTER
            )
        );
        proxyAdmin.upgradeAndCall(
            ITransparentUpgradeableProxy(tychoRouterAddr), newImplementation, ""
        );

        assertEq(_readImplementation(), address(routerImplementation));
    }

    function testUpgradeOnProxyBypassingProxyAdmin() public {
        address newImplementation =
            address(new TychoRouterExposed(PERMIT2_ADDRESS));

        // From any address but the ProxyAdmin, the proxy forwards the call to
        // the router, which has no such function.
        vm.prank(EXECUTOR_SETTER);
        vm.expectRevert();
        ITransparentUpgradeableProxy(tychoRouterAddr)
            .upgradeToAndCall(newImplementation, "");

        assertEq(_readImplementation(), address(routerImplementation));
    }

    function testInitializeSecondCall() public {
        TychoRouterV3.InitialRoles memory roles = TychoRouterV3.InitialRoles({
            pausers: new address[](0),
            unpauser: ALICE,
            executorSetter: ALICE,
            routerFeeSetter: ALICE
        });

        vm.prank(ALICE);
        vm.expectRevert(Initializable.InvalidInitialization.selector);
        tychoRouter.initialize(address(feeCalculator), new address[](0), roles);
    }

    function testInitializeImplementationDirectly() public {
        TychoRouterV3.InitialRoles memory roles = TychoRouterV3.InitialRoles({
            pausers: new address[](0),
            unpauser: ALICE,
            executorSetter: ALICE,
            routerFeeSetter: ALICE
        });

        vm.prank(ALICE);
        vm.expectRevert(Initializable.InvalidInitialization.selector);
        routerImplementation.initialize(
            address(feeCalculator), new address[](0), roles
        );
    }

    function testStorageAcrossUpgrade() public {
        FeeCalculator pendingCalculator =
            new FeeCalculator(FEE_SETTER, routerFeeReceiver);
        vm.prank(FEE_SETTER);
        tychoRouter.setFeeCalculator(address(pendingCalculator));
        vm.prank(PAUSER);
        tychoRouter.pause();

        uint256 activation =
            tychoRouter.executorsActivationTimestamp(_uniswapV2Executor);
        (address pending, uint256 pendingActivation) =
            tychoRouter.getPendingFeeCalculator();
        address newImplementation =
            address(new TychoRouterExposed(PERMIT2_ADDRESS));

        _upgradeThroughTimelock(newImplementation);

        assertEq(_readImplementation(), newImplementation);
        assertGt(activation, 0);
        assertEq(
            tychoRouter.executorsActivationTimestamp(_uniswapV2Executor),
            activation
        );
        assertEq(tychoRouter.getFeeCalculator(), address(feeCalculator));
        (address pendingAfter, uint256 pendingActivationAfter) =
            tychoRouter.getPendingFeeCalculator();
        assertEq(pendingAfter, pending);
        assertEq(pendingActivationAfter, pendingActivation);
        assertTrue(tychoRouter.hasRole(keccak256("PAUSER_ROLE"), PAUSER));
        assertTrue(tychoRouter.hasRole(keccak256("UNPAUSER_ROLE"), UNPAUSER));
        assertTrue(
            tychoRouter.hasRole(
                keccak256("EXECUTOR_SETTER_ROLE"), EXECUTOR_SETTER
            )
        );
        assertTrue(
            tychoRouter.hasRole(keccak256("ROUTER_FEE_SETTER_ROLE"), FEE_SETTER)
        );
        assertTrue(tychoRouter.paused());

        vm.prank(UNPAUSER);
        tychoRouter.unpause();
        uint256 amountIn = 1 ether;
        deal(WETH_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, amountIn);
        uint256 amountOut = tychoRouter.singleSwap(
            amountIn,
            WETH_ADDR,
            DAI_ADDR,
            1,
            1,
            ALICE,
            noClientFee(),
            encodeSingleSwap(
                _uniswapV2Executor,
                encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR)
            )
        );
        vm.stopPrank();
        assertGt(amountOut, 0);
    }

    function testProxyAdminCallsRouterFunction() public {
        address proxyAdmin = address(_readProxyAdmin());

        vm.prank(proxyAdmin);
        vm.expectRevert(
            TransparentUpgradeableProxy.ProxyDeniedAdminAccess.selector
        );
        tychoRouter.paused();
    }
}
