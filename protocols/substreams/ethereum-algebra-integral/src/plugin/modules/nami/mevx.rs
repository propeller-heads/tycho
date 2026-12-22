//! The MEVX module (`MevxStorage`).
//!
//! With a router set, the plugin's `afterSwap` asks it for a backrun, which costs gas on every
//! swap. The simulation reads the router, the gas floor `afterSwap` demands of every sender it
//! does not exempt, and the gas cap of the backrun call.

use hex_literal::hex;

use crate::plugin::{modules::PluginModule, storage::StorageField};

/// `MevxStorage.NAMESPACE`, where `Layout.mevxRouter` sits.
const ROUTER_SLOT: [u8; 32] =
    hex!("0265d00335a0dde512278a67fe4cbfe91190506046edc3e7f5f678ec695c6500");
/// `Layout.minGasLeft`, four words after the router (`mevxExecutor`, `mevxProfitDistributor`
/// and `mevxConfigId` sit between).
const MIN_GAS_LEFT_SLOT: [u8; 32] =
    hex!("0265d00335a0dde512278a67fe4cbfe91190506046edc3e7f5f678ec695c6504");
/// `Layout.callGasBudget`, the word after `minGasLeft`.
const CALL_GAS_BUDGET_SLOT: [u8; 32] =
    hex!("0265d00335a0dde512278a67fe4cbfe91190506046edc3e7f5f678ec695c6505");

pub(crate) const MODULE: PluginModule = PluginModule {
    name: "mevx",
    fields: &[
        StorageField::new("mevx/router", ROUTER_SLOT, 0, 20),
        StorageField::new("mevx/min_gas_left", MIN_GAS_LEFT_SLOT, 0, 32),
        StorageField::new("mevx/call_gas_budget", CALL_GAS_BUDGET_SLOT, 0, 32),
    ],
};

#[cfg(test)]
mod tests {
    use substreams_ethereum::pb::eth::v2::StorageChange;

    use super::*;
    use crate::plugin::attributes::creation_attributes;

    fn write(slot: [u8; 32], value: [u8; 32]) -> StorageChange {
        StorageChange { key: slot.to_vec(), new_value: value.to_vec(), ..Default::default() }
    }

    /// The MEVX words of plugin 0xb0918bddea10fcc127bbe816725b2be536cebb8a on Robinhood at block
    /// 118127446: a router, no gas floor and a 5M call gas budget.
    #[test]
    fn decodes_a_deployed_configuration() {
        let writes = [
            write(
                ROUTER_SLOT,
                hex!("000000000000000000000000011242bf9f5c4832f152be5a5838daae40e0405c"),
            ),
            write(
                CALL_GAS_BUDGET_SLOT,
                hex!("00000000000000000000000000000000000000000000000000000000004c4b40"),
            ),
        ];

        let attributes = creation_attributes(&writes.iter().collect::<Vec<_>>(), &[&MODULE]);

        let decoded: Vec<(&str, &[u8])> = attributes
            .iter()
            .map(|attribute| (attribute.name.as_str(), attribute.value.as_slice()))
            .collect();
        assert_eq!(
            decoded,
            [
                ("mevx/router", hex!("011242bf9f5c4832f152be5a5838daae40e0405c").as_slice()),
                // Never written, so zero.
                ("mevx/min_gas_left", [0u8; 32].as_slice()),
                (
                    "mevx/call_gas_budget",
                    hex!("00000000000000000000000000000000000000000000000000000000004c4b40")
                        .as_slice()
                ),
            ]
        );
    }

    #[test]
    fn decodes_a_raised_gas_floor() {
        let writes = [write(
            MIN_GAS_LEFT_SLOT,
            hex!("00000000000000000000000000000000000000000000000000000000004c4b40"),
        )];

        let attributes = creation_attributes(&writes.iter().collect::<Vec<_>>(), &[&MODULE]);

        let floor = attributes
            .iter()
            .find(|attribute| attribute.name == "mevx/min_gas_left")
            .expect("the floor is emitted");
        assert_eq!(
            floor.value,
            hex!("00000000000000000000000000000000000000000000000000000000004c4b40")
        );
    }
}
