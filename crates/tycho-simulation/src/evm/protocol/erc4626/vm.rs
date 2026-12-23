use std::{collections::HashMap, fmt::Debug, ops::Range};

use alloy::{
    core::sol,
    primitives::{Address as AlloyAddress, U256},
    sol_types::SolCall,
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
            erc20_token::{Overwrites, TokenProxyOverwriteFactory},
            utils::get_storage_slot_index_at_key,
        },
    },
    simulation::{BlockEnvOverrides, SimulationEngine, SimulationParameters},
    ContractCompiler, SlotId,
};

sol! {
    function convertToShares(uint256 assets) public returns (uint256);
    function convertToAssets(uint256 shares) public returns (uint256);
    function maxDeposit(address caller) external returns (uint256);
    function maxWithdraw(address caller) external returns (uint256);
    function maxRedeem(address owner) external returns (uint256);
    function balanceOf(address owner) external view returns (uint256);
    function totalSupply() external view returns (uint256);
}

/// Base slots of the share-balance mapping in the vault layouts in use: a plain Solidity mapping
/// declared among the first ten slots (sDAI at 1, sUSDS, sUSDC and stUSDS at 2, the Spark vaults
/// at 9).
const SHARE_BALANCE_MAPPING_SLOTS: Range<u64> = 0..10;

/// Marker written into the candidate balance slots; far above any real share balance.
const BALANCE_SLOT_SENTINEL: U256 = U256::from_limbs([0, 0, 0x5e17_1e10_0000_0000, 0]);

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
    decode_at(pool, asset_token, share_token, &vm_engine, None)
}

