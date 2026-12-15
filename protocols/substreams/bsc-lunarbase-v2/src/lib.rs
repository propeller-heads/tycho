#![allow(clippy::not_unsafe_ptr_arg_deref)]
mod layout;
#[cfg(test)]
mod tests;

substreams_ethereum::init!();
substreams_ethereum::use_contract!(core_abi, "abi/Core.json");
substreams_ethereum::use_contract!(erc20, "abi/ERC20.json");

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{ensure, Context, Result};
use ethabi::ethereum_types::U256;
use serde::Deserialize;
use substreams::{
    scalar::BigInt,
    store::{
        StoreGet, StoreGetBigInt, StoreGetRaw, StoreNew, StoreSet, StoreSetRaw, StoreSetSum,
        StoreSetSumBigInt,
    },
};
use substreams_ethereum::{
    pb::eth::v2::{Block, Log, TransactionTrace},
    rpc, Event,
};
use tycho_substreams::prelude as tycho;

use layout::{
    hash, mapping, project, root, token, word, Address, Deployment, Fields, Lane, NATIVE,
};

#[derive(Deserialize)]
struct Seed {
    block: u64,
    hash: String,
    core: String,
    cash: String,
    router: String,
    bases: Vec<String>,
    storage: BTreeMap<String, String>,
    balances: BTreeMap<String, String>,
}

fn address(s: &str) -> Address {
    let mut data = [0; 20];
    hex::decode_to_slice(s, &mut data).expect("invalid address");
    data
}

fn config(params: &str, block: &Block) -> (Deployment, Option<Seed>) {
    let mut parts = params.split(',');
    let cfg = Deployment {
        core: address(parts.next().expect("missing Core")),
        cash: address(parts.next().expect("missing CASH")),
        router: address(parts.next().expect("missing router")),
    };
    let first = parts
        .next()
        .expect("missing start block")
        .parse::<u64>()
        .expect("start block");
    assert!(block.number >= first);
    let seed = (block.number == first).then(|| {
        let seed: Seed =
            serde_json::from_str(include_str!("../bootstrap.json")).expect("bootstrap");
        assert_eq!(seed.block + 1, first);
        assert_eq!(
            hex::encode(
                &block
                    .header
                    .as_ref()
                    .expect("header")
                    .parent_hash
            ),
            seed.hash
        );
        assert_eq!(cfg.core, address(&seed.core));
        assert_eq!(cfg.cash, address(&seed.cash));
        assert_eq!(cfg.router, address(&seed.router));
        seed
    });
    (cfg, seed)
}

fn new_assets(block: &Block, core: Address) -> BTreeSet<Address> {
    block
        .logs()
        .filter(|view| view.log.address == core)
        .filter_map(core_abi::events::LaneAdded::match_and_decode)
        .filter_map(|event| event.asset.try_into().ok())
        .collect()
}

fn lane_key(id: u64) -> String {
    format!("lane:{id}")
}

fn slot_key(slot: U256) -> String {
    hex::encode(word(slot))
}

// Core writes are ordered by SSTORE ordinal, including nested delegatecalls.
// LaneAdded carries only the asset. Read the one-based ID from its config write,
// never infer it from log order or the other half of the oracle word.
fn writes(block: &Block, core: Address) -> Vec<(u64, String, Vec<u8>)> {
    let configs: BTreeMap<_, _> = new_assets(block, core)
        .into_iter()
        .map(|asset| (word(mapping(root("lanes"), U256::from_big_endian(&asset))), asset))
        .collect();
    let mut writes = Vec::new();
    for call in block
        .calls()
        .map(|view| view.call)
        .filter(|call| !call.state_reverted)
    {
        for change in call
            .storage_changes
            .iter()
            .filter(|s| s.address == core)
        {
            let key = word(U256::from_big_endian(&change.key));
            let value = U256::from_big_endian(&change.new_value);
            if let Some(asset) = configs.get(&key) {
                if let Some(id) = value.low_u64().checked_sub(1) {
                    writes.push((change.ordinal, lane_key(id), asset.to_vec()));
                    writes.push((change.ordinal, format!("token:{}", hex::encode(asset)), vec![1]));
                }
            }
            writes.push((change.ordinal, hex::encode(key), word(value).to_vec()));
        }
        for log in &call.logs {
            if log.address == core && core_abi::events::DiamondCut::match_log(log) {
                writes.push((log.ordinal, "upgrade".into(), vec![1]));
            }
        }
    }
    writes.sort_by_key(|(ordinal, _, _)| *ordinal);
    writes
}

