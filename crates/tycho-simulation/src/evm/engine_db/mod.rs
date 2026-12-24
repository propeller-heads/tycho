use std::{collections::HashMap, fmt::Debug};

use alloy::primitives::{Address, U160};
use revm::{primitives::KECCAK_EMPTY, state::AccountInfo, DatabaseRef};
use tycho_client::feed::BlockHeader;
use tycho_common::simulation::errors::SimulationError;

use crate::evm::{
    engine_db::{
        engine_db_interface::EngineDatabaseInterface,
        tycho_db::{PreCachedDB, PreCachedDBError},
    },
    simulation::SimulationEngine,
    tycho_models::{AccountUpdate, ChangeType, ResponseAccount},
};

pub mod engine_db_interface;
pub mod simulation_db;
pub mod tycho_db;
pub mod utils;

pub static SHARED_TYCHO_DB: std::sync::LazyLock<PreCachedDB> = std::sync::LazyLock::new(|| {
    PreCachedDB::new().unwrap_or_else(|err| panic!("Failed to create PreCachedDB: {err}"))
});

/// Creates a simulation engine.
///
/// # Parameters
///
/// - `trace`: Whether to trace calls. Only meant for debugging purposes, might print a lot of data
///   to stdout.
pub fn create_engine<D: EngineDatabaseInterface + Clone + Debug>(
    db: D,
    trace: bool,
) -> Result<SimulationEngine<D>, SimulationError>
where
    <D as EngineDatabaseInterface>::Error: Debug,
    <D as DatabaseRef>::Error: Debug,
{
    let engine = SimulationEngine::new(db, trace);

    let zero_account_info =
        AccountInfo { balance: Default::default(), nonce: 0, code_hash: KECCAK_EMPTY, code: None };

    // Accounts necessary for enabling pre-compilation are initialized by default.
    engine
        .state
        .init_account(Address::ZERO, zero_account_info.clone(), None, false)
        .map_err(|e| {
            SimulationError::FatalError(format!("Failed to init zero address: {:?}", e))
        })?;

    engine
        .state
        .init_account(Address::from(U160::from(4)), zero_account_info, None, false)
        .map_err(|e| {
            SimulationError::FatalError(format!(
                "Failed to init ecrecover precompile address: {:?}",
                e
            ))
        })?;

    Ok(engine)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "public API; taking &PreCachedDB is a breaking change"
)]
pub fn update_engine(
    db: PreCachedDB,
    block: Option<BlockHeader>,
    vm_storage: Option<HashMap<Address, ResponseAccount>>,
    account_updates: HashMap<Address, AccountUpdate>,
) -> Result<Vec<AccountUpdate>, PreCachedDBError> {
    if let Some(block) = block {
        let vm_updates = collect_engine_updates(vm_storage, account_updates);
        if !vm_updates.is_empty() {
            db.update(vm_updates.clone(), Some(block))?;
        }
        Ok(vm_updates)
    } else {
        Ok(vec![])
    }
}

pub(crate) fn apply_engine_updates(
    db: &PreCachedDB,
    block: Option<BlockHeader>,
    vm_storage: Option<HashMap<Address, ResponseAccount>>,
    account_updates: HashMap<Address, AccountUpdate>,
) -> Result<(), PreCachedDBError> {
    if let Some(block) = block {
        let vm_updates = collect_engine_updates(vm_storage, account_updates);
        if !vm_updates.is_empty() {
            db.update(vm_updates, Some(block))?;
        }
    }
    Ok(())
}

fn collect_engine_updates(
    vm_storage: Option<HashMap<Address, ResponseAccount>>,
    account_updates: HashMap<Address, AccountUpdate>,
) -> Vec<AccountUpdate> {
    let mut vm_updates = Vec::with_capacity(
        account_updates.len() +
            vm_storage
                .as_ref()
                .map_or(0, HashMap::len),
    );
    vm_updates.extend(account_updates.into_values());
    if let Some(vm_storage) = vm_storage {
        for account in vm_storage.into_values() {
            vm_updates.push(AccountUpdate {
                address: account.address,
                chain: account.chain,
                slots: account.slots,
                balance: Some(account.native_balance),
                code: Some(account.code),
                change: ChangeType::Creation,
            });
        }
    }
    vm_updates
}
