//! Fixture builders shared by the modules' tests: the production params and blocks made of
//! transactions carrying raw logs, encoded as the chain emits them. The unprefixed address and
//! transaction constants are Base's, matching `BASE_PARAMS`.

use alloy_primitives::{Address, B256, U256};
use substreams::hex;
use substreams_ethereum::pb::eth::v2::{Block, Log, TransactionReceipt, TransactionTrace};

use crate::config::Config;

/// The params of `base-spark-psm3.yaml` (a test in `config.rs` compares them).
pub(crate) const BASE_PARAMS: &str = "psm=0x1601843c5e9bc251a3272907010afa41fa18347e&\
    oracle=0x65d946e533748a998b1f0e430803e39a6388f7a1&\
    usdc=0x833589fcd6edb6e08f4c7c32d4f71b54bda02913&\
    usds=0x820c137fa70c8691f0e44dc420a5e53c168921dc&\
    susds=0x5875eee11cf8398102fdad704c9e96607675467a&\
    creation_block=21452622&\
    creation_tx=0x8c26f8f3e655ee78ed291b5ddccc5ec5e3634d98dded06c63a536042da319c3a&\
    pocket=0x1601843c5e9bc251a3272907010afa41fa18347e&\
    ssr=1000000001996917783620820123&\
    chi=1005758693910085918655622446&\
    rho=1729514699&\
    usdc_balance=0&usds_balance=0&susds_balance=0";

/// The params of `arbitrum-spark-psm3.yaml` (a test in `config.rs` compares them).
pub(crate) const ARBITRUM_PARAMS: &str = "psm=0x2b05f8e1cacc6974fd79a673a341fe1f58d27266&\
    oracle=0xee2816c1e1eed14d444552654ed3027abc033a36&\
    usdc=0xaf88d065e77c8cc2239327c5edb3a432268e5831&\
    usds=0x6491c05a82219b8d1479057361ff1654749b876b&\
    susds=0xddb46999f8891663a8f2828d25298f70416d7610&\
    creation_block=302358827&\
    creation_tx=0xda081744e96d58dac502f64e214eb97750e67074fbc580f143b739db24efa1f1&\
    pocket=0x2b05f8e1cacc6974fd79a673a341fe1f58d27266&\
    ssr=1000000003734875566854894261&\
    chi=1034312133337101533824066774&\
    rho=1738621523&\
    usdc_balance=0&usds_balance=0&susds_balance=0";

pub(crate) fn base_config() -> Config {
    Config::parse(BASE_PARAMS).expect("valid params")
}

pub(crate) const PSM: [u8; 20] = hex!("1601843c5e9bc251a3272907010afa41fa18347e");
pub(crate) const ORACLE: [u8; 20] = hex!("65d946e533748a998b1f0e430803e39a6388f7a1");
pub(crate) const USDC: [u8; 20] = hex!("833589fcd6edb6e08f4c7c32d4f71b54bda02913");
pub(crate) const USDS: [u8; 20] = hex!("820c137fa70c8691f0e44dc420a5e53c168921dc");
pub(crate) const SUSDS: [u8; 20] = hex!("5875eee11cf8398102fdad704c9e96607675467a");
pub(crate) const CREATION_TX: [u8; 32] =
    hex!("8c26f8f3e655ee78ed291b5ddccc5ec5e3634d98dded06c63a536042da319c3a");
pub(crate) const USER: [u8; 20] = [0x07; 20];
pub(crate) const NEW_POCKET: [u8; 20] = [0x9a; 20];

fn address_topic(address: [u8; 20]) -> Vec<u8> {
    Address::from(address)
        .into_word()
        .to_vec()
}

fn uint_word(value: u128) -> Vec<u8> {
    U256::from(value)
        .to_be_bytes::<32>()
        .to_vec()
}

/// ERC-20 `Approval(address indexed owner, address indexed spender, uint256 value)`. The topic
/// is `cast keccak "Approval(address,address,uint256)"`.
pub(crate) fn approval_log(
    token: [u8; 20],
    owner: [u8; 20],
    spender: [u8; 20],
    value: u128,
    ordinal: u64,
) -> Log {
    Log {
        address: token.to_vec(),
        topics: vec![
            hex!("8c5be1e5ebec7d5bd14f71427d1e84f3dd0314c0f7b2291e5b200ac8c7c3b925").to_vec(),
            address_topic(owner),
            address_topic(spender),
        ],
        data: uint_word(value),
        ordinal,
        ..Default::default()
    }
}

/// ERC-20 `Transfer(address indexed from, address indexed to, uint256 value)`.
pub(crate) fn transfer_log(
    token: [u8; 20],
    from: [u8; 20],
    to: [u8; 20],
    value: u128,
    ordinal: u64,
) -> Log {
    Log {
        address: token.to_vec(),
        topics: vec![
            hex!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef").to_vec(),
            address_topic(from),
            address_topic(to),
        ],
        data: uint_word(value),
        ordinal,
        ..Default::default()
    }
}

/// PSM3 `PocketSet(address indexed oldPocket, address indexed newPocket, uint256
/// amountTransferred)`. The topic is `cast keccak "PocketSet(address,address,uint256)"`.
pub(crate) fn pocket_set_log(old: [u8; 20], new: [u8; 20], amount: u128, ordinal: u64) -> Log {
    Log {
        address: PSM.to_vec(),
        topics: vec![
            hex!("3fc246ba2ebf4dedf8b9de3cc4b46795e44b56db70960136b44fccbe99daa478").to_vec(),
            address_topic(old),
            address_topic(new),
        ],
        data: uint_word(amount),
        ordinal,
        ..Default::default()
    }
}

/// SSRAuthOracle `SetSUSDSData((uint96 ssr, uint120 chi, uint40 rho))`: a static tuple, encoded
/// inline as three words. The topic is `cast keccak "SetSUSDSData((uint96,uint120,uint40))"`,
/// the topic of the oracle's logs on chain (for example in Base tx 0x551fdd26…d689d).
pub(crate) fn set_susds_data_log(
    emitter: [u8; 20],
    ssr: u128,
    chi: u128,
    rho: u128,
    ordinal: u64,
) -> Log {
    Log {
        address: emitter.to_vec(),
        topics: vec![
            hex!("c234856e2a0c5b406365714ced016892e7d98f7b1d49982cdd8db416a586d811").to_vec()
        ],
        data: [uint_word(ssr), uint_word(chi), uint_word(rho)].concat(),
        ordinal,
        ..Default::default()
    }
}

/// A successful transaction whose ordinals span `begin..=end`.
pub(crate) fn tx(
    hash: [u8; 32],
    index: u32,
    begin: u64,
    end: u64,
    logs: Vec<Log>,
) -> TransactionTrace {
    TransactionTrace {
        hash: hash.to_vec(),
        index,
        status: 1,
        begin_ordinal: begin,
        end_ordinal: end,
        receipt: Some(TransactionReceipt { logs, ..Default::default() }),
        ..Default::default()
    }
}

pub(crate) fn block(number: u64, txs: Vec<TransactionTrace>) -> Block {
    Block { number, transaction_traces: txs, ..Default::default() }
}

pub(crate) fn hash(byte: u8) -> [u8; 32] {
    B256::repeat_byte(byte).0
}