#[substreams::handlers::store]
pub fn store_core(params: String, block: Block, store: StoreSetRaw) {
    let (cfg, seed) = config(&params, &block);
    if let Some(seed) = seed {
        for (key, value) in seed.storage {
            store.set(0, key, &hex::decode(value).expect("bootstrap word"));
        }
        for (id, asset) in seed.bases.iter().enumerate() {
            store.set(0, lane_key(id as u64), &address(asset));
        }
        for asset in seed.balances.keys() {
            store.set(0, format!("token:{asset}"), &[1u8]);
        }
    }
    for (ordinal, key, value) in writes(&block, cfg.core) {
        store.set(ordinal, key, &value);
    }
}

// Only on newly registered ERC-20s. A token may have been donated before
// registration. A single batch gets authoritative *end-of-block* balances.
fn seed_erc20s(assets: &BTreeSet<Address>, core: Address) -> Vec<(Address, BigInt)> {
    if assets.is_empty() {
        return Vec::new();
    }
    let mut batch = rpc::RpcBatch::new();
    for asset in assets {
        batch = batch.add(erc20::functions::BalanceOf { owner: core.to_vec() }, asset.to_vec());
    }
    let results = batch
        .execute()
        .expect("balanceOf batch")
        .responses;
    assert_eq!(results.len(), assets.len());
    assets
        .iter()
        .zip(results)
        .map(|(asset, response)| {
            assert!(!response.failed && response.raw.len() == 32, "invalid balanceOf response");
            (*asset, BigInt::from_unsigned_bytes_be(&response.raw))
        })
        .collect()
}

fn transfer(log: &Log, core: Address, topic: &[u8; 32]) -> Option<BigInt> {
    if log.topics.len() != 3 || log.topics[0] != *topic || log.data.len() != 32 {
        return None;
    }
    let from = log.topics[1].get(12..)? == core;
    let to = log.topics[2].get(12..)? == core;
    if from == to {
        return None;
    }
    let amount = BigInt::from_unsigned_bytes_be(&log.data);
    Some(if from { BigInt::zero() - amount } else { amount })
}

#[substreams::handlers::store]
pub fn store_balances(params: String, block: Block, slots: StoreGetRaw, store: StoreSetSumBigInt) {
    let (cfg, seed) = config(&params, &block);
    if let Some(seed) = seed {
        for (asset, value) in seed.balances {
            store.set(
                0,
                asset,
                BigInt::from_unsigned_bytes_be(&hex::decode(value).expect("balance")),
            );
        }
    }
    let mut added = new_assets(&block, cfg.core);
    added.remove(&NATIVE);
    let topic = hash(b"Transfer(address,address,uint256)");
    let mut changes = Vec::new();
    for tx in block.transactions() {
        for (log, _) in tx.logs_with_calls() {
            if let Some(delta) = transfer(log, cfg.core, &topic) {
                let key = hex::encode(&log.address);
                if !added.contains(log.address.as_slice()) && slots.has_last(format!("token:{key}"))
                {
                    changes.push((log.ordinal, key, delta, false));
                }
            }
        }
    }
    for balance in block
        .calls()
        .filter(|v| !v.call.state_reverted)
        .flat_map(|v| &v.call.balance_changes)
        .chain(&block.balance_changes)
        .filter(|v| v.address == cfg.core)
    {
        let value = balance
            .new_value
            .as_ref()
            .map_or(&[][..], |b| b.bytes.as_slice());
        changes.push((
            balance.ordinal,
            hex::encode(NATIVE),
            BigInt::from_unsigned_bytes_be(value),
            true,
        ));
    }
    changes.sort_by_key(|(ord, ..)| *ord);
    for (ord, key, amount, absolute) in changes {
        if absolute {
            store.set(ord, key, amount);
        } else {
            store.sum(ord, key, amount);
        }
    }
    for (asset, balance) in seed_erc20s(&added, cfg.core) {
        store.set(u64::MAX, hex::encode(asset), balance);
    }
}

struct View<'a> {
    slots: &'a StoreGetRaw,
    balances: &'a StoreGetBigInt,
    before: bool,
}

impl View<'_> {
    fn read(&self, slot: U256) -> U256 {
        let key = slot_key(slot);
        let value = if self.before { self.slots.get_first(key) } else { self.slots.get_last(key) };
        value
            .map(|v| U256::from_big_endian(&v))
            .unwrap_or_default()
    }

    fn snapshot(&self, cfg: &Deployment, lane: Lane) -> Result<Option<Fields>> {
        let upgraded = if self.before {
            self.slots.has_first("upgrade")
        } else {
            self.slots.has_last("upgrade")
        };
        let Some(mut fields) = project(cfg, lane, |s| self.read(s), upgraded) else {
            return Ok(None)
        };
        for (name, asset) in [("base_balance", lane.asset), ("cash_balance", cfg.cash)] {
            let key = hex::encode(asset);
            let balance = if self.before {
                self.balances.get_first(key)
            } else {
                self.balances.get_last(key)
            }
            .context("missing Core balance")?;
            ensure!(balance >= BigInt::zero(), "negative Core balance");
            let bytes = balance.to_bytes_be().1;
            ensure!(bytes.len() <= 32, "balance exceeds uint256");
            fields.insert(name.into(), word(U256::from_big_endian(&bytes)).to_vec());
        }
        Ok(Some(fields))
    }
}

