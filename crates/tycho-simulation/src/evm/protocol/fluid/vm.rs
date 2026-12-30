use std::{collections::HashMap, fmt::Debug};

use alloy::{core::sol, dyn_abi::SolType, primitives::U256, sol_types::SolCall};
use revm::DatabaseRef;
use tycho_common::{
    models::{token::Token, Address},
    simulation::errors::SimulationError,
    Bytes,
};

use crate::evm::{
    engine_db::engine_db_interface::EngineDatabaseInterface,
    protocol::{
        fluid::{
            v1::{LiquidityState, LiquidityTokenData, PositionMode},
            FluidV1,
        },
        vm::utils::get_storage_slot_index_at_key,
    },
    simulation::{BlockEnvOverrides, SimulationEngine, SimulationParameters},
    ContractCompiler,
};

sol! {
    struct CollateralReserves {
        uint token0RealReserves;
        uint token1RealReserves;
        uint token0ImaginaryReserves;
        uint token1ImaginaryReserves;
    }

    struct DebtReserves {
        uint token0Debt;
        uint token1Debt;
        uint token0RealReserves;
        uint token1RealReserves;
        uint token0ImaginaryReserves;
        uint token1ImaginaryReserves;
    }

    struct TokenLimit {
        uint256 available; // maximum available swap amount
        uint256 expandsTo; // maximum amount the available swap amount expands to
        uint256 expandDuration; // duration for `available` to grow to `expandsTo`
    }

    struct DexLimits {
        TokenLimit withdrawableToken0;
        TokenLimit withdrawableToken1;
        TokenLimit borrowableToken0;
        TokenLimit borrowableToken1;
    }

    struct PoolWithReserves {
        address pool;
        address token0;
        address token1;
        uint256 fee;
        uint256 centerPrice;
        CollateralReserves collateralReserves;
        DebtReserves debtReserves;
        DexLimits limits;
    }

    function getPoolReservesAdjusted(address pool_) public returns (PoolWithReserves memory poolReserves_);
}

/// Attribute carrying the resolver's ABI-encoded `PoolWithReserves` output.
///
/// The indexer emits it where it reads each pool itself. A pending block's state is not in the
/// indexed VM storage either, so an indexer that has already called the resolver under that
/// block's overrides passes the output through this attribute instead.
pub const POOL_RESERVES_ADJUSTED_ATTRIBUTE: &str = "pool_reserves_adjusted";
/// Attribute carrying the target block's timestamp as an eight-byte big-endian `u64`.
pub const BLOCK_TIMESTAMP_ATTRIBUTE: &str = "block_timestamp";
/// Attribute carrying the storage words Liquidity's swap checks read for the pool, where the
/// indexer reads them itself (see [`decode_liquidity_storage`]).
pub const LIQUIDITY_STORAGE_ATTRIBUTE: &str = "liquidity_storage";
/// Length of one `liquidity_storage` record: account, slot and value.
const LIQUIDITY_STORAGE_RECORD_LEN: usize = 20 + 32 + 32;
/// Tycho's pause flag, set by Fluid's swap-and-arbitrage pause or by the indexer.
pub const PAUSED_ATTRIBUTE: &str = "paused";

/// Reads Tycho's pause flag: only `[1]`, Fluid's swap-and-arbitrage pause, pauses the pool. The
/// indexer's tracing-error pause (`[2]`) is ignored: when one pool's trace fails, the indexer
/// pauses every pool behind the shared resolver entrypoint, most of which still trade.
pub fn decode_paused(value: &Bytes) -> bool {
    matches!(value.as_ref(), [1])
}

/// Encodes Fluid resolver output and its block timestamp as pending-state attributes.
pub fn pending_state_attributes(reserves: Vec<u8>, block_timestamp: u64) -> [(String, Bytes); 2] {
    [
        (POOL_RESERVES_ADJUSTED_ATTRIBUTE.to_string(), Bytes::from(reserves)),
        (
            BLOCK_TIMESTAMP_ATTRIBUTE.to_string(),
            Bytes::from(block_timestamp.to_be_bytes().to_vec()),
        ),
    ]
}

/// The pool state decoded from the resolver's `getPoolReservesAdjusted` return bytes.
#[derive(Debug, PartialEq)]
pub(super) struct FluidPoolState {
    pub(super) collateral_reserves: super::v1::CollateralReserves,
    pub(super) debt_reserves: super::v1::DebtReserves,
    pub(super) dex_limits: super::v1::DexLimits,
    pub(super) center_price: U256,
    pub(super) fee: U256,
    pub(super) sync_time: u64,
}

pub fn decode_from_vm<D: EngineDatabaseInterface + Clone + Debug>(
    pool: &Address,
    token0: &Token,
    token1: &Token,
    resolver_address: &[u8],
    vm: &SimulationEngine<D>,
) -> Result<FluidV1, SimulationError>
where
    <D as DatabaseRef>::Error: Debug,
    <D as EngineDatabaseInterface>::Error: Debug,
{
    let state = fetch_pool_state(pool, resolver_address, vm)?;
    let liquidity =
        read_liquidity_state(pool, FluidV1::sorted_liquidity_token_keys(token0, token1), vm)?;
    Ok(FluidV1::new(
        pool,
        token0,
        token1,
        state.collateral_reserves,
        state.debt_reserves,
        state.dex_limits,
        state.center_price,
        state.fee,
        state.sync_time,
        liquidity,
    ))
}