/// Reads the vault as of `timestamp`, or as of the engine's block when it is `None`.
///
/// The rates and limits of vaults like sUSDS and stUSDS accrue per second, and their getters
/// accrue them to `block.timestamp` on read.
pub(crate) fn decode_at<D: EngineDatabaseInterface + Clone + Debug>(
    pool: &Address,
    asset_token: &Token,
    share_token: &Token,
    vm_engine: &SimulationEngine<D>,
    timestamp: Option<u64>,
) -> Result<ERC4626State, SimulationError>
where
    <D as DatabaseRef>::Error: Debug,
    <D as EngineDatabaseInterface>::Error: Debug,
{
    let vault = Vault {
        engine: vm_engine,
        address: pool,
        block: timestamp
            .map(|timestamp| BlockEnvOverrides { number: None, timestamp: Some(timestamp) }),
    };
    let total_supply = vault.call(AlloyAddress::ZERO, &totalSupplyCall {}, None, "totalSupply")?;

    let share_price = vault.call(
        AlloyAddress::ZERO,
        &convertToAssetsCall { shares: U256::from(10).pow(U256::from(share_token.decimals)) },
        None,
        "convertToAssets",
    )?;

    let asset_price = vault.call(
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
    let max_deposit =
        vault.call(caller, &maxDepositCall { caller }, Some(token_overwrites), "maxDeposit")?;

    let max_redeem = read_max_redeem(&vault, caller, total_supply)?;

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

/// One vault, called at one block.
struct Vault<'a, D: EngineDatabaseInterface + Clone + Debug>
where
    <D as DatabaseRef>::Error: Debug,
    <D as EngineDatabaseInterface>::Error: Debug,
{
    engine: &'a SimulationEngine<D>,
    address: &'a Address,
    block: Option<BlockEnvOverrides>,
}

impl<D: EngineDatabaseInterface + Clone + Debug> Vault<'_, D>
where
    <D as DatabaseRef>::Error: Debug,
    <D as EngineDatabaseInterface>::Error: Debug,
{
    fn call<Call, Ret>(
        &self,
        caller: AlloyAddress,
        call: &Call,
        overrides: Option<HashMap<AlloyAddress, Overwrites>>,
        method: &str,
    ) -> Result<Ret, SimulationError>
    where
        Call: SolCall<Return = Ret>,
    {
        let params = SimulationParameters {
            caller,
            to: AlloyAddress::from_bytes(self.address),
            data: call.abi_encode(),
            overrides,
            block_overrides: self.block.clone(),
            ..Default::default()
        };

        let res = self
            .engine
            .simulate(&params)
            .map_err(|e| SimulationError::FatalError(format!("{method} simulate failed: {e}")))?;

        Call::abi_decode_returns(res.result.as_ref())
            .map_err(|e| SimulationError::FatalError(format!("{method} decode failed: {e}")))
    }
}

/// Returns the most shares the vault lets one owner redeem: idle liquidity, a utilization cap or a
/// pause, whichever binds.
///
/// `maxRedeem(owner)` is also capped by the owner's share balance, so it is read for an `owner`
/// holding the whole `total_supply`.
fn read_max_redeem<D: EngineDatabaseInterface + Clone + Debug>(
    vault: &Vault<'_, D>,
    owner: AlloyAddress,
    total_supply: U256,
) -> Result<U256, SimulationError>
where
    <D as DatabaseRef>::Error: Debug,
    <D as EngineDatabaseInterface>::Error: Debug,
{
    let balance_slot = find_share_balance_slot(vault, owner)?;
    let whole_supply_overrides = HashMap::from([(
        AlloyAddress::from_bytes(vault.address),
        HashMap::from([(balance_slot, total_supply)]),
    )]);
    vault.call(owner, &maxRedeemCall { owner }, Some(whole_supply_overrides), "maxRedeem")
}

/// Returns the storage slot of the vault holding `owner`'s share balance.
///
/// Writes `BALANCE_SLOT_SENTINEL + base slot` into `owner`'s entry of a Solidity mapping at every
/// base slot in `SHARE_BALANCE_MAPPING_SLOTS` and reads it back through `balanceOf`, in a single
/// call. Fails when `balanceOf` returns none of them.
fn find_share_balance_slot<D: EngineDatabaseInterface + Clone + Debug>(
    vault: &Vault<'_, D>,
    owner: AlloyAddress,
) -> Result<SlotId, SimulationError>
where
    <D as DatabaseRef>::Error: Debug,
    <D as EngineDatabaseInterface>::Error: Debug,
{
    let balance_slot = |mapping_slot: u64| {
        get_storage_slot_index_at_key(owner, U256::from(mapping_slot), ContractCompiler::Solidity)
    };
    let mut candidates: Overwrites = HashMap::new();
    for mapping_slot in SHARE_BALANCE_MAPPING_SLOTS {
        candidates
            .insert(balance_slot(mapping_slot), BALANCE_SLOT_SENTINEL + U256::from(mapping_slot));
    }
    let balance: U256 = vault.call(
        owner,
        &balanceOfCall { owner },
        Some(HashMap::from([(AlloyAddress::from_bytes(vault.address), candidates)])),
        "balanceOf",
    )?;

    balance
        .checked_sub(BALANCE_SLOT_SENTINEL)
        .and_then(|offset| u64::try_from(offset).ok())
        .filter(|mapping_slot| SHARE_BALANCE_MAPPING_SLOTS.contains(mapping_slot))
        .map(balance_slot)
        .ok_or_else(|| {
            SimulationError::FatalError(format!(
                "Vault {}: balanceOf returned {balance}, none of the sentinels written into a \
                 Solidity mapping at base slots {SHARE_BALANCE_MAPPING_SLOTS:?}; its share \
                 balances are stored elsewhere or transformed on read",
                vault.address
            ))
        })
}

#[cfg(test)]
mod test {
    use std::str::FromStr;

    use alloy::primitives::{Address as AlloyAddress, Bytes as AlloyBytes, U256};
    use num_bigint::BigUint;
    use revm::{bytecode::Bytecode, state::AccountInfo};
    use rstest::rstest;
    use tycho_client::feed::BlockHeader;
    use tycho_common::{
        models::{token::Token, Chain},
        simulation::protocol_sim::ProtocolSim,
        Bytes,
    };

    use super::{decode_at, decode_from_vm, find_share_balance_slot, Vault, BALANCE_SLOT_SENTINEL};
    use crate::evm::{
        engine_db::{
            engine_db_interface::EngineDatabaseInterface,
            simulation_db::{EVMProvider, SimulationDB},
            tycho_db::PreCachedDB,
            utils::{get_client, get_runtime},
        },
        protocol::vm::utils::get_storage_slot_index_at_key,
        simulation::SimulationEngine,
        ContractCompiler,
    };

    const VAULT: &str = "0x0000000000000000000000000000000000001234";
    const OWNER: AlloyAddress = AlloyAddress::repeat_byte(0xab);

    /// An engine holding `OWNER` and, at `VAULT`, a contract that runs `runtime` for any call.
    fn engine_with_vault(runtime: &[u8]) -> SimulationEngine<PreCachedDB> {
        let state = PreCachedDB::new().expect("PreCachedDB creation succeeds");
        let bytecode = Bytecode::new_raw(AlloyBytes::copy_from_slice(runtime));
        let account = AccountInfo::new(U256::ZERO, 0, bytecode.hash_slow(), bytecode);
        state
            .init_account(AlloyAddress::from_str(VAULT).unwrap(), account, None, true)
            .expect("vault account init succeeds");
        // The zero address is the block's coinbase, which revm loads on every call.
        for account in [OWNER, AlloyAddress::ZERO] {
            state
                .init_account(account, AccountInfo::default(), None, true)
                .expect("account init succeeds");
        }
        state
            .update(Vec::new(), Some(BlockHeader { number: 1, timestamp: 2, ..Default::default() }))
            .expect("block header update succeeds");
        SimulationEngine::new(state, false)
    }

    #[rstest]
    #[case::sdai(1)]
    #[case::susds_susdc_stusds(2)]
    #[case::spark(9)]
    fn test_find_share_balance_slot_in_solidity_mapping(#[case] mapping_slot: u8) {
        // Returns `sload(keccak256(abi.encode(calldataload(4), mapping_slot)))`: a `balanceOf`
        // reading a mapping declared at `mapping_slot`.
        let engine = engine_with_vault(&[
            0x60,
            0x04,
            0x35, // CALLDATALOAD(4)
            0x60,
            0x00,
            0x52, // MSTORE(0, owner)
            0x60,
            mapping_slot,
            0x60,
            0x20,
            0x52, // MSTORE(32, mapping_slot)
            0x60,
            0x40,
            0x60,
            0x00,
            0x20, // KECCAK256(0, 64)
            0x54, // SLOAD
            0x60,
            0x00,
            0x52, // MSTORE(0, balance)
            0x60,
            0x20,
            0x60,
            0x00,
            0xf3, // RETURN(0, 32)
        ]);
        let address = Bytes::from_str(VAULT).unwrap();
        let vault = Vault { engine: &engine, address: &address, block: None };
        let slot = find_share_balance_slot(&vault, OWNER).expect("a known layout");

        assert_eq!(
            slot,
            get_storage_slot_index_at_key(
                OWNER,
                U256::from(mapping_slot),
                ContractCompiler::Solidity
            )
        );
    }

    #[test]
    fn test_find_share_balance_slot_fails_for_unknown_layout() {
        // `balanceOf` returns 7 whatever the storage holds.
        let engine = engine_with_vault(&[
            0x60, 0x07, 0x60, 0x00, 0x52, // MSTORE(0, 7)
            0x60, 0x20, 0x60, 0x00, 0xf3, // RETURN(0, 32)
        ]);

        let address = Bytes::from_str(VAULT).unwrap();
        let vault = Vault { engine: &engine, address: &address, block: None };
        let result = find_share_balance_slot(&vault, OWNER);

        let Err(err) = result else { panic!("found a slot in a vault without balances") };
        assert!(
            err.to_string()
                .contains("balanceOf returned 7, none of the sentinels"),
            "{err}"
        );
    }

    #[test]
    fn test_balance_slot_sentinel_value() {
        assert_eq!(BALANCE_SLOT_SENTINEL, U256::from(0x5e17_1e10_u64) << 160);
    }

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
    #[case::stusds_unused_funds(
        // 10.7% of the 166.9M stUSDS supply: the rest is lent to Lockstake borrowers.
        "0xdc035d45d973e3ec169d2276ddab16f1e407384f",
        "USDS",
        "0x99cd4ec3f88a45940936f469e4bb72a2a701eeb9",
        "stUSDS",
        17_863_966_528_431_831_941_791_025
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

    /// stUSDS's redeem limit read at a later timestamp equals its `maxRedeem` on chain with the
    /// block time overridden: Lockstake debt accrues per second and takes unused funds with it.
    #[rstest]
    #[case::same_block(0, 17_863_966_528_431_831_941_791_025)]
    #[case::next_block(12, 17_863_965_996_607_504_775_290_834)]
    #[case::an_hour_later(3600, 17_863_806_981_048_561_434_723_230)]
    #[ignore = "Requires RPC_URL to be set in environment variables or .env file"]
    fn test_redeem_limit_accrues_to_the_given_timestamp(
        #[case] elapsed: u64,
        #[case] expected: u128,
    ) {
        let usds = token("0xdc035d45d973e3ec169d2276ddab16f1e407384f", "USDS", 18);
        let stusds = token("0x99cd4ec3f88a45940936f469e4bb72a2a701eeb9", "stUSDS", 18);
        let timestamp = 1793689739;
        let block = BlockHeader {
            number: 26332682,
            hash: Bytes::from_str(
                "0xaf14ba2c3bc28c67197fbf5b38f3e2f3aed42b174f86e612ea219308a670a2bd",
            )
            .unwrap(),
            timestamp,
            ..Default::default()
        };

        let state = decode_at(
            &stusds.address,
            &usds,
            &stusds,
            &rpc_engine(block),
            Some(timestamp + elapsed),
        )
        .expect("decoding failed");

        let (max_shares_in, _) = state
            .get_limits(stusds.address, usds.address)
            .expect("limits");
        assert_eq!(max_shares_in, BigUint::from(expected));
    }
}
