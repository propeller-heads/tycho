use std::{collections::HashMap, fmt::Debug};

use alloy::{
    core::sol,
    primitives::{Address as AlloyAddress, U256},
};
use revm::{primitives::KECCAK_EMPTY, state::AccountInfo, DatabaseRef};
use tycho_common::{
    models::{token::Token, Address},
    simulation::errors::SimulationError,
};
use tycho_ethereum::BytesCodec;

use crate::evm::{
    engine_db::engine_db_interface::EngineDatabaseInterface,
    protocol::{
        erc4626::state::ERC4626State,
        vm::{
            constants::{EXTERNAL_ACCOUNT, MAX_BALANCE},
            erc20_token::TokenProxyOverwriteFactory,
            utils::{find_share_balance_slot, simulate_and_decode_call},
        },
    },
    simulation::SimulationEngine,
};

sol! {
    function convertToShares(uint256 assets) public returns (uint256);
    function convertToAssets(uint256 shares) public returns (uint256);
    function maxDeposit(address caller) external returns (uint256);
    function maxWithdraw(address caller) external returns (uint256);
    function maxRedeem(address owner) external returns (uint256);
    function totalSupply() external view returns (uint256);
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "public API; taking the engine by reference is a breaking change"
)]
pub fn decode_from_vm<D: EngineDatabaseInterface + Clone + Debug>(
    pool: &Address,
    asset_token: &Token,
    share_token: &Token,
    vm_engine: SimulationEngine<D>,
) -> Result<ERC4626State, SimulationError>
where
    <D as DatabaseRef>::Error: Debug,
    <D as EngineDatabaseInterface>::Error: Debug,
{
    let total_supply = simulate_and_decode_call(
        &vm_engine,
        pool,
        AlloyAddress::ZERO,
        &totalSupplyCall {},
        None,
        "totalSupply",
    )?;

    let share_price = simulate_and_decode_call(
        &vm_engine,
        pool,
        AlloyAddress::ZERO,
        &convertToAssetsCall { shares: U256::from(10).pow(U256::from(share_token.decimals)) },
        None,
        "convertToAssets",
    )?;

    let asset_price = simulate_and_decode_call(
        &vm_engine,
        pool,
        AlloyAddress::ZERO,
        &convertToSharesCall { assets: U256::from(10).pow(U256::from(asset_token.decimals)) },
        None,
        "convertToShares",
    )?;

    vm_engine
        .state
        .init_account(
            *EXTERNAL_ACCOUNT,
            AccountInfo { balance: *MAX_BALANCE, nonce: 0, code_hash: KECCAK_EMPTY, code: None },
            None,
            false,
        )
        .map_err(|err| {
            SimulationError::FatalError(format!(
                "Failed to decode from vm: Failed to init external account: {err:?}"
            ))
        })?;

    let mut factory = TokenProxyOverwriteFactory::new(
        AlloyAddress::from_slice(asset_token.address.as_ref()),
        None,
    );
    factory.set_balance(*MAX_BALANCE, *EXTERNAL_ACCOUNT);
    let token_overwrites = factory.get_overwrites();

    let caller = AlloyAddress::from_slice(&*EXTERNAL_ACCOUNT.0);

    // Assume the caller has sufficient tokens. In simulation we only care about
    // the protocol limits, not the caller’s actual token balance.
    let max_deposit = simulate_and_decode_call(
        &vm_engine,
        pool,
        caller,
        &maxDepositCall { caller },
        Some(token_overwrites),
        "maxDeposit",
    )?;

    let max_redeem = read_max_redeem(&vm_engine, pool, caller, total_supply)?;

    Ok(ERC4626State::new(
        pool,
        asset_token,
        share_token,
        asset_price,
        share_price,
        max_deposit,
        max_redeem,
    ))
}

/// Returns the most shares the vault lets one owner redeem: idle liquidity, a utilization cap or a
/// pause, whichever binds.
///
/// `maxRedeem(owner)` is also capped by the owner's share balance, so it is read for an `owner`
/// holding the whole `total_supply`.
fn read_max_redeem<D: EngineDatabaseInterface + Clone + Debug>(
    vm_engine: &SimulationEngine<D>,
    pool: &Address,
    owner: AlloyAddress,
    total_supply: U256,
) -> Result<U256, SimulationError>
where
    <D as DatabaseRef>::Error: Debug,
    <D as EngineDatabaseInterface>::Error: Debug,
{
    let balance_slot = find_share_balance_slot(vm_engine, pool, owner)?;
    let whole_supply_overrides = HashMap::from([(
        AlloyAddress::from_bytes(pool),
        HashMap::from([(balance_slot, total_supply)]),
    )]);
    simulate_and_decode_call(
        vm_engine,
        pool,
        owner,
        &maxRedeemCall { owner },
        Some(whole_supply_overrides),
        "maxRedeem",
    )
}

