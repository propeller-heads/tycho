use alloy_primitives::Address;
use anyhow::{anyhow, Result};
use substreams::{
    prelude::*,
    store::{StoreGetRaw, StoreSetRaw},
};
use substreams_ethereum::pb::eth;

use crate::{
    abi::psm3::events::PocketSet,
    config::Config,
    tracking::{tracked_events, Tracking},
};

/// The PSM's pocket, the holder of its USDC, as the 20-byte address keyed by component id.
/// Panics when the params do not parse or the anchor block lacks the anchor transaction: a store
/// handler cannot return an error.
#[substreams::handlers::store]
pub fn store_pocket(params: String, block: eth::v2::Block, store: StoreSetRaw) {
    let config = Config::parse(&params).expect("valid params");
    let id = config.component_id();
    let writes = pocket_writes(&config, &block).expect("the anchor transaction is in its block");
    for (ordinal, pocket) in writes {
        store.set(ordinal, &id, &pocket);
    }
}

/// The pocket writes of `block` as `(ordinal, address)`: the `pocket` param at the anchor
/// transaction's first ordinal, then the new pocket of each tracked `PocketSet`. Fails when the
/// anchor block lacks the anchor transaction.
fn pocket_writes(config: &Config, block: &eth::v2::Block) -> Result<Vec<(u64, Vec<u8>)>> {
    let tracking = Tracking::of(config, block)?;
    let mut writes = vec![];
    if let Tracking::AnchorBlock(anchor) = tracking {
        writes.push((anchor.begin_ordinal, config.pocket.to_vec()));
    }
    for (view, event) in tracked_events::<PocketSet>(block, &config.psm, tracking) {
        writes.push((view.log.ordinal, event.new_pocket));
    }
    Ok(writes)
}

/// The pocket `store_pocket` holds for `config`'s component after the current block, or `None`
/// before the anchor transaction. Fails when the stored value is not a 20-byte address.
pub(crate) fn stored_pocket(config: &Config, store: &StoreGetRaw) -> Result<Option<Address>> {
    let id = config.component_id();
    store
        .get_last(&id)
        .map(|bytes| pocket_address(&id, &bytes))
        .transpose()
}

/// The stored pocket of component `id` as an address. Fails when `bytes` is not 20 bytes long.
fn pocket_address(id: &str, bytes: &[u8]) -> Result<Address> {
    Address::try_from(bytes).map_err(|_not_an_address| {
        anyhow!("stored pocket of {id} has {} bytes, not 20", bytes.len())
    })
}

/// `pocket`, the stored pocket after a block at or after the anchor block. Fails when it is
/// `None`: the modules' `initialBlock` is then past the anchor block (for example, overridden by a
/// test's `start_block`), so `store_pocket` never saw the anchor.
pub(crate) fn require_pocket(
    config: &Config,
    block: &eth::v2::Block,
    pocket: Option<Address>,
) -> Result<Address> {
    pocket.ok_or_else(|| {
        anyhow!(
            "no pocket recorded at block {}: the modules' initialBlock must be the anchor block {}",
            block.number,
            config.creation_block
        )
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::testing::*;

    #[test]
    fn test_anchor_writes_the_configured_pocket() {
        let config = base_config();
        let creation = block(
            21452622,
            vec![
                // A PocketSet before the anchor transaction is outside tracking.
                tx(hash(1), 2, 10, 19, vec![pocket_set_log(PSM, USER, 1, 11)]),
                tx(CREATION_TX, 87, 20, 39, vec![]),
            ],
        );
        assert_eq!(pocket_writes(&config, &creation).unwrap(), vec![(20, PSM.to_vec())]);
    }

    #[test]
    fn test_each_pocket_set_writes_its_new_pocket() {
        let config = base_config();
        let middle = [0x33; 20];
        let forged = pocket_set_log_from(USER, PSM, USER, 1, 5);
        let later = block(
            30_000_000,
            vec![
                tx(hash(2), 0, 0, 9, vec![forged, pocket_set_log(PSM, middle, 900, 6)]),
                tx(hash(3), 1, 10, 19, vec![pocket_set_log(middle, NEW_POCKET, 900, 12)]),
            ],
        );
        assert_eq!(
            pocket_writes(&config, &later).unwrap(),
            vec![(6, middle.to_vec()), (12, NEW_POCKET.to_vec())]
        );
    }

    #[test]
    fn test_blocks_before_the_anchor_write_nothing() {
        let config = base_config();
        let earlier =
            block(21452621, vec![tx(hash(2), 0, 0, 9, vec![pocket_set_log(PSM, USER, 1, 5)])]);
        assert!(pocket_writes(&config, &earlier)
            .unwrap()
            .is_empty());
    }

    #[rstest]
    #[case::twenty_bytes(NEW_POCKET.to_vec(), Ok(Address::from(NEW_POCKET)))]
    #[case::too_short(vec![0x9a; 19], Err("stored pocket of 0xid has 19 bytes, not 20"))]
    #[case::a_padded_word(vec![0; 32], Err("stored pocket of 0xid has 32 bytes, not 20"))]
    fn test_pocket_address(#[case] bytes: Vec<u8>, #[case] expected: Result<Address, &str>) {
        let got = pocket_address("0xid", &bytes).map_err(|err| err.to_string());
        assert_eq!(got, expected.map_err(str::to_string));
    }
}
