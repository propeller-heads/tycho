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

pub(crate) fn arbitrum_config() -> Config {
    Config::parse(ARBITRUM_PARAMS).expect("valid params")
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

/// A log of an event `(address indexed, address indexed, uint256)`, the shape of ERC-20
/// `Transfer` and `Approval` and of PSM3 `PocketSet`. The encoders of every event the package
/// decodes live here together, so their topics and word layouts sit next to each other.
fn two_address_log(
    emitter: [u8; 20],
    topic0: [u8; 32],
    first: [u8; 20],
    second: [u8; 20],
    value: u128,
    ordinal: u64,
) -> Log {
    Log {
        address: emitter.to_vec(),
        topics: vec![topic0.to_vec(), address_topic(first), address_topic(second)],
        data: uint_word(value),
        ordinal,
        ..Default::default()
    }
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
    let topic0 = hex!("8c5be1e5ebec7d5bd14f71427d1e84f3dd0314c0f7b2291e5b200ac8c7c3b925");
    two_address_log(token, topic0, owner, spender, value, ordinal)
}

/// ERC-20 `Transfer(address indexed from, address indexed to, uint256 value)`. The topic is
/// `cast keccak "Transfer(address,address,uint256)"`.
pub(crate) fn transfer_log(
    token: [u8; 20],
    from: [u8; 20],
    to: [u8; 20],
    value: u128,
    ordinal: u64,
) -> Log {
    let topic0 = hex!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");
    two_address_log(token, topic0, from, to, value, ordinal)
}

/// PSM3 `PocketSet(address indexed oldPocket, address indexed newPocket, uint256
/// amountTransferred)` logged by `emitter`. The topic is
/// `cast keccak "PocketSet(address,address,uint256)"`.
pub(crate) fn pocket_set_log_from(
    emitter: [u8; 20],
    old: [u8; 20],
    new: [u8; 20],
    amount: u128,
    ordinal: u64,
) -> Log {
    let topic0 = hex!("3fc246ba2ebf4dedf8b9de3cc4b46795e44b56db70960136b44fccbe99daa478");
    two_address_log(emitter, topic0, old, new, amount, ordinal)
}

/// A `PocketSet` logged by the Base PSM.
pub(crate) fn pocket_set_log(old: [u8; 20], new: [u8; 20], amount: u128, ordinal: u64) -> Log {
    pocket_set_log_from(PSM, old, new, amount, ordinal)
}

/// A PSM3 event logged by the Base PSM with three indexed addresses, as `Swap`, `Deposit` and
/// `Withdraw` have, and `data` as its unindexed words.
fn psm_log(topic0: [u8; 32], indexed: [[u8; 20]; 3], data: Vec<Vec<u8>>, ordinal: u64) -> Log {
    let mut topics = vec![topic0.to_vec()];
    topics.extend(indexed.map(address_topic));
    Log { address: PSM.to_vec(), topics, data: data.concat(), ordinal, ..Default::default() }
}

/// PSM3 `Swap(address indexed assetIn, address indexed assetOut, address sender, address indexed
/// receiver, uint256 amountIn, uint256 amountOut, uint256 referralCode)` logged by the Base PSM,
/// with referral code 0. The topic is
/// `cast keccak "Swap(address,address,address,address,uint256,uint256,uint256)"`.
pub(crate) fn swap_log(
    asset_in: [u8; 20],
    asset_out: [u8; 20],
    sender: [u8; 20],
    receiver: [u8; 20],
    amount_in: u128,
    amount_out: u128,
    ordinal: u64,
) -> Log {
    let topic0 = hex!("dba43ee9916cb156cc32a5d3406e87341e568126a46815294073ba25c9400246");
    let data =
        vec![address_topic(sender), uint_word(amount_in), uint_word(amount_out), uint_word(0)];
    psm_log(topic0, [asset_in, asset_out, receiver], data, ordinal)
}

/// PSM3 `Deposit(address indexed asset, address indexed user, address indexed receiver, uint256
/// assetsDeposited, uint256 sharesMinted)` logged by the Base PSM, minting as many shares as it
/// deposits. The topic is `cast keccak "Deposit(address,address,address,uint256,uint256)"`.
pub(crate) fn deposit_log(
    asset: [u8; 20],
    user: [u8; 20],
    receiver: [u8; 20],
    assets: u128,
    ordinal: u64,
) -> Log {
    let topic0 = hex!("5fe47ed6d4225326d3303476197d782ded5a4e9c14f479dc9ec4992af4e85d59");
    psm_log(topic0, [asset, user, receiver], vec![uint_word(assets), uint_word(assets)], ordinal)
}

/// PSM3 `Withdraw(address indexed asset, address indexed user, address indexed receiver, uint256
/// assetsWithdrawn, uint256 sharesBurned)` logged by the Base PSM, burning as many shares as it
/// withdraws. The topic is `cast keccak "Withdraw(address,address,address,uint256,uint256)"`.
pub(crate) fn withdraw_log(
    asset: [u8; 20],
    user: [u8; 20],
    receiver: [u8; 20],
    assets: u128,
    ordinal: u64,
) -> Log {
    let topic0 = hex!("fbde797d201c681b91056529119e0b02407c7bb96a4a2c75c01fc9667232c8db");
    psm_log(topic0, [asset, user, receiver], vec![uint_word(assets), uint_word(assets)], ordinal)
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