/// Fluid Liquidity, at the same address on every chain Fluid runs on.
const LIQUIDITY: alloy::primitives::Address =
    alloy::primitives::address!("52Aa899454998Be5b000Ad077a46Bbe360F4e497");
/// Liquidity's mapping slots of `_exchangePricesAndConfig`, `_totalAmounts` and `_configs2`.
const EXCHANGE_PRICES_AND_CONFIG_SLOT: u8 = 5;
const TOTAL_AMOUNTS_SLOT: u8 = 7;
const CONFIGS2_SLOT: u8 = 11;
/// Liquidity's mapping slots of `_userSupplyData` and `_userBorrowData`, keyed by user, then
/// token.
const USER_SUPPLY_DATA_SLOT: u8 = 8;
const USER_BORROW_DATA_SLOT: u8 = 9;
/// Storage slots of the dex's `dexVariables` and `dexVariables2`.
const DEX_VARIABLES_SLOT: U256 = U256::ZERO;
const DEX_VARIABLES2_SLOT: U256 = U256::from_limbs([1, 0, 0, 0]);
/// Bit offset and mask of the revenue cut (percent of the fee) in `dexVariables2`.
const REVENUE_CUT_SHIFT: usize = 19;
const REVENUE_CUT_MASK: U256 = U256::from_limbs([0x7f, 0, 0, 0]);

/// Reads [`liquidity_state`] from the engine's database. Tycho indexes Liquidity in full, and
/// the resolver reads both dex slots, so all of it is there.
pub(super) fn read_liquidity_state<D: EngineDatabaseInterface + Clone + Debug>(
    pool: &Address,
    token_keys: [&[u8]; 2],
    engine: &SimulationEngine<D>,
) -> Result<LiquidityState, SimulationError>
where
    <D as DatabaseRef>::Error: Debug,
    <D as EngineDatabaseInterface>::Error: Debug,
{
    liquidity_state(pool, token_keys, |account, slot| {
        engine
            .state
            .storage_ref(account, slot)
            .map_err(|e| {
                SimulationError::FatalError(format!(
                    "Failed to read slot {slot:#x} of {account} for Fluid pool 0x{pool:x}: {e:?}"
                ))
            })
    })
}

/// Reads [`liquidity_state`] from the indexer's `liquidity_storage` attribute: 84-byte records of
/// account (20 bytes), slot (32, big-endian) and value (32, big-endian). A slot the state needs
/// and the attribute lacks is an error.
pub(super) fn decode_liquidity_storage(
    pool: &Address,
    token_keys: [&[u8]; 2],
    records: &Bytes,
) -> Result<LiquidityState, SimulationError> {
    let (records_by_slot, partial) = records.as_chunks::<LIQUIDITY_STORAGE_RECORD_LEN>();
    if !partial.is_empty() {
        return Err(SimulationError::FatalError(format!(
            "Fluid pool {pool} liquidity_storage is {} bytes, not a multiple of \
             {LIQUIDITY_STORAGE_RECORD_LEN}",
            records.len()
        )));
    }
    let mut words = HashMap::new();
    for record in records_by_slot {
        let (account, rest) = record.split_at(20);
        let (slot, value) = rest.split_at(32);
        words.insert(
            (alloy::primitives::Address::from_slice(account), U256::from_be_slice(slot)),
            U256::from_be_slice(value),
        );
    }
    liquidity_state(pool, token_keys, |account, slot| {
        words
            .get(&(account, slot))
            .copied()
            .ok_or_else(|| {
                SimulationError::FatalError(format!(
                    "Fluid pool {pool} liquidity_storage lacks slot {slot:#x} of {account}"
                ))
            })
    })
}

