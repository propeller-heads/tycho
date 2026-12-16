pragma solidity ^0.8.26;

import "./TychoRouterTestSetup.sol";
import {
    ClientFeeParams,
    TychoRouter__AddressZero,
    TychoRouter__ExpiredClientSignature,
    TychoRouter__InvalidClientFeeNonce,
    TychoRouter__InvalidClientSignature
} from "@src/TychoRouterV3.sol";
import {ERC1271Wallet} from "./ClientFeeTestHelper.sol";
import {
    ALICE,
    ALICE_PK,
    CLIENT_FEE_RECEIVER_PK,
    DAI_ADDR,
    WETH_ADDR
} from "./Constants.sol";
import {
    DAI_WETH_UNIV2_POOL,
    UniswapV2Deployment
} from "./deployments/UniswapV2.sol";

/**
 * @dev For one client and one nonce, at most one swap succeeds.
 */
contract TychoRouterClientFeeNonceTest is
    TychoRouterTestSetup,
    UniswapV2Deployment
{
    uint256 private constant _AMOUNT_IN = 1 ether;
    // 1 WETH swaps to about 2018.8 DAI before fees.
    uint256 private constant _EXPECTED_AMOUNT_OUT = 2018817438608734439722;
    uint256 private constant _MIN_AMOUNT_OUT = 1900 * 1e18;
    uint32 private constant _CLIENT_FEE_BPS = 1_000_000; // 1%

    event ClientFeeNoncesInvalidated(
        address indexed client, uint248 indexed wordPos, uint256 mask
    );

    /**
     * @dev Encoded single Uniswap V2 swap of WETH for DAI.
     */
    function _swapData() private view returns (bytes memory) {
        return encodeSingleSwap(
            _uniswapV2Executor,
            encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR)
        );
    }

    /**
     * @dev Gives ALICE the input token for `swapCount` swaps and approves the
     *      router to take all of it.
     */
    function _fundUser(uint256 swapCount) private {
        uint256 total = _AMOUNT_IN * swapCount;
        deal(WETH_ADDR, ALICE, total);
        vm.prank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, total);
    }

    function _signedParams(
        address client,
        uint32 clientFeeBps,
        uint256 nonce,
        uint256 deadline,
        uint256 signerPk
    ) private view returns (ClientFeeParams memory params) {
        params = ClientFeeParams({
            clientFeeBps: clientFeeBps,
            clientFeeReceiver: client,
            nonce: nonce,
            deadline: deadline,
            clientSignature: new bytes(0)
        });
        params.clientSignature = signClientFee(
            params,
            _AMOUNT_IN,
            WETH_ADDR,
            DAI_ADDR,
            _EXPECTED_AMOUNT_OUT,
            _MIN_AMOUNT_OUT,
            ALICE,
            _swapData(),
            tychoRouterAddr,
            signerPk
        );
    }

    /**
     * @dev A 1% client fee authorization by `clientFeeReceiver`, signed with
     *      its own key.
     */
    function _clientFeeParams(uint256 nonce)
        private
        view
        returns (ClientFeeParams memory)
    {
        return _signedParams(
            clientFeeReceiver,
            _CLIENT_FEE_BPS,
            nonce,
            block.timestamp + 1 hours,
            CLIENT_FEE_RECEIVER_PK
        );
    }

    function _singleSwap(ClientFeeParams memory params)
        private
        returns (uint256)
    {
        return tychoRouter.singleSwap(
            _AMOUNT_IN,
            WETH_ADDR,
            DAI_ADDR,
            _EXPECTED_AMOUNT_OUT,
            _MIN_AMOUNT_OUT,
            ALICE,
            params,
            _swapData()
        );
    }

    function _bitmapWord(address client, uint256 nonce)
        private
        view
        returns (uint256)
    {
        return tychoRouter.clientFeeNonceBitmap(client, uint248(nonce >> 8));
    }

    function _isUsed(address client, uint256 nonce)
        private
        view
        returns (bool)
    {
        uint256 bit = 1 << uint8(nonce);
        return _bitmapWord(client, nonce) & bit != 0;
    }

    function testSwapWithUnusedNonce() public {
        _fundUser(1);
        ClientFeeParams memory params = _clientFeeParams(7);
        assertFalse(_isUsed(clientFeeReceiver, 7));

        vm.prank(ALICE);
        _singleSwap(params);

        assertTrue(_isUsed(clientFeeReceiver, 7));
        assertGt(IERC20(DAI_ADDR).balanceOf(clientFeeReceiver), 0);
    }

    function testSwapWithoutClientFee() public {
        _fundUser(1);
        ClientFeeParams memory params = _signedParams(
            clientFeeReceiver,
            0,
            4,
            block.timestamp + 1 hours,
            CLIENT_FEE_RECEIVER_PK
        );

        vm.prank(ALICE);
        _singleSwap(params);

        // An authorization that only identifies the client uses its nonce too.
        assertTrue(_isUsed(clientFeeReceiver, 4));
    }

    function testReplayOfAuthorization() public {
        _fundUser(2);
        ClientFeeParams memory params = _clientFeeParams(0);

        vm.startPrank(ALICE);
        _singleSwap(params);
        uint256 clientBalance = IERC20(DAI_ADDR).balanceOf(clientFeeReceiver);
        assertGt(clientBalance, 0);

        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__InvalidClientFeeNonce.selector,
                clientFeeReceiver,
                0
            )
        );
        _singleSwap(params);
        vm.stopPrank();

        assertEq(IERC20(DAI_ADDR).balanceOf(clientFeeReceiver), clientBalance);
        assertEq(IERC20(WETH_ADDR).balanceOf(ALICE), _AMOUNT_IN);
    }

    function testNoncesOutOfOrder() public {
        _fundUser(2);
        ClientFeeParams memory later = _clientFeeParams(5);
        ClientFeeParams memory earlier = _clientFeeParams(2);

        vm.startPrank(ALICE);
        _singleSwap(later);
        _singleSwap(earlier);
        vm.stopPrank();

        assertTrue(_isUsed(clientFeeReceiver, 5));
        assertTrue(_isUsed(clientFeeReceiver, 2));
        assertEq(IERC20(WETH_ADDR).balanceOf(ALICE), 0);
    }

    function testExpiredAuthorization() public {
        _fundUser(1);
        ClientFeeParams memory params = _signedParams(
            clientFeeReceiver,
            _CLIENT_FEE_BPS,
            9,
            block.timestamp - 1,
            CLIENT_FEE_RECEIVER_PK
        );

        vm.prank(ALICE);
        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__ExpiredClientSignature.selector,
                block.timestamp - 1,
                block.timestamp
            )
        );
        _singleSwap(params);

        assertFalse(_isUsed(clientFeeReceiver, 9));
    }

    function testAuthorizationSignedByAnotherKey() public {
        _fundUser(1);
        ClientFeeParams memory params = _signedParams(
            clientFeeReceiver,
            _CLIENT_FEE_BPS,
            11,
            block.timestamp + 1 hours,
            ALICE_PK
        );

        vm.prank(ALICE);
        vm.expectRevert(TychoRouter__InvalidClientSignature.selector);
        _singleSwap(params);

        assertFalse(_isUsed(clientFeeReceiver, 11));
    }

    function testSwapRevertAfterNonceUse() public {
        // ALICE holds the input token but has not approved the router, so the
        // swap reverts after the router marked the nonce as used.
        deal(WETH_ADDR, ALICE, _AMOUNT_IN);
        ClientFeeParams memory params = _clientFeeParams(13);

        vm.prank(ALICE);
        vm.expectRevert();
        _singleSwap(params);

        assertFalse(_isUsed(clientFeeReceiver, 13));

        // The same authorization works once the swap can succeed.
        _fundUser(1);
        vm.prank(ALICE);
        _singleSwap(params);
        assertTrue(_isUsed(clientFeeReceiver, 13));
    }

    function testZeroClientWithNonce() public {
        _fundUser(1);
        ClientFeeParams memory params = noClientFee();
        params.nonce = 1;

        vm.prank(ALICE);
        vm.expectRevert(TychoRouter__AddressZero.selector);
        _singleSwap(params);
    }

    function testZeroClientWithDeadline() public {
        _fundUser(1);
        ClientFeeParams memory params = noClientFee();
        params.deadline = block.timestamp + 1 hours;

        vm.prank(ALICE);
        vm.expectRevert(TychoRouter__AddressZero.selector);
        _singleSwap(params);
    }

    function testZeroClientWithSignature() public {
        _fundUser(1);
        ClientFeeParams memory params = noClientFee();
        params.clientSignature = new bytes(65);

        vm.prank(ALICE);
        vm.expectRevert(TychoRouter__AddressZero.selector);
        _singleSwap(params);
    }

    function testInvalidationOfSignedNonce() public {
        _fundUser(1);
        ClientFeeParams memory params = _clientFeeParams(300);

        // Nonce 300 is bit 44 of word 1.
        vm.prank(clientFeeReceiver);
        tychoRouter.invalidateClientFeeNonces(1, 1 << 44);
        assertTrue(_isUsed(clientFeeReceiver, 300));

        vm.prank(ALICE);
        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__InvalidClientFeeNonce.selector,
                clientFeeReceiver,
                300
            )
        );
        _singleSwap(params);
    }

    function testInvalidationRepeatedAndWithZeroMask() public {
        vm.startPrank(ALICE);
        vm.expectEmit();
        emit ClientFeeNoncesInvalidated(ALICE, 0, 3);
        tychoRouter.invalidateClientFeeNonces(0, 3);
        assertEq(_bitmapWord(ALICE, 0), 3);

        tychoRouter.invalidateClientFeeNonces(0, 3);
        tychoRouter.invalidateClientFeeNonces(0, 0);
        vm.stopPrank();

        assertEq(_bitmapWord(ALICE, 0), 3);
    }

    function testInvalidationWhilePaused() public {
        vm.prank(PAUSER);
        tychoRouter.pause();

        vm.prank(ALICE);
        tychoRouter.invalidateClientFeeNonces(0, 1);

        assertTrue(_isUsed(ALICE, 0));
    }

    function testInvalidationByAnotherCaller() public {
        _fundUser(1);
        ClientFeeParams memory params = _clientFeeParams(0);

        vm.prank(ALICE);
        tychoRouter.invalidateClientFeeNonces(0, 1);

        assertTrue(_isUsed(ALICE, 0));
        assertFalse(_isUsed(clientFeeReceiver, 0));

        // The client's nonce 0 is still free.
        vm.prank(ALICE);
        _singleSwap(params);
        assertTrue(_isUsed(clientFeeReceiver, 0));
    }

    function testReplayOfERC1271Authorization() public {
        ERC1271Wallet wallet =
            new ERC1271Wallet(vm.addr(CLIENT_FEE_RECEIVER_PK));
        _fundUser(2);
        ClientFeeParams memory params = _signedParams(
            address(wallet),
            _CLIENT_FEE_BPS,
            21,
            block.timestamp + 1 hours,
            CLIENT_FEE_RECEIVER_PK
        );

        vm.startPrank(ALICE);
        _singleSwap(params);
        assertTrue(_isUsed(address(wallet), 21));
        uint256 walletBalance = IERC20(DAI_ADDR).balanceOf(address(wallet));

        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__InvalidClientFeeNonce.selector, address(wallet), 21
            )
        );
        _singleSwap(params);
        vm.stopPrank();

        assertEq(IERC20(DAI_ADDR).balanceOf(address(wallet)), walletBalance);
    }

    function testNoncesAcrossAWordBoundary() public {
        vm.prank(ALICE);
        tychoRouter.invalidateClientFeeNonces(0, 1 << 255);

        assertTrue(_isUsed(ALICE, 255));
        assertFalse(_isUsed(ALICE, 254));
        assertFalse(_isUsed(ALICE, 256));
    }

    function testFuzzNonceToBitMapping(uint256 nonce) public {
        _fundUser(1);
        ClientFeeParams memory params = _clientFeeParams(nonce);

        vm.prank(ALICE);
        _singleSwap(params);

        // The swap sets bit `nonce & 0xff` of word `nonce >> 8`, and no other
        // bit of that word.
        assertEq(
            tychoRouter.clientFeeNonceBitmap(
                clientFeeReceiver, uint248(nonce >> 8)
            ),
            1 << (nonce & 0xff)
        );
    }
}
