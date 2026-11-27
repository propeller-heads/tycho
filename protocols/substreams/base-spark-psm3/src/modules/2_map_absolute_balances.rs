use alloy_primitives::Address;
use anyhow::Result;
use substreams::{
    scalar::BigInt,
    store::{StoreGet, StoreGetRaw},
};
use substreams_ethereum::pb::eth;
use tycho_substreams::{abi::erc20::functions::BalanceOf, prelude::*};

use crate::{
    config::{u256_to_bigint, Config, Tracking},
    modules::store_pocket::{pocket_of, pocket_sets},
};

/// The component's balances known as absolute values, each `BalanceDelta.delta` holding the
/// balance itself (`store_component_balances` sets them rather than adding them):
///
/// - in the anchor transaction, the configured seeds of all three tokens;
/// - in a block where the pocket moves, the new pocket's USDC, read with a post-block `balanceOf`
///   eth_call and placed at the block's last `PocketSet`. `setPocket` sends the old pocket's whole
///   balance to the new one, which may already hold USDC, so only a read gives its balance.
///   `map_balance_deltas` leaves USDC out of that block.
#[substreams::handlers::map]
pub fn map_absolute_balances(
    params: String,
    block: eth::v2::Block,
    pocket_store: StoreGetRaw,
) -> Result<BlockBalanceDeltas> {
    let config = Config::parse(&params)?;
    let created = pocket_of(&pocket_store, &config.component_id()).is_some();
    Ok(BlockBalanceDeltas {
        balance_deltas: absolute_balances(&config, &block, created, usdc_balance_of)?,
    })
}

/// `usdc_of`: an address's USDC balance after `block`.
fn absolute_balances(
    config: &Config,
    block: &eth::v2::Block,
    created: bool,
    usdc_of: impl Fn(&Config, &[u8]) -> BigInt,
) -> Result<Vec<BalanceDelta>> {
    let tracking = Tracking::of(config, block, created)?;
    let id = config.component_id();
    let balance =
        |ord: u64, tx: &eth::v2::TransactionTrace, token: &Address, amount: BigInt| BalanceDelta {
            ord,
            tx: Some(tx.into()),
            token: token.to_vec(),
            delta: amount.to_signed_bytes_be(),
            component_id: id.clone().into_bytes(),
        };

    let mut balances = vec![];
    if let Some(tx) = config
        .creation_tx_in(block)?
        .filter(|_| created)
    {
        for (token, seed) in [
            (&config.usdc, &config.usdc_balance),
            (&config.usds, &config.usds_balance),
            (&config.susds, &config.susds_balance),
        ] {
            balances.push(balance(tx.begin_ordinal, tx, token, u256_to_bigint(seed)));
        }
    }
    if let Some((view, event)) = pocket_sets(config, block, tracking).last() {
        let usdc = usdc_of(config, &event.new_pocket);
        balances.push(balance(view.log.ordinal, view.receipt.transaction, &config.usdc, usdc));
    }
    Ok(balances)
}

/// A post-block `balanceOf` eth_call. A failed call is a provider fault, so the module fails
/// rather than set a wrong balance.
fn usdc_balance_of(config: &Config, owner: &[u8]) -> BigInt {
    BalanceOf { owner: owner.to_vec() }
        .call(config.usdc.to_vec())
        .unwrap_or_else(|| panic!("USDC balanceOf(0x{}) eth_call failed", hex::encode(owner)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    fn snapshot(config: &Config, owner: &[u8]) -> BigInt {
        assert_eq!(owner, NEW_POCKET, "the snapshot reads the new pocket");
        assert_eq!(config.usdc, address(USDC));
        BigInt::from(123_456)
    }

    fn entry(delta: &BalanceDelta) -> (u64, Vec<u8>, BigInt, u64) {
        (
            delta.ord,
            delta.token.clone(),
            BigInt::from_signed_bytes_be(&delta.delta),
            delta.tx.as_ref().unwrap().index,
        )
    }

    #[test]
    fn anchor_transaction_carries_the_seeds() {
        let mut config = base_config();
        config.usds_balance = alloy_primitives::U256::from(43_812_041u64);
        let block = block(
            21452622,
            vec![tx(hash(1), 2, 10, 19, vec![]), tx(CREATION_TX, 87, 20, 39, vec![])],
        );
        let got: Vec<_> = absolute_balances(&config, &block, true, snapshot)
            .unwrap()
            .iter()
            .map(entry)
            .collect();
        assert_eq!(
            got,
            vec![
                (20, USDC.to_vec(), BigInt::from(0), 87),
                (20, USDS.to_vec(), BigInt::from(43_812_041), 87),
                (20, SUSDS.to_vec(), BigInt::from(0), 87),
            ]
        );
    }

    #[test]
    fn last_pocket_move_sets_the_new_pockets_usdc() {
        let config = base_config();
        let middle = [0x33; 20];
        let block = block(
            30_000_000,
            vec![
                tx(hash(2), 0, 0, 9, vec![pocket_set_log(PSM, middle, 900, 4)]),
                tx(hash(3), 5, 10, 19, vec![pocket_set_log(middle, NEW_POCKET, 900, 12)]),
            ],
        );
        let got: Vec<_> = absolute_balances(&config, &block, true, snapshot)
            .unwrap()
            .iter()
            .map(entry)
            .collect();
        assert_eq!(got, vec![(12, USDC.to_vec(), BigInt::from(123_456), 5)]);
    }

    #[test]
    fn pocket_set_from_another_contract_is_ignored() {
        let config = base_config();
        let mut forged = pocket_set_log(PSM, NEW_POCKET, 900, 4);
        forged.address = USER.to_vec();
        let block = block(30_000_000, vec![tx(hash(2), 0, 0, 9, vec![forged])]);
        assert!(absolute_balances(&config, &block, true, snapshot)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn nothing_before_the_component_exists() {
        let config = base_config();
        let block = block(21452622, vec![tx(CREATION_TX, 87, 20, 39, vec![])]);
        assert!(absolute_balances(&config, &block, false, snapshot)
            .unwrap()
            .is_empty());
    }
}