/// Builds what Liquidity's operate checks and the dex's oracle check need for `pool` and its
/// tokens (Liquidity's keys, in the state's token order) from the storage words `read` returns:
/// the dex's revenue cut and `dexVariables` (stored center price and oracle prices) from its own
/// storage, and each token's totals and config and the dex's supply and borrow modes from
/// Liquidity's.
fn liquidity_state(
    pool: &Address,
    token_keys: [&[u8]; 2],
    read: impl Fn(alloy::primitives::Address, U256) -> Result<U256, SimulationError>,
) -> Result<LiquidityState, SimulationError> {
    let dex = parse_address(pool, "pool id")?;
    let read_token = |key: &[u8]| -> Result<LiquidityTokenData, SimulationError> {
        let token = parse_address(key, "token")?;
        let read_mapping = |mapping_slot: U256| {
            let slot =
                get_storage_slot_index_at_key(token, mapping_slot, ContractCompiler::Solidity);
            read(LIQUIDITY, slot)
        };
        let read_dex_position = |mapping_slot: u8| {
            let dex_slot = get_storage_slot_index_at_key(
                dex,
                U256::from(mapping_slot),
                ContractCompiler::Solidity,
            );
            read_mapping(dex_slot).map(PositionMode::of_user_data)
        };
        Ok(LiquidityTokenData {
            exchange_prices_and_config: read_mapping(U256::from(EXCHANGE_PRICES_AND_CONFIG_SLOT))?,
            total_amounts: read_mapping(U256::from(TOTAL_AMOUNTS_SLOT))?,
            configs2: read_mapping(U256::from(CONFIGS2_SLOT))?,
            swap_borrowed: U256::ZERO,
            swap_withdrawn: U256::ZERO,
            dex_supply_mode: read_dex_position(USER_SUPPLY_DATA_SLOT)?,
            dex_borrow_mode: read_dex_position(USER_BORROW_DATA_SLOT)?,
            swap_mode_totals: None,
        })
    };
    let dex_variables2 = read(dex, DEX_VARIABLES2_SLOT)?;
    Ok(LiquidityState::new(
        (dex_variables2 >> REVENUE_CUT_SHIFT) & REVENUE_CUT_MASK,
        read(dex, DEX_VARIABLES_SLOT)?,
        [read_token(token_keys[0])?, read_token(token_keys[1])?],
    ))
}

fn parse_address(bytes: &[u8], what: &str) -> Result<alloy::primitives::Address, SimulationError> {
    alloy::primitives::Address::try_from(bytes).map_err(|e| {
        SimulationError::FatalError(format!(
            "Fluid {what} 0x{} is not an address: {e}",
            hex::encode(bytes)
        ))
    })
}

/// State the resolver call runs against, overriding what the engine's database holds.
/// `Default` overrides nothing and reads confirmed state.
///
/// To read the state a pending block leaves behind, set `block` to that block's number and
/// timestamp. Fluid's limits expand with on-chain time, so the parent block's clock reads them
/// wrong.
#[derive(Debug, Clone, Default)]
pub struct ResolverOverrides {
    pub storage: Option<HashMap<alloy::primitives::Address, HashMap<U256, U256>>>,
    pub native_balances: Option<HashMap<alloy::primitives::Address, U256>>,
    pub block: Option<BlockEnvOverrides>,
}

/// Calls the reserves resolver for `pool` and returns the raw ABI-encoded return bytes.
///
/// Takes `overrides` by reference so one override set can be built once and reused across
/// every pool priced against the same pending block.
pub fn call_resolver<D: EngineDatabaseInterface + Clone + Debug>(
    pool: &Address,
    resolver_address: &[u8],
    engine: &SimulationEngine<D>,
    overrides: &ResolverOverrides,
) -> Result<Vec<u8>, SimulationError>
where
    <D as DatabaseRef>::Error: Debug,
    <D as EngineDatabaseInterface>::Error: Debug,
{
    let reserves_call = getPoolReservesAdjustedCall {
        pool_: alloy::primitives::Address::from_slice(pool.as_ref()),
    };
    let data = reserves_call.abi_encode();

    let to = alloy::primitives::Address::from_slice(resolver_address);
    let params = SimulationParameters {
        caller: alloy::primitives::Address::ZERO,
        to,
        data,
        overrides: overrides.storage.clone(),
        block_overrides: overrides.block.clone(),
        native_balance_overrides: overrides.native_balances.clone(),
        ..Default::default()
    };

    let res = engine
        .simulate(&params)
        .map_err(|e| SimulationError::FatalError(format!("{e}")))?;
    Ok(res.result.to_vec())
}

/// Calls the reserves resolver for `pool` against confirmed state and decodes the result,
/// stamping `sync_time` from the engine's current block.
pub(super) fn fetch_pool_state<D: EngineDatabaseInterface + Clone + Debug>(
    pool: &Address,
    resolver_address: &[u8],
    engine: &SimulationEngine<D>,
) -> Result<FluidPoolState, SimulationError>
where
    <D as DatabaseRef>::Error: Debug,
    <D as EngineDatabaseInterface>::Error: Debug,
{
    let bytes = call_resolver(pool, resolver_address, engine, &ResolverOverrides::default())?;
    let sync_time = engine
        .state
        .get_current_block()
        .ok_or_else(|| {
            SimulationError::FatalError(format!(
                "VM block not set while decoding state for FluidV1: 0x{:x}",
                pool
            ))
        })?
        .timestamp;
    decode_reserves(&bytes, sync_time)
}