// Attribute only the configured fraction of shared inventory to each
// component's TVL. The unattributed cashTargetBps stays at the Core.
// Dividing first avoids overflowing even for a full-width ERC-20 balance.
fn cash_tvl(fields: &Fields) -> Vec<u8> {
    let total = U256::from_big_endian(&fields["cash_balance"]);
    let target = U256::from_big_endian(&fields["principal_target_bps"]);
    let unit = U256::from(1_000_000u32);
    word((total / unit) * target + (total % unit) * target / unit).to_vec()
}

fn emit(
    builder: &mut tycho::TransactionChangesBuilder,
    cfg: &Deployment,
    lane: Lane,
    previous: Option<Fields>,
    current: Option<Fields>,
) {
    if previous == current {
        return;
    }
    let component = lane.component(cfg);
    let id = &component.id;
    let change = if previous.is_none() {
        builder.add_protocol_component(&component);
        tycho::ChangeType::Creation
    } else {
        tycho::ChangeType::Update
    };
    let old = previous.unwrap_or_default();
    // A removed lane must never reactivate when its asset gets a new ID.
    let mut fields = current.unwrap_or_else(|| {
        Fields::from([
            ("lane_paused".into(), vec![1]),
            ("base_balance".into(), vec![0; 32]),
            ("cash_balance".into(), vec![0; 32]),
            ("principal_target_bps".into(), vec![0; 4]),
        ])
    });
    for (asset, balance, changed) in [
        (
            lane.asset,
            fields["base_balance"].clone(),
            old.get("base_balance") != fields.get("base_balance"),
        ),
        (
            cfg.cash,
            cash_tvl(&fields),
            old.get("cash_balance") != fields.get("cash_balance") ||
                old.get("principal_target_bps") != fields.get("principal_target_bps"),
        ),
    ] {
        if changed {
            builder.add_balance_change(&tycho::BalanceChange {
                component_id: id.as_bytes().to_vec(),
                token: token(asset).to_vec(),
                balance,
            });
        }
    }
    fields.retain(|key, value| old.get(key) != Some(value));
    let attributes = fields
        .into_iter()
        .map(|(name, value)| tycho::Attribute { name, value, change: change.into() })
        .collect();
    builder.add_entity_change(&tycho::EntityChanges { component_id: id.clone(), attributes });
}

fn touches(tx: &TransactionTrace, core: Address, topic: &[u8; 32]) -> bool {
    tx.calls
        .iter()
        .filter(|call| !call.state_reverted)
        .any(|call| {
            call.storage_changes
                .iter()
                .any(|s| s.address == core) ||
                call.balance_changes
                    .iter()
                    .any(|b| b.address == core) ||
                call.logs
                    .iter()
                    .any(|log| log.address == core || transfer(log, core, topic).is_some())
        })
}

#[substreams::handlers::map]
pub fn map_protocol_changes(
    params: String,
    block: Block,
    slots: StoreGetRaw,
    balances: StoreGetBigInt,
) -> Result<tycho::BlockChanges> {
    let (cfg, seed) = config(&params, &block);
    let topic = hash(b"Transfer(address,address,uint256)");
    let mut output = tycho::BlockChanges { block: Some((&block).into()), ..Default::default() };
    let bootstrap = seed.is_some() ||
        block
            .balance_changes
            .iter()
            .any(|b| b.address == cfg.core);
    // Collapse a block into its final coherent snapshot, including repeated
    // registration, withdrawals, shared CASH updates and transfers in the same block.
    let Some(tx) = block
        .transactions()
        .filter(|tx| bootstrap || touches(tx, cfg.core, &topic))
        .last()
    else {
        return Ok(output);
    };
    let mut builder = tycho::TransactionChangesBuilder::new(&tx.into());
    let before = View { slots: &slots, balances: &balances, before: true };
    let after = View { before: false, ..before };
    let count = after.read(root("lanes") + 3).low_u64();
    for id in 0..count {
        let bytes = slots
            .get_last(lane_key(id))
            .context("missing lane registration")?;
        let asset = bytes
            .as_slice()
            .try_into()
            .context("invalid lane address")?;
        let lane = Lane { id, asset };
        emit(&mut builder, &cfg, lane, before.snapshot(&cfg, lane)?, after.snapshot(&cfg, lane)?);
    }
    output.changes.extend(builder.build());
    Ok(output)
}