#[cfg(test)]
mod test {
    use std::str::FromStr;

    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_client::feed::BlockHeader;
    use tycho_common::{
        models::{token::Token, Chain},
        simulation::protocol_sim::ProtocolSim,
        Bytes,
    };

    use super::decode_from_vm;
    use crate::evm::{
        engine_db::{
            simulation_db::{EVMProvider, SimulationDB},
            utils::{get_client, get_runtime},
        },
        simulation::SimulationEngine,
    };

    fn token(address: &str, symbol: &str, decimals: u32) -> Token {
        Token::new(
            &Bytes::from_str(address).unwrap(),
            symbol,
            decimals,
            0,
            &[Some(20000)],
            Chain::Ethereum,
            100,
        )
    }

    fn rpc_engine(block: BlockHeader) -> SimulationEngine<SimulationDB<EVMProvider>> {
        let mut db = SimulationDB::new(get_client(None).unwrap(), get_runtime().unwrap(), None);
        db.set_block(Some(block));
        SimulationEngine::new(db, false)
    }

    #[test]
    #[ignore = "Requires RPC_URL to be set in environment variables or .env file"]
    fn test_decode_simulation_db() {
        let usdc = token("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48", "usdc", 6);
        let sp_usdc = token("0x28B3a8fb53B741A8Fd78c0fb9A6B2393d896a43d", "sp_usdc", 6);

        let block = BlockHeader {
            number: 23881700,
            hash: Bytes::from_str(
                "0xb11cb57ba2620d0f31da3a3c531977707569b796003ba65c44eaca990e6f2957",
            )
            .unwrap(),
            timestamp: 1764145355,
            ..Default::default()
        };

        decode_from_vm(
            &Bytes::from("0x28B3a8fb53B741A8Fd78c0fb9A6B2393d896a43d"),
            &usdc,
            &sp_usdc,
            rpc_engine(block),
        )
        .expect("decoding failed");
    }

    /// The redeem limit decoded at block 26332682 equals the vault's `maxRedeem` for an owner of
    /// the whole supply, read from chain at that block.
    #[rstest]
    #[case::speth_idle_liquidity(
        // 10.0% of the 23,746.5 spETH supply: only the WETH held by the vault can be withdrawn.
        "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
        "WETH",
        "0xfe6eb3b609a7c8352a241f7f3a21cea4e9209b8f",
        "spETH",
        2_374_640_878_418_395_742_859
    )]
    #[case::susds_whole_supply(
        "0xdc035d45d973e3ec169d2276ddab16f1e407384f",
        "USDS",
        "0xa3931d71877c0e7a3148cb7eb4463524fec27fbd",
        "sUSDS",
        4_072_928_603_697_856_501_415_619_567
    )]
    #[ignore = "Requires RPC_URL to be set in environment variables or .env file"]
    fn test_redeem_limit_is_max_redeem_of_whole_supply(
        #[case] asset: &str,
        #[case] asset_symbol: &str,
        #[case] vault: &str,
        #[case] symbol: &str,
        #[case] expected: u128,
    ) {
        let asset = token(asset, asset_symbol, 18);
        let share = token(vault, symbol, 18);
        let block = BlockHeader {
            number: 26332682,
            hash: Bytes::from_str(
                "0xaf14ba2c3bc28c67197fbf5b38f3e2f3aed42b174f86e612ea219308a670a2bd",
            )
            .unwrap(),
            timestamp: 1793689739,
            ..Default::default()
        };

        let state =
            decode_from_vm(&Bytes::from_str(vault).unwrap(), &asset, &share, rpc_engine(block))
                .expect("decoding failed");

        let (max_shares_in, _) = state
            .get_limits(share.address, asset.address)
            .expect("limits");
        assert_eq!(max_shares_in, BigUint::from(expected));
    }
}