/// Decodes the resolver's ABI-encoded `PoolWithReserves` return bytes into pool state fields,
/// stamping `sync_time` as the moment the reserves were observed.
pub(super) fn decode_reserves(
    bytes: &[u8],
    sync_time: u64,
) -> Result<FluidPoolState, SimulationError> {
    let pool_w_reserves = PoolWithReserves::abi_decode(bytes).map_err(|e| {
        SimulationError::FatalError(format!(
            "Failed to decode pool reserves: {e} 0x{encoded}",
            encoded = hex::encode(bytes)
        ))
    })?;
    Ok(FluidPoolState {
        collateral_reserves: super::v1::CollateralReserves {
            token0_real_reserves: pool_w_reserves
                .collateralReserves
                .token0RealReserves,
            token1_real_reserves: pool_w_reserves
                .collateralReserves
                .token1RealReserves,
            token0_imaginary_reserves: pool_w_reserves
                .collateralReserves
                .token0ImaginaryReserves,
            token1_imaginary_reserves: pool_w_reserves
                .collateralReserves
                .token1ImaginaryReserves,
        },
        debt_reserves: super::v1::DebtReserves {
            token0_real_reserves: pool_w_reserves
                .debtReserves
                .token0RealReserves,
            token1_real_reserves: pool_w_reserves
                .debtReserves
                .token1RealReserves,
            token0_imaginary_reserves: pool_w_reserves
                .debtReserves
                .token0ImaginaryReserves,
            token1_imaginary_reserves: pool_w_reserves
                .debtReserves
                .token1ImaginaryReserves,
            token0_debt: pool_w_reserves.debtReserves.token0Debt,
            token1_debt: pool_w_reserves.debtReserves.token1Debt,
        },
        dex_limits: super::v1::DexLimits {
            borrowable_token0: super::v1::TokenLimit {
                available: pool_w_reserves
                    .limits
                    .borrowableToken0
                    .available,
                expands_to: pool_w_reserves
                    .limits
                    .borrowableToken0
                    .expandsTo,
                expand_duration: pool_w_reserves
                    .limits
                    .borrowableToken0
                    .expandDuration,
            },
            borrowable_token1: super::v1::TokenLimit {
                available: pool_w_reserves
                    .limits
                    .borrowableToken1
                    .available,
                expands_to: pool_w_reserves
                    .limits
                    .borrowableToken1
                    .expandsTo,
                expand_duration: pool_w_reserves
                    .limits
                    .borrowableToken1
                    .expandDuration,
            },
            withdrawable_token0: super::v1::TokenLimit {
                available: pool_w_reserves
                    .limits
                    .withdrawableToken0
                    .available,
                expands_to: pool_w_reserves
                    .limits
                    .withdrawableToken0
                    .expandsTo,
                expand_duration: pool_w_reserves
                    .limits
                    .withdrawableToken0
                    .expandDuration,
            },
            withdrawable_token1: super::v1::TokenLimit {
                available: pool_w_reserves
                    .limits
                    .withdrawableToken1
                    .available,
                expands_to: pool_w_reserves
                    .limits
                    .withdrawableToken1
                    .expandsTo,
                expand_duration: pool_w_reserves
                    .limits
                    .withdrawableToken1
                    .expandDuration,
            },
        },
        center_price: pool_w_reserves.centerPrice,
        fee: pool_w_reserves.fee,
        sync_time,
    })
}

/// A `PoolWithReserves` sample with distinct values per field, so decode tests can detect
/// any field-mapping mixup.
#[cfg(test)]
pub(super) fn sample_pool_with_reserves() -> PoolWithReserves {
    PoolWithReserves {
        pool: alloy::primitives::Address::ZERO,
        token0: alloy::primitives::Address::ZERO,
        token1: alloy::primitives::Address::ZERO,
        fee: U256::from(41u64),
        centerPrice: U256::from(42u64),
        collateralReserves: CollateralReserves {
            token0RealReserves: U256::from(1u64),
            token1RealReserves: U256::from(2u64),
            token0ImaginaryReserves: U256::from(3u64),
            token1ImaginaryReserves: U256::from(4u64),
        },
        debtReserves: DebtReserves {
            token0Debt: U256::from(11u64),
            token1Debt: U256::from(12u64),
            token0RealReserves: U256::from(13u64),
            token1RealReserves: U256::from(14u64),
            token0ImaginaryReserves: U256::from(15u64),
            token1ImaginaryReserves: U256::from(16u64),
        },
        limits: DexLimits {
            withdrawableToken0: TokenLimit {
                available: U256::from(21u64),
                expandsTo: U256::from(22u64),
                expandDuration: U256::from(23u64),
            },
            withdrawableToken1: TokenLimit {
                available: U256::from(24u64),
                expandsTo: U256::from(25u64),
                expandDuration: U256::from(26u64),
            },
            borrowableToken0: TokenLimit {
                available: U256::from(27u64),
                expandsTo: U256::from(28u64),
                expandDuration: U256::from(29u64),
            },
            borrowableToken1: TokenLimit {
                available: U256::from(30u64),
                expandsTo: U256::from(31u64),
                expandDuration: U256::from(32u64),
            },
        },
    }
}

