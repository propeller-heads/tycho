//! Fields of the transfer path that decide a fee. Each field that the transfer reads and a
//! privileged function writes gets another value through a state override, and the legs run again.
//! No function is called, so neither its name nor its argument checks matter: the question is what
//! the transfer code does with the field.
//!
//! - `find_fee_starts`, for a token that charges nothing: the values that start a fee. They make it
//!   a fee token.
//! - `find_charged_fee_fields`, for a token that charges a fee: the fields that lower it when set
//!   to
//!   0. They only tell where the fee is stored.

use std::collections::{BTreeMap, BTreeSet};

use alloy::primitives::{Bytes, B256, U256};
use futures::stream::{self, StreamExt};
use tracing::{debug, warn};

use super::{
    callers::{Callers, NEVER_CALLED, PRIVILEGED_CALL_CONCURRENCY},
    code::{CodeSummary, StorageField, HOLDER_FUNCTIONS},
    error::AnalysisError,
    evm::mapping_entry,
    market::Market,
    scenario::{Outcome, Scenario},
    simulator::Simulator,
    trace::TracedLegs,
};

/// Upper bound on field writes tried per token, each costing one simulation.
const MAX_FIELD_WRITES: usize = 48;
/// Value written into number fields: a fee rate of 50% in percent, 5% in per mille and 0.5% in
/// basis points. It is less than 100% in each, so that the buy still delivers part of its amount.
const NUMBER_VALUE: u64 = 50;
/// Fee changes of at most this many basis points come from rounding, not from the token.
const FEE_TOLERANCE_BPS: i64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldType {
    Uint { bits: usize },
    Bool,
}

impl FieldType {
    fn parse(abi_type: &str) -> Option<Self> {
        match abi_type {
            "bool" => Some(FieldType::Bool),
            _ => {
                let bits: usize = abi_type
                    .strip_prefix("uint")?
                    .parse()
                    .ok()?;
                (bits > 0 && bits <= 256 && bits.is_multiple_of(8))
                    .then_some(FieldType::Uint { bits })
            }
        }
    }

    fn bytes(self) -> usize {
        match self {
            FieldType::Uint { bits } => bits / 8,
            FieldType::Bool => 1,
        }
    }
}

/// A field of the transfer path at a concrete storage slot, and the functions that write it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferField {
    pub slot: B256,
    /// Byte offset from the low-order end of the slot, as Solidity packs storage.
    pub offset: u8,
    pub field_type: FieldType,
    /// For example "uint16 at slot 0x…0b, byte 2" or "mapping(address => bool)[pool] at slot
    /// 0x…".
    pub label: String,
    /// Selectors of the privileged functions that write the field.
    pub writers: Vec<Bytes>,
}

impl TransferField {
    /// The field's value in `word`.
    fn value_in(&self, word: B256) -> U256 {
        let (start, end) = self.byte_range();
        U256::from_be_slice(&word[start..end])
    }

    /// `word` with the field set to `value`, which must fit.
    fn written_into(&self, word: B256, value: U256) -> B256 {
        let (start, end) = self.byte_range();
        let mut word = word;
        word[start..end].copy_from_slice(&value.to_be_bytes::<32>()[32 - (end - start)..]);
        word
    }

    fn byte_range(&self) -> (usize, usize) {
        let end = 32 - usize::from(self.offset);
        (end - self.field_type.bytes(), end)
    }

    /// The value that may start a fee: `NUMBER_VALUE` or the other boolean. `None` when the field
    /// holds it already.
    fn fee_starting_value(&self, current: U256) -> Option<U256> {
        let value = match self.field_type {
            FieldType::Uint { .. } => U256::from(NUMBER_VALUE),
            FieldType::Bool => U256::from(u8::from(current.is_zero())),
        };
        (value != current).then_some(value)
    }

    /// The value that may lower a fee: 0 for a number. `None` for a boolean, and when the field
    /// holds 0 already.
    fn fee_lowering_value(&self, current: U256) -> Option<U256> {
        match self.field_type {
            FieldType::Uint { .. } => (!current.is_zero()).then_some(U256::ZERO),
            FieldType::Bool => None,
        }
    }
}

