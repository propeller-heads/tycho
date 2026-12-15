use substreams_ethereum::pb::eth::v2::{Call, StorageChange, TransactionReceipt};

use super::*;

fn deployment() -> (Deployment, Seed) {
    let seed: Seed = serde_json::from_str(include_str!("../bootstrap.json")).unwrap();
    let cfg = Deployment {
        core: address(&seed.core),
        cash: address(&seed.cash),
        router: address(&seed.router),
    };
    (cfg, seed)
}

fn fields(cfg: &Deployment, seed: &Seed, lane: Lane) -> Fields {
    let mut fields = project(
        cfg,
        lane,
        |slot| {
            seed.storage
                .get(&slot_key(slot))
                .map(|v| U256::from_big_endian(&hex::decode(v).unwrap()))
                .unwrap_or_default()
        },
        false,
    )
    .unwrap();
    for (name, asset) in [("cash_balance", cfg.cash), ("base_balance", lane.asset)] {
        fields.insert(name.into(), hex::decode(&seed.balances[&hex::encode(asset)]).unwrap());
    }
    fields
}

#[test]
fn bsc_seed_decodes_registered_lanes_and_allocates_cash_once() {
    let (cfg, seed) = deployment();
    let mut builder = tycho::TransactionChangesBuilder::new(&tycho::Transaction::default());
    let usdt = U256::exp10(18);
    for (index, base) in seed.bases.iter().enumerate() {
        let lane = Lane { id: index as u64, asset: address(base) };
        let component = lane.component(&cfg);
        assert_eq!(component.id, format!("0x{}{:016x}", seed.core, index));
        assert_eq!(component.tokens[0], token(lane.asset));
        assert_eq!(component.tokens[1], cfg.cash);
        assert_eq!(component.static_att.len(), 4);
        let state = fields(&cfg, &seed, lane);
        assert_eq!(state["lane_paused"], [1]);
        assert_eq!(state["core_paused"], [1]);
        assert_eq!(state["unsupported_policy"], [0]);
        assert_eq!(state["router_registered"], [0]);
        assert_eq!(state["price_exponent"], 12i16.to_be_bytes());
        assert_eq!(state["block_delay"], [if index == 0 { 10 } else { 100 }]);
        assert_eq!(U256::from_big_endian(&state["cash_balance"]), usdt * 1000);
        assert_eq!(U256::from_big_endian(&state["principal_cash"]), usdt * 1000);
        assert_eq!(U256::from_big_endian(&state["cash_weighted_yield_rate_bps"]), U256::exp10(26));
        assert_eq!(U256::from_big_endian(&cash_tvl(&state)), usdt * 300);
        emit(&mut builder, &cfg, lane, None, Some(state));
    }
    let changes = builder.build().unwrap();
    assert_eq!(changes.component_changes.len(), 3);
    assert_eq!(changes.entity_changes.len(), 3);
    assert_eq!(changes.balance_changes.len(), 6);
    let total = changes
        .balance_changes
        .iter()
        .filter(|b| b.token == cfg.cash)
        .fold(U256::zero(), |v, b| v + U256::from_big_endian(&b.balance));
    assert_eq!(total, usdt * 900);
}

#[test]
fn target_changes_rebalance_tvl_without_affecting_quotable_cash() {
    let (cfg, seed) = deployment();
    let lane = Lane { id: 0, asset: NATIVE };
    let previous = fields(&cfg, &seed, lane);
    let mut next = previous.clone();
    next.insert("principal_target_bps".into(), 100_000u32.to_be_bytes().to_vec());
    let mut builder = tycho::TransactionChangesBuilder::new(&tycho::Transaction::default());
    emit(&mut builder, &cfg, lane, Some(previous), Some(next.clone()));
    let changes = builder.build().unwrap();
    assert_eq!(changes.balance_changes.len(), 1);
    assert_eq!(U256::from_big_endian(&changes.balance_changes[0].balance), U256::exp10(20));
    assert_eq!(
        changes.entity_changes[0]
            .attributes
            .len(),
        1
    );
    assert_eq!(changes.entity_changes[0].attributes[0].name, "principal_target_bps");
    let mut builder = tycho::TransactionChangesBuilder::new(&tycho::Transaction::default());
    emit(&mut builder, &cfg, lane, Some(next), None);
    let changes = builder.build().unwrap();
    assert!(changes
        .balance_changes
        .iter()
        .all(|b| b.balance == vec![0; 32]));
}

#[test]
fn discovers_new_id_from_config_and_ignores_reverted_sstores() {
    let (cfg, _) = deployment();
    let asset = [7; 20];
    let key = U256::from_big_endian(&asset);
    let config = word(mapping(root("lanes"), key));
    let log = Log {
        address: cfg.core.to_vec(),
        topics: vec![hash(b"LaneAdded(address)").to_vec(), word(key).to_vec()],
        ordinal: 40,
        ..Default::default()
    };
    let change = |ordinal: u64, encoded: u64| StorageChange {
        address: cfg.core.to_vec(),
        key: config.to_vec(),
        new_value: word(U256::from(encoded) | (U256::one() << 100)).to_vec(),
        ordinal,
        ..Default::default()
    };
    let tx = TransactionTrace {
        status: 1,
        receipt: Some(TransactionReceipt { logs: vec![log], ..Default::default() }),
        calls: vec![
            Call { storage_changes: vec![change(7, 4), change(39, 5)], ..Default::default() },
            Call {
                state_reverted: true,
                storage_changes: vec![change(18, 8)],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let block = Block { transaction_traces: vec![tx], ..Default::default() };
    let updates = writes(&block, cfg.core);
    assert!(updates.contains(&(7, lane_key(3), asset.to_vec())));
    assert!(updates.contains(&(39, lane_key(4), asset.to_vec())));
    assert!(!updates
        .iter()
        .any(|(ord, ..)| *ord == 18));
    let read = |slot| {
        if slot == U256::from_big_endian(&config) {
            U256::from_big_endian(&change(39, 5).new_value)
        } else {
            U256::zero()
        }
    };
    assert!(project(&cfg, Lane { id: 3, asset }, read, false).is_none());
    assert!(project(&cfg, Lane { id: 4, asset }, read, false).is_some());
    assert_eq!(
        project(&cfg, Lane { id: 4, asset }, read, true).unwrap()["unsupported_policy"],
        [1]
    );
}

#[test]
fn direct_transfers_track_both_directions_without_self_transfer_inflation() {
    let topic = hash(b"Transfer(address,address,uint256)");
    let core = [5; 20];
    let owner = word(U256::from_big_endian(&core)).to_vec();
    let mut log = Log {
        topics: vec![topic.to_vec(), vec![0; 32], owner.clone()],
        data: word(U256::from(27)).to_vec(),
        ..Default::default()
    };
    assert_eq!(transfer(&log, core, &topic), Some(BigInt::from(27)));
    log.topics.swap(1, 2);
    assert_eq!(transfer(&log, core, &topic), Some(BigInt::from(-27)));
    log.topics[2] = owner;
    assert!(transfer(&log, core, &topic).is_none());
}