/// The `FluidPoolState` that decoding [`sample_pool_with_reserves`] must produce.
#[cfg(test)]
pub(super) fn sample_pool_state(sync_time: u64) -> FluidPoolState {
    FluidPoolState {
        collateral_reserves: super::v1::CollateralReserves {
            token0_real_reserves: U256::from(1u64),
            token1_real_reserves: U256::from(2u64),
            token0_imaginary_reserves: U256::from(3u64),
            token1_imaginary_reserves: U256::from(4u64),
        },
        debt_reserves: super::v1::DebtReserves {
            token0_real_reserves: U256::from(13u64),
            token1_real_reserves: U256::from(14u64),
            token0_imaginary_reserves: U256::from(15u64),
            token1_imaginary_reserves: U256::from(16u64),
            token0_debt: U256::from(11u64),
            token1_debt: U256::from(12u64),
        },
        dex_limits: super::v1::DexLimits {
            borrowable_token0: super::v1::TokenLimit {
                available: U256::from(27u64),
                expands_to: U256::from(28u64),
                expand_duration: U256::from(29u64),
            },
            borrowable_token1: super::v1::TokenLimit {
                available: U256::from(30u64),
                expands_to: U256::from(31u64),
                expand_duration: U256::from(32u64),
            },
            withdrawable_token0: super::v1::TokenLimit {
                available: U256::from(21u64),
                expands_to: U256::from(22u64),
                expand_duration: U256::from(23u64),
            },
            withdrawable_token1: super::v1::TokenLimit {
                available: U256::from(24u64),
                expands_to: U256::from(25u64),
                expand_duration: U256::from(26u64),
            },
        },
        center_price: U256::from(42u64),
        fee: U256::from(41u64),
        sync_time,
    }
}

/// A `liquidity_storage` attribute for `pool` and its tokens' Liquidity keys, holding `value` of
/// each slot the state reads.
#[cfg(test)]
pub(super) fn sample_liquidity_storage(
    pool: &Address,
    token_keys: [&[u8]; 2],
    value: impl Fn(alloy::primitives::Address, U256) -> U256,
) -> Bytes {
    let records = std::cell::RefCell::new(Vec::new());
    liquidity_state(pool, token_keys, |account, slot| {
        let word = value(account, slot);
        let mut records = records.borrow_mut();
        records.extend_from_slice(account.as_slice());
        records.extend_from_slice(&slot.to_be_bytes::<32>());
        records.extend_from_slice(&word.to_be_bytes::<32>());
        Ok(word)
    })
    .expect("pool and token keys are addresses");
    Bytes::from(records.into_inner())
}

#[cfg(test)]
mod test {
    use std::{collections::HashMap, str::FromStr};

    use alloy::{primitives::U256, sol_types::SolValue};
    use revm::state::{AccountInfo, Bytecode};
    use tycho_client::feed::BlockHeader;
    use tycho_common::{
        models::{token::Token, Chain},
        Bytes,
    };

    use crate::evm::{
        engine_db::{
            engine_db_interface::EngineDatabaseInterface,
            simulation_db::SimulationDB,
            tycho_db::PreCachedDB,
            utils::{get_client, get_runtime},
        },
        protocol::fluid::{
            v1::PositionMode,
            vm::{
                call_resolver, decode_from_vm, decode_reserves, pending_state_attributes,
                ResolverOverrides, BLOCK_TIMESTAMP_ATTRIBUTE, POOL_RESERVES_ADJUSTED_ATTRIBUTE,
            },
        },
        simulation::{BlockEnvOverrides, SimulationEngine},
    };

    #[test]
    #[ignore = "Requires RPC_URL to be set in environment variables or .env file"]
    fn test_decode_simulation_db() {
        let wsteth = Token::new(
            &Bytes::from_str("0x7f39C581F595B53c5cb19bD0b3f8dA6c935E2Ca0").unwrap(),
            "wsteth",
            18,
            0,
            &[Some(20000)],
            Chain::Ethereum,
            100,
        );
        let eth = Token::new(
            &Bytes::from_str("0xEeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE").unwrap(),
            "ETH",
            18,
            0,
            &[Some(2000)],
            Chain::Ethereum,
            100,
        );

        let block = BlockHeader {
            number: 23526115,
            hash: Bytes::from_str(
                "0xfe5df4d77d2e4ce5660f2329084d5ef238b6671bdcf961ce0a510071af7a2275",
            )
            .unwrap(),
            timestamp: 1759842947,
            ..Default::default()
        };
        let mut db = SimulationDB::new(get_client(None).unwrap(), get_runtime().unwrap(), None);
        db.set_block(Some(block));
        let vm = SimulationEngine::new(db, false);

        decode_from_vm(
            &Bytes::from("0x0B1a513ee24972DAEf112bC777a5610d4325C9e7"),
            &wsteth,
            &eth,
            &Bytes::from("0xC93876C0EEd99645DD53937b25433e311881A27C"),
            &vm,
        )
        .expect("decoding failed");
    }

    #[test]
    fn test_decode_reserves() {
        let encoded = SolValue::abi_encode(&super::sample_pool_with_reserves());

        let fields = decode_reserves(&encoded, 1_700_000_000).expect("decoding failed");

        assert_eq!(fields, super::sample_pool_state(1_700_000_000));
    }

    const SELFBALANCE: u8 = 0x47;
    const NUMBER: u8 = 0x43;
    const TIMESTAMP: u8 = 0x42;

