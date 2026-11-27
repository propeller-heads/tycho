//! Fixture builders shared by the modules' tests: the Base deployment's params and blocks made of
//! transactions carrying raw logs, encoded as the chain emits them.

use alloy_primitives::{Address, B256};
use substreams::hex;
use substreams_ethereum::pb::eth::v2::{Block, Log, TransactionReceipt, TransactionTrace};

use crate::config::Config;

/// The Base production params (`base-spark-psm3.yaml`).
pub const BASE_PARAMS: &str = "psm=0x1601843c5e9bc251a3272907010afa41fa18347e&\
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

pub fn base_config() -> Config {
    Config::parse(BASE_PARAMS).expect("valid params")
}

pub const PSM: [u8; 20] = hex!("1601843c5e9bc251a3272907010afa41fa18347e");
pub const ORACLE: [u8; 20] = hex!("65d946e533748a998b1f0e430803e39a6388f7a1");
pub const USDC: [u8; 20] = hex!("833589fcd6edb6e08f4c7c32d4f71b54bda02913");
pub const USDS: [u8; 20] = hex!("820c137fa70c8691f0e44dc420a5e53c168921dc");
pub const SUSDS: [u8; 20] = hex!("5875eee11cf8398102fdad704c9e96607675467a");
pub const CREATION_TX: [u8; 32] =
    hex!("8c26f8f3e655ee78ed291b5ddccc5ec5e3634d98dded06c63a536042da319c3a");
pub const USER: [u8; 20] = [0x07; 20];
pub const NEW_POCKET: [u8; 20] = [0x9a; 20];

fn word(bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 32 - bytes.len()];
    out.extend_from_slice(bytes);
    out
}

fn uint_word(value: u128) -> Vec<u8> {
    word(&value.to_be_bytes())
}

/// ERC-20 `Transfer(address indexed from, address indexed to, uint256 value)`.
pub fn transfer_log(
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
            word(&from),
            word(&to),
        ],
        data: uint_word(value),
        ordinal,
        ..Default::default()
    }
}

/// PSM3 `PocketSet(address indexed oldPocket, address indexed newPocket, uint256
/// amountTransferred)`, topic from `cast keccak "PocketSet(address,address,uint256)"`.
pub fn pocket_set_log(old: [u8; 20], new: [u8; 20], amount: u128, ordinal: u64) -> Log {
    Log {
        address: PSM.to_vec(),
        topics: vec![
            hex!("3fc246ba2ebf4dedf8b9de3cc4b46795e44b56db70960136b44fccbe99daa478").to_vec(),
            word(&old),
            word(&new),
        ],
        data: uint_word(amount),
        ordinal,
        ..Default::default()
    }
}

/// SSRAuthOracle `SetSUSDSData((uint96 ssr, uint120 chi, uint40 rho))`, a static tuple encoded
/// inline as three words; topic from `cast keccak "SetSUSDSData((uint96,uint120,uint40))"`, the
/// topic of the oracle's logs on chain (e.g. Base tx 0x551fdd26…d689d).
pub fn set_susds_data_log(emitter: [u8; 20], ssr: u128, chi: u128, rho: u128, ordinal: u64) -> Log {
    let mut data = uint_word(ssr);
    data.extend(uint_word(chi));
    data.extend(uint_word(rho));
    Log {
        address: emitter.to_vec(),
        topics: vec![
            hex!("c234856e2a0c5b406365714ced016892e7d98f7b1d49982cdd8db416a586d811").to_vec()
        ],
        data,
        ordinal,
        ..Default::default()
    }
}

/// A successful transaction whose ordinals span `begin..=end`.
pub fn tx(hash: [u8; 32], index: u32, begin: u64, end: u64, logs: Vec<Log>) -> TransactionTrace {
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

pub fn block(number: u64, txs: Vec<TransactionTrace>) -> Block {
    Block { number, transaction_traces: txs, ..Default::default() }
}

pub fn address(bytes: [u8; 20]) -> Address {
    Address::from(bytes)
}

pub fn hash(byte: u8) -> [u8; 32] {
    B256::repeat_byte(byte).0
}
