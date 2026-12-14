//! Fixtures the plugin and pool module tests share.

use hex_literal::hex;
use substreams_ethereum::pb::eth::v2::{Call, CallType, Log};
use tycho_substreams::prelude::{Attribute, ChangeType};

/// Topic of `BeaconUpgraded(address)`.
pub(crate) const BEACON_UPGRADED_TOPIC: [u8; 32] =
    hex!("1cf3b03a6cf19fa2baba4df148e9dcabedea7f8a5c07840e207e5c089be95d3e");
/// Topic of `Upgraded(address)`.
pub(crate) const UPGRADED_TOPIC: [u8; 32] =
    hex!("bc7cd75a20ee27fd9adebab32041f755214dbc6bffa90cc0225b39da2e5c2d3b");
/// Selector of `implementation()`.
const IMPLEMENTATION_SELECTOR: [u8; 4] = hex!("5c60da1b");

/// A `feeConfig` word with base fee 500, both gammas 1, alphas and betas 0.
pub(crate) const BASE_FEE_500: [u8; 32] =
    hex!("000000000000000000000000000001f400010001000000000000000000000000");
/// [`BASE_FEE_500`] with base fee 800.
pub(crate) const BASE_FEE_800: [u8; 32] =
    hex!("0000000000000000000000000000032000010001000000000000000000000000");

/// `address` as an ABI word: left-padded to 32 bytes.
pub(crate) fn address_word(address: &[u8; 20]) -> Vec<u8> {
    [[0u8; 12].as_slice(), address].concat()
}

/// A log of `emitter` with `topic` and one address argument.
pub(crate) fn address_log(
    emitter: &[u8; 20],
    topic: [u8; 32],
    address: &[u8; 20],
    ordinal: u64,
) -> Log {
    Log {
        address: emitter.to_vec(),
        topics: vec![topic.to_vec(), address_word(address)],
        ordinal,
        ..Default::default()
    }
}

/// The constructor of beacon proxy `proxy`, logging `BeaconUpgraded(beacon)` at `ordinal`.
pub(crate) fn beacon_proxy_constructor(proxy: &[u8; 20], beacon: &[u8; 20], ordinal: u64) -> Call {
    Call {
        call_type: CallType::Create.into(),
        address: proxy.to_vec(),
        logs: vec![address_log(proxy, BEACON_UPGRADED_TOPIC, beacon, ordinal)],
        ..Default::default()
    }
}

/// `proxy` calling `beacon.implementation()`, which returns `returned`.
pub(crate) fn implementation_read(
    proxy: &[u8; 20],
    beacon: &[u8; 20],
    returned: &[u8; 20],
) -> Call {
    Call {
        caller: proxy.to_vec(),
        address: beacon.to_vec(),
        input: IMPLEMENTATION_SELECTOR.to_vec(),
        return_data: address_word(returned),
        ..Default::default()
    }
}

/// Each attribute's name, value and change type.
pub(crate) fn decoded(attributes: &[Attribute]) -> Vec<(&str, &[u8], ChangeType)> {
    attributes
        .iter()
        .map(|attribute| (attribute.name.as_str(), attribute.value.as_slice(), attribute.change()))
        .collect()
}