    fn bytecode_reporting_engine(
        resolver: alloy::primitives::Address,
        bytecode: Vec<u8>,
    ) -> SimulationEngine<SimulationDB<crate::evm::engine_db::simulation_db::EVMProvider>> {
        let bytecode = Bytecode::new_raw(alloy::primitives::Bytes::from(bytecode));
        let mut db = SimulationDB::new(get_client(None).unwrap(), get_runtime().unwrap(), None);
        db.init_account(
            resolver,
            AccountInfo::new(U256::ZERO, 0, bytecode.hash_slow(), bytecode),
            None,
            true,
        )
        .expect("failed to init resolver account");
        db.init_account(alloy::primitives::Address::ZERO, AccountInfo::default(), None, true)
            .expect("failed to init caller account");
        db.set_block(Some(BlockHeader { number: 1, timestamp: 2, ..Default::default() }));
        SimulationEngine::new(db, false)
    }

    /// Reads chain words of the WBTC/cbBTC dex 0x3c0441b42195f4ad6aa9a0978e06096ea616cda7 at
    /// block 26598588 (`cast storage`), stored at the mapping keys `cast index address <token>
    /// 5|7|11` gives, and the dex's position words at `cast index address <token> $(cast index
    /// address <dex> 8|9)`.
    #[test]
    fn test_read_liquidity_state() {
        let word = |hex: &str| U256::from_str(hex).unwrap();
        let pool = alloy::primitives::address!("3c0441b42195f4ad6aa9a0978e06096ea616cda7");
        let wbtc = alloy::primitives::address!("2260FAC5E5542a773Aa44fBCfeDf7C193bc2C599");
        let cbbtc = alloy::primitives::address!("cbB7C0000aB88B473b1f5aFd9ef808440eed33Bf");
        let wbtc_prices = "0x00000000000000077bf3ccd9d80000075ba54a3461ac69858c0086aac3e8006e";
        let wbtc_totals = "0x0000000000000000000005818d56e600000000000000000000000833faf18000";
        let cbbtc_prices = "0x000000000000000773cecc92b00000075a87e9d7f9ac68cafc00806283e80006";
        let cbbtc_totals = "0x00000000000000000000003a2794ac0000000000000000000000062049fdab00";
        // `_configs2` is unset for both tokens at that block; a marker checks WBTC's key.
        let wbtc_configs2 = "0x2328";
        // The dex's `_userSupplyData` and `_userBorrowData` words: bit 0 set books them with
        // interest. A marker with bit 0 clear stands in for cbBTC's borrow word.
        let wbtc_supply = "0x0000000003c418000e104e20d634c2c6000000000000000000000001c4420a01";
        let wbtc_borrow = "0x00000e84677c18000e104e20d634c2c6000008e275333000000005ec4e7a6201";
        let cbbtc_supply = "0x0000000003c618000e104e20d634c2c60000000000000000000006e64d7cf601";
        let cbbtc_borrow = "0x2";
        let db = PreCachedDB::new().unwrap();
        db.init_account(
            pool,
            AccountInfo::default(),
            Some(HashMap::from([
                (
                    U256::ZERO,
                    word("0x000000000000000000070000f0d634c2c79cf84cba759dcbbd7c759dcbbd6474"),
                ),
                (
                    U256::ONE,
                    word("0x00edbb6ce76d46ce96a46000000000000000ffffff00000003e8003e80c800cb"),
                ),
            ])),
            true,
        )
        .expect("failed to init pool account");
        let liquidity_slots = [
            ("0x2f97bae778107453c9fa4e71a644cd0a05ed4723a03b3b8af2d1b088c870a29b", wbtc_prices),
            ("0x3f9b8dcb97128ce409f77600de29c63fea2c77a8987811b1205b1130b823c51f", wbtc_totals),
            ("0x41e46d0d786119b6332a6c3930e0a75af8e85d5f44b9dd87b484c015aefc2df5", wbtc_configs2),
            ("0x65712334a6cd5c4420e4fbfbf777a12bad4b6cb599c88eddb329888a71aba446", cbbtc_prices),
            ("0xb53c69e074591432553dc13a2ab9109fdfcaa2f89f04c66644fce0fd7bfeae8a", cbbtc_totals),
            ("0x4c963a24781ecdad234172093d5c3d8a0ba79cc48b1dce73a4388d3c1649b434", wbtc_supply),
            ("0xad02a2f803082225a74699195cb769dc66ddce79989e567137f644cf4a7e374c", wbtc_borrow),
            ("0xeacf12c8b06f31be4812f6fd8acf48bea5b3e0ae28eb4be40258e3d6f086ed54", cbbtc_supply),
            ("0x16d38c208d40dfaf8afae1023288be0b11c38b99ff23628fe065d27415d21b57", cbbtc_borrow),
        ];
        db.init_account(
            super::LIQUIDITY,
            AccountInfo::default(),
            Some(
                liquidity_slots
                    .iter()
                    .map(|(slot, value)| (word(slot), word(value)))
                    .collect(),
            ),
            true,
        )
        .expect("failed to init Liquidity account");
        let engine = SimulationEngine::new(db, false);

        let state = super::read_liquidity_state(
            &Bytes::from(pool.as_slice()),
            [wbtc.as_slice(), cbbtc.as_slice()],
            &engine,
        )
        .unwrap();

        // A 25% revenue cut, per DexT1's `dexVariables2` layout.
        assert_eq!(state.revenue_cut_percent, U256::from(25u8));
        // The resolver's `centerPrice` at that block, which no shift had moved off the stored one.
        assert_eq!(state.stored_center_price, word("998499999848481969944920064"));
        let [wbtc_state, cbbtc_state] = &state.tokens;
        assert_eq!(wbtc_state.exchange_prices_and_config, word(wbtc_prices));
        assert_eq!(wbtc_state.total_amounts, word(wbtc_totals));
        assert_eq!(wbtc_state.configs2, word(wbtc_configs2));
        assert_eq!(cbbtc_state.exchange_prices_and_config, word(cbbtc_prices));
        assert_eq!(cbbtc_state.total_amounts, word(cbbtc_totals));
        assert_eq!(cbbtc_state.configs2, U256::ZERO);
        assert_eq!(wbtc_state.dex_supply_mode, PositionMode::WithInterest);
        assert_eq!(wbtc_state.dex_borrow_mode, PositionMode::WithInterest);
        assert_eq!(cbbtc_state.dex_supply_mode, PositionMode::WithInterest);
        assert_eq!(cbbtc_state.dex_borrow_mode, PositionMode::InterestFree);
    }

