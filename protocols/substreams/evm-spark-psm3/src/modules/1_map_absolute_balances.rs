use alloy_primitives::Address;
use anyhow::Result;
use substreams::scalar::BigInt;
use substreams_ethereum::pb::eth;
use tycho_substreams::{abi::erc20::functions::BalanceOf, prelude::*};

use crate::{
    abi::psm3::events::PocketSet,
    config::Config,
    encoding::u256_to_bigint,
    tracking::{tracked_events, Tracking},
};

/// The component's balances known as absolute values. Each `BalanceDelta.delta` holds the balance
/// itself, which `store_component_balances` sets rather than adds. Readme.md, Balances, gives the
/// model. Fails when the params do not parse or the anchor block lacks the anchor transaction;
/// panics when the eth_call for a new pocket's USDC fails.
#[substreams::handlers::map]
pub fn map_absolute_balances(params: String, block: eth::v2::Block) -> Result<BlockBalanceDeltas> {
    let config = Config::parse(&params)?;
    Ok(BlockBalanceDeltas { balance_deltas: absolute_balances(&config, &block, usdc_balance_of)? })
}

/// The block's absolute balances, in ordinal order: the three seeds at the anchor transaction's
/// first ordinal, then the new pocket's USDC at the block's last tracked `PocketSet`. `usdc_of`
/// gives an address's USDC balance after `block`. Fails when the anchor block lacks the anchor
/// transaction.
fn absolute_balances(
    config: &Config,
    block: &eth::v2::Block,
    usdc_of: impl Fn(&Config, Vec<u8>) -> BigInt,
) -> Result<Vec<BalanceDelta>> {
    let tracking = Tracking::of(config, block)?;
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
    if let Tracking::AnchorBlock(anchor) = tracking {
        for (token, seed) in [
            (&config.usdc, &config.usdc_balance),
            (&config.usds, &config.usds_balance),
            (&config.susds, &config.susds_balance),
        ] {
            balances.push(balance(anchor.begin_ordinal, anchor, token, u256_to_bigint(seed)));
        }
    }
    if let Some((view, event)) = tracked_events::<PocketSet>(block, &config.psm, tracking).last() {
        let usdc = usdc_of(config, event.new_pocket);
        balances.push(balance(view.log.ordinal, view.receipt.transaction, &config.usdc, usdc));
    }
    Ok(balances)
}

/// `usdc.balanceOf(owner)` after the current block, by eth_call. Panics when the call reverts or
/// its output does not decode, which FiatToken's plain `balanceOf` view never does.
fn usdc_balance_of(config: &Config, owner: Vec<u8>) -> BigInt {
    let call = BalanceOf { owner };
    call.call(config.usdc.to_vec())
        .unwrap_or_else(|| panic!("USDC balanceOf(0x{}) eth_call failed", hex::encode(&call.owner)))
}

#[cfg(test)]
mod tests {
    use alloy_primitives::U256;
    use rstest::rstest;
    use substreams_ethereum::pb::eth::v2::Log;

    use super::*;
    use crate::testing::*;

    fn fake_usdc_of(config: &Config, owner: Vec<u8>) -> BigInt {
        assert_eq!(owner, NEW_POCKET, "usdc_of reads the new pocket");
        assert_eq!(config.usdc, Address::from(USDC));
        BigInt::from(123_456)
    }

    /// Each balance as `(ord, token, amount, tx index)`, after checking it is the Base PSM's.
    fn summary(balances: &[BalanceDelta]) -> Vec<(u64, Vec<u8>, BigInt, u64)> {
        balances
            .iter()
            .map(|b| {
                assert_eq!(b.component_id, b"0x1601843c5e9bc251a3272907010afa41fa18347e");
                (
                    b.ord,
                    b.token.clone(),
                    BigInt::from_signed_bytes_be(&b.delta),
                    b.tx.as_ref().unwrap().index,
                )
            })
            .collect()
    }

    #[test]
    fn test_anchor_transaction_carries_the_seeds() {
        let mut config = base_config();
        config.usdc_balance = U256::from(11u64);
        config.usds_balance = U256::from(22u64);
        config.susds_balance = U256::from(33u64);
        let creation = block(
            21452622,
            vec![tx(hash(1), 2, 10, 19, vec![]), tx(CREATION_TX, 87, 20, 39, vec![])],
        );
        let balances = absolute_balances(&config, &creation, fake_usdc_of).unwrap();
        assert_eq!(
            summary(&balances),
            vec![
                (20, USDC.to_vec(), BigInt::from(11), 87),
                (20, USDS.to_vec(), BigInt::from(22), 87),
                (20, SUSDS.to_vec(), BigInt::from(33), 87),
            ]
        );
    }

    #[test]
    fn test_last_pocket_set_sets_the_new_pockets_usdc() {
        let config = base_config();
        let middle = [0x33; 20];
        let later = block(
            30_000_000,
            vec![
                tx(hash(2), 0, 0, 9, vec![pocket_set_log(PSM, middle, 900, 4)]),
                tx(hash(3), 5, 10, 19, vec![pocket_set_log(middle, NEW_POCKET, 900, 12)]),
            ],
        );
        let balances = absolute_balances(&config, &later, fake_usdc_of).unwrap();
        assert_eq!(summary(&balances), vec![(12, USDC.to_vec(), BigInt::from(123_456), 5)]);
    }

    #[rstest]
    #[case::pocket_set_from_another_contract(
        30_000_000,
        pocket_set_log_from(USER, PSM, NEW_POCKET, 900, 4)
    )]
    #[case::pocket_set_before_the_anchor(21452621, pocket_set_log(PSM, NEW_POCKET, 9, 4))]
    fn test_untracked_pocket_set_sets_no_balance(#[case] number: u64, #[case] log: Log) {
        let config = base_config();
        let input = block(number, vec![tx(hash(2), 0, 0, 9, vec![log])]);
        assert!(absolute_balances(&config, &input, fake_usdc_of)
            .unwrap()
            .is_empty());
    }
}