/// The fields of the transfer path that a privileged function can change: read without writing
/// by a traced leg, written by a function other than the holders' functions and with a caller,
/// and not the owner. Only number and boolean fields count. Plain fields come from evmole's
/// layout; entries of `address` mappings are found by their key, for each address that takes
/// part in the trade.
fn transfer_fields(
    code: &CodeSummary,
    market: &Market,
    callers: &Callers,
    read_only: &BTreeMap<B256, B256>,
) -> Vec<TransferField> {
    let owner_fields = code.owner_fields();
    let participants = market.participants;
    let parties = [
        ("pool", market.pool),
        ("trader", participants.trader),
        ("wallet", participants.wallet),
        ("token", market.token),
        ("router", participants.router),
        ("buyer", participants.buyer),
    ];
    let mut fields = Vec::new();
    for record in &code.storage {
        if owner_fields.contains(&(record.slot, record.offset)) {
            continue;
        }
        let Some(writers) = privileged_writers(code, record, callers) else { continue };
        if let Some(field_type) = FieldType::parse(&record.r#type) {
            if !read_only.contains_key(&record.slot) || overflows_slot(record.offset, field_type) {
                continue;
            }
            fields.push(TransferField {
                slot: record.slot,
                offset: record.offset,
                field_type,
                label: format!("{} at slot {}, byte {}", record.r#type, record.slot, record.offset),
                writers,
            });
            continue;
        }
        let Some(field_type) = address_mapping_value(&record.r#type) else { continue };
        for (name, key) in parties {
            let slot = mapping_entry(key, record.slot);
            if read_only.contains_key(&slot) {
                fields.push(TransferField {
                    slot,
                    offset: 0,
                    field_type,
                    label: format!("{}[{name}] at slot {}", record.r#type, record.slot),
                    writers: writers.clone(),
                });
            }
        }
    }
    fields
}

/// Whether a field of `field_type` at `offset` would run past the end of its slot.
fn overflows_slot(offset: u8, field_type: FieldType) -> bool {
    usize::from(offset) + field_type.bytes() > 32
}

/// The value type of a `mapping(address => T)` with a `T` this module writes.
fn address_mapping_value(abi_type: &str) -> Option<FieldType> {
    let compact = abi_type.replace(' ', "");
    let value = compact
        .strip_prefix("mapping(address=>")?
        .strip_suffix(')')?;
    FieldType::parse(value)
}

/// The functions with a caller that write `record`, unless a holder's function writes it too:
/// then it is a balance or an allowance, not configuration.
fn privileged_writers(
    code: &CodeSummary,
    record: &StorageField,
    callers: &Callers,
) -> Option<Vec<Bytes>> {
    let written_by_holders = record.writes.iter().any(|w| {
        HOLDER_FUNCTIONS
            .iter()
            .any(|h| w.as_ref() == h)
    });
    if written_by_holders {
        return None;
    }
    let state_changing: BTreeSet<&Bytes> = code
        .functions
        .iter()
        .filter(|f| f.may_change_state())
        .map(|f| &f.selector)
        .collect();
    let writers: Vec<Bytes> = record
        .writes
        .iter()
        .filter(|w| state_changing.contains(w))
        .filter(|w| {
            !NEVER_CALLED
                .iter()
                .any(|n| w.as_ref() == n)
        })
        .filter(|w| callers.caller_of(w).is_some())
        .cloned()
        .collect();
    (!writers.is_empty()).then_some(writers)
}

/// One field set to one value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldWrite {
    pub field: TransferField,
    pub value: U256,
}

/// The legs run with `writes` applied.
#[derive(Debug, Clone)]
pub struct FieldProbe {
    pub name: String,
    pub writes: Vec<FieldWrite>,
}

impl FieldProbe {
    /// The slot values to override: `read_only` with every write applied, packed fields of one
    /// slot together.
    fn slots(&self, read_only: &BTreeMap<B256, B256>) -> BTreeMap<B256, B256> {
        let mut slots = BTreeMap::new();
        for write in &self.writes {
            let slot = write.field.slot;
            let word = slots
                .get(&slot)
                .or_else(|| read_only.get(&slot))
                .copied()
                .unwrap_or_default();
            slots.insert(
                slot,
                write
                    .field
                    .written_into(word, write.value),
            );
        }
        slots
    }
}

/// One write to each field that `new_value` gives a value for, from the field and its current
/// value, cut to `MAX_FIELD_WRITES`.
fn field_probes(
    fields: &[TransferField],
    read_only: &BTreeMap<B256, B256>,
    new_value: impl Fn(&TransferField, U256) -> Option<U256>,
) -> Vec<FieldProbe> {
    let mut probes = Vec::new();
    for field in fields {
        let current = field.value_in(
            read_only
                .get(&field.slot)
                .copied()
                .unwrap_or_default(),
        );
        if let Some(value) = new_value(field, current) {
            probes.push(FieldProbe {
                name: format!("field:{}={value}", field.label),
                writes: vec![FieldWrite { field: field.clone(), value }],
            });
        }
    }
    probes.truncate(MAX_FIELD_WRITES);
    probes
}

/// A field write that started a fee.
#[derive(Debug, Clone)]
pub struct FeeStart {
    pub probe: FieldProbe,
    /// What the write changed, e.g. "the legs charged buy 500 bp, transfer 500 bp, sell 500 bp".
    pub change: String,
}

impl FeeStart {
    /// A start by writing 100 into a `uint16` at `slot` and `offset`, which `writer` writes.
    #[cfg(test)]
    pub fn for_test(slot: B256, offset: u8, writer: Bytes) -> Self {
        let field = TransferField {
            slot,
            offset,
            field_type: FieldType::Uint { bits: 16 },
            label: format!("uint16 at slot {slot}, byte {offset}"),
            writers: vec![writer],
        };
        let probe = FieldProbe {
            name: "field:test".to_string(),
            writes: vec![FieldWrite { field, value: U256::from(100) }],
        };
        Self { probe, change: "the legs charged buy 100 bp".to_string() }
    }

    /// For the verdict's reason.
    pub fn describe(&self) -> String {
        let mut writes = Vec::new();
        let mut writers = BTreeSet::new();
        for write in &self.probe.writes {
            writes.push(format!("{} set to {}", write.field.label, write.value));
            writers.extend(
                write
                    .field
                    .writers
                    .iter()
                    .map(ToString::to_string),
            );
        }
        format!(
            "the token charges no fee now, but with {} {}; written by {}",
            writes.join(" and "),
            self.change,
            writers
                .into_iter()
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

/// Finds storage fields that, with another value, make the token charge a fee.
///
/// A "field write" changes the token's storage only inside one simulation, through a state
/// override. It sends no transaction, and no function of the token runs to make the change.
///
/// 1. Select the fields: those a traced leg of `base` reads without writing, and a privileged
///    function writes. A token that already charges a fee, fails a leg or calls another contract
///    gets none, because the result could not change its verdict.
/// 2. Give each field one new value: 50 for a number, the opposite for a boolean. At most
///    `MAX_FIELD_WRITES` are tried, and each one alone.
/// 3. Simulate the buy, the transfer and the sell with the new value in storage.
/// 4. Keep the writes after which a leg that ran charges more than `FEE_TOLERANCE_BPS` above
///    `base`.
///
/// Fails when a simulation could not run: a missed fee would let the token pass as `Ok`.
pub async fn find_fee_starts(
    simulator: &Simulator,
    code: &CodeSummary,
    callers: &Callers,
    traces: &TracedLegs,
    base: &Outcome,
) -> Result<Vec<FeeStart>, AnalysisError> {
    let charges_nothing =
        base.all_legs_ok() && base.delivered_exact_amounts() && traces.calls.is_empty();
    if !charges_nothing {
        return Ok(Vec::new());
    }
    let read_only = &traces.read_only_slots;
    let fields = transfer_fields(code, simulator.market(), callers, read_only);
    let probes = field_probes(&fields, read_only, TransferField::fee_starting_value);
    let mut starts = Vec::new();
    for (probe, outcome) in run_field_probes(simulator, probes, read_only).await {
        let outcome = outcome.map_err(|e| e.in_step(probe.name.clone()))?;
        if let Some(change) = fee_change(base, &outcome) {
            starts.push(FeeStart { probe, change });
        }
    }
    Ok(starts)
}

/// Finds the storage fields that hold the fee of a token that charges one.
///
/// Works as `find_fee_starts`, with these differences: it runs only when every leg of `base` passed
/// and one charged more than `FEE_TOLERANCE_BPS`, it sets each number field to 0, and it keeps the
/// writes after which every leg passes and one of them charges less by more than
/// `FEE_TOLERANCE_BPS`.
///
/// The result does not change the verdict, so a write whose simulation could not run is logged and
/// left out.
pub async fn find_charged_fee_fields(
    simulator: &Simulator,
    code: &CodeSummary,
    callers: &Callers,
    traces: &TracedLegs,
    base: &Outcome,
) -> Vec<FieldProbe> {
    if !base.all_legs_ok() || highest_fee(base) <= FEE_TOLERANCE_BPS {
        return Vec::new();
    }
    let read_only = &traces.read_only_slots;
    let fields = transfer_fields(code, simulator.market(), callers, read_only);
    let probes = field_probes(&fields, read_only, TransferField::fee_lowering_value);
    let mut lowering = Vec::new();
    for (probe, outcome) in run_field_probes(simulator, probes, read_only).await {
        match outcome {
            Ok(outcome) => {
                if lowers_fee(base, &outcome) {
                    lowering.push(probe);
                }
            }
            Err(error) => {
                let token = simulator.market().token;
                warn!(?token, probe = probe.name, %error, "Field probe failed")
            }
        }
    }
    lowering
}

/// Runs the legs once for each of `probes`, with its writes in the token's storage.
async fn run_field_probes(
    simulator: &Simulator,
    probes: Vec<FieldProbe>,
    read_only: &BTreeMap<B256, B256>,
) -> Vec<(FieldProbe, Result<Outcome, AnalysisError>)> {
    let token = simulator.market().token;
    debug!(?token, read_only = read_only.len(), probes = probes.len(), "Running field probes");
    let runs: Vec<_> = probes
        .iter()
        .map(|probe| {
            let simulator = simulator.with_storage(token, probe.slots(read_only));
            async move {
                simulator
                    .outcome_of(&Scenario::realistic(&probe.name))
                    .await
            }
        })
        .collect();
    let outcomes: Vec<Result<Outcome, AnalysisError>> = stream::iter(runs)
        .buffered(PRIVILEGED_CALL_CONCURRENCY)
        .collect()
        .await;
    probes
        .into_iter()
        .zip(outcomes)
        .collect()
}

/// The highest fee of any leg that ran, in basis points.
fn highest_fee(outcome: &Outcome) -> i64 {
    i64::try_from(outcome.fees().max_tax()).unwrap_or(i64::MAX)
}

/// Whether every leg of `outcome` passed and one charged less than it did in `base`. Each leg is
/// compared on its own: a token can store the fees of the buy and the sell in separate fields.
fn lowers_fee(base: &Outcome, outcome: &Outcome) -> bool {
    if !outcome.all_legs_ok() {
        return false;
    }
    let (before, after) = (base.fees(), outcome.fees());
    [(before.buy, after.buy), (before.transfer, after.transfer), (before.sell, after.sell)]
        .into_iter()
        .any(|leg| match leg {
            (Some(before), Some(after)) => after.saturating_add(FEE_TOLERANCE_BPS) < before,
            (Some(_), None) | (None, Some(_)) | (None, None) => false,
        })
}

/// What started in `outcome` compared with `base`, a run without a fee: a fee above the
/// tolerance on a leg that ran. A leg that failed without a fee shows a limit or a gate, not a
/// fee.
fn fee_change(base: &Outcome, outcome: &Outcome) -> Option<String> {
    let fees = outcome.fees();
    if highest_fee(outcome) <= highest_fee(base).saturating_add(FEE_TOLERANCE_BPS) {
        return None;
    }
    let leg = |fee: Option<i64>| fee.map_or_else(|| "-".to_string(), |bps| format!("{bps} bp"));
    Some(format!(
        "the legs charged buy {}, transfer {}, sell {}",
        leg(fees.buy),
        leg(fees.transfer),
        leg(fees.sell)
    ))
}

#[cfg(test)]
mod tests {
    use alloy::{
        primitives::{keccak256, Address, LogData},
        rpc::types::Log,
    };

    use super::*;
    use crate::{
        rpc::EthereumRpcClient,
        services::token_analyzer::simulation::{
            callers::tests::callers,
            code::FunctionSummary,
            legs::Route,
            market,
            scenario::tests::{legs, outcome},
        },
    };

    const TOKEN: Address = Address::repeat_byte(7);
    const POOL: Address = Address::repeat_byte(8);
    const OWNER: Address = Address::repeat_byte(9);

    fn market() -> Market {
        Market { token: TOKEN, pool: POOL, ..market::tests::market() }
    }

    fn selector(signature: &str) -> Bytes {
        Bytes::copy_from_slice(&keccak256(signature)[..4])
    }

    fn function(signature: &str) -> FunctionSummary {
        FunctionSummary {
            selector: selector(signature),
            arguments: None,
            state_mutability: Some("nonpayable".to_string()),
        }
    }

    fn field(slot: u8, offset: u8, abi_type: &str, writers: &[&str]) -> StorageField {
        StorageField {
            slot: B256::with_last_byte(slot),
            offset,
            r#type: abi_type.to_string(),
            reads: vec![selector("transfer(address,uint256)")],
            writes: writers
                .iter()
                .map(|w| selector(w))
                .collect(),
        }
    }

    /// A token with a packed fee next to a flag, an exemption mapping, a balance mapping, and
    /// a field nothing writes.
    fn token() -> CodeSummary {
        CodeSummary {
            functions: ["setFee(uint16)", "setExempt(address,bool)", "transfer(address,uint256)"]
                .into_iter()
                .map(function)
                .collect(),
            storage: vec![
                field(1, 0, "bool", &["setFee(uint16)"]),
                field(1, 1, "uint16", &["setFee(uint16)"]),
                field(2, 0, "mapping(address => bool)", &["setExempt(address,bool)"]),
                field(3, 0, "mapping(address => uint256)", &["transfer(address,uint256)"]),
                field(4, 0, "uint256", &[]),
            ],
        }
    }

    fn read_only(market: &Market) -> BTreeMap<B256, B256> {
        BTreeMap::from([
            (B256::with_last_byte(1), B256::with_last_byte(1)),
            (mapping_entry(market.pool, B256::with_last_byte(2)), B256::ZERO),
            (mapping_entry(market.pool, B256::with_last_byte(3)), B256::ZERO),
            (B256::with_last_byte(4), B256::ZERO),
        ])
    }

    #[test]
    fn finds_privileged_fields_the_transfer_reads() {
        let market = market();
        let code = token();
        let fields =
            transfer_fields(&code, &market, &callers(&code, Some(OWNER)), &read_only(&market));
        let labels: Vec<&str> = fields
            .iter()
            .map(|f| f.label.as_str())
            .collect();
        assert_eq!(labels.len(), 3, "{labels:?}");
        assert!(labels[0].starts_with("bool at slot"));
        assert!(labels[1].starts_with("uint16 at slot"));
        assert!(labels[2].starts_with("mapping(address => bool)[pool]"));
        assert_eq!(fields[2].slot, mapping_entry(market.pool, B256::with_last_byte(2)));
    }

    #[test]
    fn a_field_nobody_can_call_a_writer_of_is_left_out() {
        let market = market();
        let code = token();
        let fields = transfer_fields(&code, &market, &callers(&code, None), &read_only(&market));
        assert!(fields.is_empty());
    }

    #[test]
    fn address_fields_are_left_out() {
        let market = market();
        let code = CodeSummary {
            functions: vec![function("setRouter(address)")],
            storage: vec![
                field(6, 0, "address", &["setRouter(address)"]),
                field(7, 0, "mapping(address => address)", &["setRouter(address)"]),
            ],
        };
        let read_only = BTreeMap::from([
            (B256::with_last_byte(6), Address::repeat_byte(4).into_word()),
            (mapping_entry(market.pool, B256::with_last_byte(7)), B256::ZERO),
        ]);
        let fields = transfer_fields(&code, &market, &callers(&code, Some(OWNER)), &read_only);
        assert!(fields.is_empty());
    }

    #[test]
    fn writes_packed_fields_without_touching_their_neighbours() {
        let market = market();
        let code = token();
        let read_only = read_only(&market);
        let fields = transfer_fields(&code, &market, &callers(&code, Some(OWNER)), &read_only);
        let probes = field_probes(&fields, &read_only, TransferField::fee_starting_value);
        let names: Vec<&str> = probes
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        // The flag is true, so only false is tried; the fee gets the number; the exemption is
        // false, so only true.
        assert_eq!(probes.len(), 3, "{names:?}");
        assert!(names[0].ends_with("=0"));

        let flag = probes[0].slots(&read_only);
        assert_eq!(flag[&B256::with_last_byte(1)], B256::ZERO);
        let fee = probes[1].slots(&read_only);
        let mut packed = B256::with_last_byte(1);
        packed[29..31].copy_from_slice(&50u16.to_be_bytes());
        assert_eq!(fee[&B256::with_last_byte(1)], packed);
        let exemption = probes
            .last()
            .expect("exemption")
            .slots(&read_only);
        assert_eq!(exemption[&fields[2].slot], B256::with_last_byte(1));
    }

    #[test]
    fn skips_the_number_that_the_field_holds() {
        let field = TransferField {
            slot: B256::ZERO,
            offset: 0,
            field_type: FieldType::Uint { bits: 8 },
            label: String::new(),
            writers: vec![],
        };
        assert_eq!(field.fee_starting_value(U256::ZERO), Some(U256::from(50)));
        assert_eq!(field.fee_starting_value(U256::from(50)), None);
        assert_eq!(field.fee_lowering_value(U256::from(50)), Some(U256::ZERO));
        assert_eq!(field.fee_lowering_value(U256::ZERO), None);
    }

    #[test]
    fn only_number_fields_are_set_to_zero_to_lower_a_fee() {
        let market = market();
        let code = token();
        let mut read_only = read_only(&market);
        // The flag is true and the fee next to it is 5.
        let mut packed = B256::with_last_byte(1);
        packed[30] = 5;
        read_only.insert(B256::with_last_byte(1), packed);
        let fields = transfer_fields(&code, &market, &callers(&code, Some(OWNER)), &read_only);
        let probes = field_probes(&fields, &read_only, TransferField::fee_lowering_value);
        assert_eq!(probes.len(), 1);
        assert_eq!(probes[0].slots(&read_only)[&B256::with_last_byte(1)], B256::with_last_byte(1));
    }

    #[test]
    fn a_fee_is_lowered_only_when_every_leg_still_passes() {
        let base = outcome(Some(legs(true, true, 400)));
        let lower = outcome(Some(legs(true, true, 490)));
        assert!(lowers_fee(&base, &lower));
        assert!(!lowers_fee(&base, &base));
        assert!(!lowers_fee(&base, &outcome(Some(legs(true, false, 0)))));
    }

    #[test]
    fn a_lower_fee_on_one_leg_counts_while_another_leg_charges_as_before() {
        // The transfer keeps its 100 bp; the sell goes from 100 bp to none.
        let mut base = outcome(Some(legs(true, true, 495)));
        base.sell_arrived = U256::from(495);
        let without_sell_fee = outcome(Some(legs(true, true, 500)));
        assert_eq!(highest_fee(&base), highest_fee(&without_sell_fee));
        assert!(lowers_fee(&base, &without_sell_fee));
    }

    /// Legs that deliver exactly what was sent.
    fn exact() -> Outcome {
        let mut exact = outcome(Some(legs(true, true, 500)));
        exact.sent = U256::from(1000);
        let legs = exact.legs.as_mut().expect("legs");
        legs.transferReceived = legs.transferSent;
        exact
    }

    /// A simulator whose node refuses every simulation, with `simulations` of them expected.
    async fn refusing_node(simulations: usize) -> (mockito::ServerGuard, mockito::Mock, Simulator) {
        let mut server = mockito::Server::new_async().await;
        let refused = server
            .mock("POST", "/")
            .match_body(mockito::Matcher::Regex("eth_simulateV1".to_string()))
            .with_status(400)
            .expect(simulations)
            .create_async()
            .await;
        let rpc = EthereumRpcClient::new(&server.url()).expect("client");
        let simulator = Simulator::new(&rpc, market(), Route::Direct, Default::default());
        (server, refused, simulator)
    }

    fn traces() -> TracedLegs {
        let mut read_only = read_only(&market());
        let mut packed = B256::with_last_byte(1);
        packed[30] = 5;
        read_only.insert(B256::with_last_byte(1), packed);
        TracedLegs { read_only_slots: read_only, ..Default::default() }
    }

    #[tokio::test]
    async fn a_fee_start_that_could_not_be_simulated_fails_the_analysis() {
        let (_server, refused, simulator) = refusing_node(3).await;
        let code = token();
        let callers = callers(&code, Some(OWNER));
        let result = find_fee_starts(&simulator, &code, &callers, &traces(), &exact()).await;
        let error = result
            .expect_err("the node refused")
            .to_string();
        assert!(error.starts_with("field:bool at slot"), "{error}");
        refused.assert_async().await;
    }

    #[tokio::test]
    async fn a_charged_fee_field_that_could_not_be_simulated_is_left_out() {
        let (_server, refused, simulator) = refusing_node(1).await;
        let code = token();
        let callers = callers(&code, Some(OWNER));
        let taxed = outcome(Some(legs(true, true, 400)));
        let fields = find_charged_fee_fields(&simulator, &code, &callers, &traces(), &taxed).await;
        assert!(fields.is_empty());
        refused.assert_async().await;
    }

    fn log(address: Address, topic: B256) -> Log {
        Log {
            inner: alloy::primitives::Log {
                address,
                data: LogData::new_unchecked(vec![topic], Default::default()),
            },
            ..Default::default()
        }
    }

    #[test]
    fn a_fee_starts_a_fee_and_failed_legs_or_new_events_do_not() {
        let transfer = keccak256("Transfer(address,address,uint256)");
        let mut base = outcome(Some(legs(true, true, 500)));
        base.legs
            .as_mut()
            .expect("legs")
            .transferReceived = U256::from(500);
        base.sent = U256::from(1000);
        base.leg_logs = vec![log(TOKEN, transfer)];

        assert_eq!(fee_change(&base, &base), None);

        let taxed = outcome(Some(legs(true, true, 450)));
        assert!(fee_change(&base, &taxed).is_some_and(|c| c.contains("sell 1000 bp")));

        let mut called = base.clone();
        called
            .leg_logs
            .push(log(Address::repeat_byte(7), B256::ZERO));
        assert_eq!(fee_change(&base, &called), None);

        let mut blocked = base.clone();
        blocked
            .legs
            .as_mut()
            .expect("legs")
            .sellOk = false;
        assert_eq!(fee_change(&base, &blocked), None);

        let mut taxed_then_blocked = taxed;
        taxed_then_blocked
            .legs
            .as_mut()
            .expect("legs")
            .sellOk = false;
        assert!(fee_change(&base, &taxed_then_blocked).is_some_and(|c| c.contains("buy 99 bp")));
    }

    #[test]
    fn reads_address_mapping_value_types() {
        assert_eq!(address_mapping_value("mapping(address => bool)"), Some(FieldType::Bool));
        assert_eq!(
            address_mapping_value("mapping(address => uint256)"),
            Some(FieldType::Uint { bits: 256 })
        );
        assert_eq!(address_mapping_value("mapping(uint256 => bool)"), None);
        assert_eq!(address_mapping_value("mapping(address => mapping(address => uint256))"), None);
    }
}