    /// Returns the value pushed by `opcode` from the resolver execution environment.
    fn opcode_reporting_engine(
        resolver: alloy::primitives::Address,
        opcode: u8,
    ) -> SimulationEngine<SimulationDB<crate::evm::engine_db::simulation_db::EVMProvider>> {
        bytecode_reporting_engine(
            resolver,
            vec![opcode, 0x60, 0x00, 0x52, 0x60, 0x20, 0x60, 0x00, 0xf3],
        )
    }

    #[test]
    fn test_pending_state_attributes() {
        let attributes = HashMap::from(pending_state_attributes(vec![1, 2, 3], 42));

        assert_eq!(
            attributes.get(POOL_RESERVES_ADJUSTED_ATTRIBUTE),
            Some(&Bytes::from(vec![1, 2, 3]))
        );
        assert_eq!(
            attributes.get(BLOCK_TIMESTAMP_ATTRIBUTE),
            Some(&Bytes::from(42_u64.to_be_bytes().to_vec()))
        );
    }

    #[test]
    #[ignore = "Requires RPC_URL to be set in environment variables or .env file"]
    fn test_call_resolver_applies_native_balance_override() {
        let resolver = Bytes::from("0xC93876C0EEd99645DD53937b25433e311881A27C");
        let resolver_address = alloy::primitives::Address::from_slice(resolver.as_ref());
        let engine = opcode_reporting_engine(resolver_address, SELFBALANCE);
        let pool = Bytes::from("0x0B1a513ee24972DAEf112bC777a5610d4325C9e7");
        let pending_balance = U256::from(4_200_000_000_000_000_000u64);

        let confirmed = call_resolver(&pool, &resolver, &engine, &ResolverOverrides::default())
            .expect("resolver call failed");
        let pending = call_resolver(
            &pool,
            &resolver,
            &engine,
            &ResolverOverrides {
                native_balances: Some(HashMap::from([(resolver_address, pending_balance)])),
                ..Default::default()
            },
        )
        .expect("resolver call failed");

        assert_eq!(
            U256::from_be_slice(&confirmed),
            U256::ZERO,
            "Without an override the resolver must see the confirmed balance."
        );
        assert_eq!(
            U256::from_be_slice(&pending),
            pending_balance,
            "The overridden balance must reach the resolver's execution."
        );
    }

    #[test]
    #[ignore = "Requires RPC_URL to be set in environment variables or .env file"]
    fn test_call_resolver_applies_block_env_overrides() {
        let resolver = Bytes::from("0xC93876C0EEd99645DD53937b25433e311881A27C");
        let resolver_address = alloy::primitives::Address::from_slice(resolver.as_ref());
        let pool = Bytes::from("0x0B1a513ee24972DAEf112bC777a5610d4325C9e7");
        let overrides = ResolverOverrides {
            block: Some(BlockEnvOverrides {
                number: Some(23_526_115),
                timestamp: Some(1_759_842_947),
            }),
            ..Default::default()
        };

        let number = call_resolver(
            &pool,
            &resolver,
            &opcode_reporting_engine(resolver_address, NUMBER),
            &overrides,
        )
        .expect("resolver call failed");
        let timestamp = call_resolver(
            &pool,
            &resolver,
            &opcode_reporting_engine(resolver_address, TIMESTAMP),
            &overrides,
        )
        .expect("resolver call failed");

        assert_eq!(
            U256::from_be_slice(&number),
            U256::from(23_526_115),
            "The overridden block number must reach the resolver's execution."
        );
        assert_eq!(
            U256::from_be_slice(&timestamp),
            U256::from(1_759_842_947),
            "The overridden block timestamp must reach the resolver's execution."
        );
    }

    #[test]
    #[ignore = "Requires RPC_URL to be set in environment variables or .env file"]
    fn test_call_resolver_without_overrides_reads_confirmed_block() {
        let resolver = Bytes::from("0xC93876C0EEd99645DD53937b25433e311881A27C");
        let resolver_address = alloy::primitives::Address::from_slice(resolver.as_ref());
        let pool = Bytes::from("0x0B1a513ee24972DAEf112bC777a5610d4325C9e7");

        let number = call_resolver(
            &pool,
            &resolver,
            &opcode_reporting_engine(resolver_address, NUMBER),
            &ResolverOverrides::default(),
        )
        .expect("resolver call failed");

        assert_eq!(
            U256::from_be_slice(&number),
            U256::ONE,
            "Default overrides must leave the engine's confirmed block in place."
        );
    }

    #[test]
    #[ignore = "Requires RPC_URL to be set in environment variables or .env file"]
    fn test_call_resolver_applies_storage_override() {
        let resolver = Bytes::from("0xC93876C0EEd99645DD53937b25433e311881A27C");
        let resolver_address = alloy::primitives::Address::from_slice(resolver.as_ref());
        let pool = Bytes::from("0x0B1a513ee24972DAEf112bC777a5610d4325C9e7");
        let expected = U256::from(123);
        let engine = bytecode_reporting_engine(
            resolver_address,
            vec![
                0x60, 0x00, // PUSH1 0
                0x54, // SLOAD
                0x60, 0x00, // PUSH1 0
                0x52, // MSTORE
                0x60, 0x20, // PUSH1 32
                0x60, 0x00, // PUSH1 0
                0xf3, // RETURN
            ],
        );
        let overrides = ResolverOverrides {
            storage: Some(HashMap::from([(
                resolver_address,
                HashMap::from([(U256::ZERO, expected)]),
            )])),
            ..Default::default()
        };

        let result =
            call_resolver(&pool, &resolver, &engine, &overrides).expect("resolver call failed");

        assert_eq!(U256::from_be_slice(&result), expected);
    }

    #[test]
    fn test_decode_reserves_truncated_bytes() {
        let encoded = SolValue::abi_encode(&super::sample_pool_with_reserves());

        let result = decode_reserves(&encoded[..encoded.len() - 32], 1_700_000_000);

        assert!(result.is_err(), "truncated resolver bytes must fail to decode");
    }

    fn wbtc_cbbtc_storage() -> (Bytes, [alloy::primitives::Address; 2], Bytes) {
        let pool = Bytes::from_str("0x3c0441b42195f4ad6aa9a0978e06096ea616cda7").unwrap();
        let tokens = [
            alloy::primitives::address!("2260FAC5E5542a773Aa44fBCfeDf7C193bc2C599"),
            alloy::primitives::address!("cbB7C0000aB88B473b1f5aFd9ef808440eed33Bf"),
        ];
        // A distinct word per slot: its low 64 bits.
        let records = super::sample_liquidity_storage(
            &pool,
            [tokens[0].as_slice(), tokens[1].as_slice()],
            |_, slot| U256::from(slot.as_limbs()[0]),
        );
        (pool, tokens, records)
    }

    #[test]
    fn decode_liquidity_storage_matches_the_engine_read() {
        let (pool, [wbtc, cbbtc], records) = wbtc_cbbtc_storage();
        let mut accounts: HashMap<alloy::primitives::Address, HashMap<U256, U256>> = HashMap::new();
        for record in records
            .as_chunks::<{ super::LIQUIDITY_STORAGE_RECORD_LEN }>()
            .0
        {
            accounts
                .entry(alloy::primitives::Address::from_slice(&record[..20]))
                .or_default()
                .insert(U256::from_be_slice(&record[20..52]), U256::from_be_slice(&record[52..]));
        }
        let db = PreCachedDB::new().unwrap();
        for (address, storage) in accounts {
            db.init_account(address, AccountInfo::default(), Some(storage), true)
                .unwrap();
        }
        let engine = SimulationEngine::new(db, false);
        let keys = [wbtc.as_slice(), cbbtc.as_slice()];

        let decoded = super::decode_liquidity_storage(&pool, keys, &records).unwrap();

        assert_eq!(decoded, super::read_liquidity_state(&pool, keys, &engine).unwrap());
    }

    #[test]
    fn decode_liquidity_storage_refuses_a_missing_slot() {
        let (pool, [wbtc, cbbtc], records) = wbtc_cbbtc_storage();
        let records =
            Bytes::from(records[..records.len() - super::LIQUIDITY_STORAGE_RECORD_LEN].to_vec());

        let error =
            super::decode_liquidity_storage(&pool, [wbtc.as_slice(), cbbtc.as_slice()], &records)
                .unwrap_err();

        assert!(error.to_string().contains("lacks slot"), "{error}");
    }

    #[test]
    fn decode_liquidity_storage_refuses_a_partial_record() {
        let (pool, [wbtc, cbbtc], records) = wbtc_cbbtc_storage();
        let mut records = records.to_vec();
        records.push(0);

        let error = super::decode_liquidity_storage(
            &pool,
            [wbtc.as_slice(), cbbtc.as_slice()],
            &Bytes::from(records),
        )
        .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("not a multiple of 84"),
            "{error}"
        );
    }
}
