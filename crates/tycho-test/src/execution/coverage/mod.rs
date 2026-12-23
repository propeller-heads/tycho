//! Records what the traced execution checks of a run executed, by tracing each of them once more
//! under a JavaScript tracer on a local anvil fork of the run's RPC, and writes the result as a
//! coverage file.

use std::{
    collections::{btree_map::Entry, BTreeMap, BTreeSet},
    path::Path,
};

use alloy::{
    primitives::{Address, Bytes, B256},
    rpc::{
        client::{ClientBuilder, RpcClient},
        types::{Block, BlockId, TransactionRequest},
    },
};
use alloy_rpc_types_trace::geth::{GethDebugTracerType, GethDebugTracingCallOptions};
use futures::{stream, StreamExt};
use miette::{miette, IntoDiagnostic, WrapErr};
use serde::{ser::SerializeSeq, Deserialize, Serialize, Serializer};
use tokio::sync::Mutex;
use tracing::info;

use crate::execution::{
    coverage::fork::{Fork, ANVIL},
    encoding::PlantedContract,
    execution_simulator::{trace_call_params, SimulationBase},
    models::SimulationInput,
};

mod fork;

/// The JavaScript tracer whose result is a [`Trace`].
const TRACER: &str = include_str!("tracer.js");

/// A JavaScript trace runs the tracer on every opcode, so a node answers it far slower than a
/// built-in trace; a few at once keep a run's coverage traces from queueing behind one another.
const MAX_CONCURRENT_TRACES: usize = 4;

/// An address that serializes as lowercase hex, the form a coverage file uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(transparent)]
struct Account(Address);

impl Serialize for Account {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&format_args!("{:#x}", self.0))
    }
}

/// A call frame: the address whose bytecode ran and the entry key of the frame's input.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Frame {
    code: Account,
    key: String,
}

/// Which way a JUMPI went.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Direction {
    Taken,
    Fallthrough,
}

/// One edge of the JUMPI at `pc`, executed in a frame of `code` entered with `key`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Edge {
    code: Account,
    key: String,
    pc: u64,
    edge: Direction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum ReadOp {
    Sload,
    Tload,
}

/// A read of `slot` of the account `storage` by the opcode at `pc`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Read {
    code: Account,
    storage: Account,
    key: String,
    pc: u64,
    op: ReadOp,
    slot: B256,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum CallOp {
    Call,
    Staticcall,
    Delegatecall,
    Callcode,
}

/// A call to `target` by the opcode at `pc`; `selector` is the entry key of the frame it opens.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Call {
    code: Account,
    key: String,
    pc: u64,
    op: CallOp,
    target: Account,
    selector: String,
}

/// A KECCAK256 result and the bytes it hashed.
#[derive(Debug, Serialize, Deserialize)]
struct Hash {
    hash: B256,
    input: Bytes,
}

/// A record and how many times it was executed.
#[derive(Debug, Serialize, Deserialize)]
struct Counted<T> {
    #[serde(flatten)]
    record: T,
    count: u64,
}

/// What the tracer returns for one traced call.
#[derive(Debug, Deserialize)]
struct Trace {
    frames: Vec<Counted<Frame>>,
    edges: Vec<Counted<Edge>>,
    reads: Vec<Counted<Read>>,
    calls: Vec<Counted<Call>>,
    hashes: Vec<Hash>,
}

/// The runtime bytecode that ran at an address, and the block it was last seen at.
#[derive(Debug)]
struct Code {
    bytecode: Bytes,
    block: u64,
}

/// Everything recorded so far, in the layout of a coverage file after its run-wide fields.
#[derive(Debug, Default, Serialize)]
struct Recorded {
    traces: u64,
    harness_contracts: BTreeMap<Account, PlantedContract>,
    #[serde(serialize_with = "bytecode")]
    code: BTreeMap<Account, Code>,
    #[serde(serialize_with = "counted")]
    frames: BTreeMap<Frame, u64>,
    #[serde(serialize_with = "counted")]
    edges: BTreeMap<Edge, u64>,
    #[serde(serialize_with = "counted")]
    reads: BTreeMap<Read, u64>,
    #[serde(serialize_with = "counted")]
    calls: BTreeMap<Call, u64>,
    #[serde(serialize_with = "hashes")]
    hashes: BTreeMap<B256, Bytes>,
    attributes: BTreeSet<String>,
    indexed_contracts: BTreeSet<Account>,
}

impl Recorded {
    /// Adds one traced call: its counts are summed into the records, and its hashes kept once.
    fn add(&mut self, trace: Trace) {
        let Trace { frames, edges, reads, calls, hashes } = trace;
        self.traces += 1;
        add_counts(&mut self.frames, frames);
        add_counts(&mut self.edges, edges);
        add_counts(&mut self.reads, reads);
        add_counts(&mut self.calls, calls);
        self.hashes.extend(
            hashes
                .into_iter()
                .map(|Hash { hash, input }| (hash, input)),
        );
    }

    /// Whether the code that ran at `address` in a trace of `block` is recorded.
    fn has_code_at(&self, address: Account, block: u64) -> bool {
        self.code
            .get(&address)
            .is_some_and(|code| code.block == block)
    }

    /// Records `bytecode` as the code that ran at `address` in a trace of `block`.
    ///
    /// # Errors
    /// When other code ran at the address in a trace of another block: a coverage file holds one
    /// bytecode per address.
    fn keep_code(&mut self, address: Account, bytecode: Bytes, block: u64) -> miette::Result<()> {
        match self.code.entry(address) {
            Entry::Vacant(entry) => {
                entry.insert(Code { bytecode, block });
            }
            Entry::Occupied(mut entry) => {
                let known = entry.get_mut();
                if known.bytecode != bytecode {
                    return Err(miette!(
                        "The code of {:#x} at block {block} differs from its code at block {}. A \
                         coverage file holds one bytecode per address, so one run cannot cover \
                         both blocks: record the tests of each in a run of its own, with \
                         `--match-test`.",
                        address.0,
                        known.block
                    ));
                }
                known.block = block;
            }
        }
        Ok(())
    }
}

fn add_counts<T: Ord>(records: &mut BTreeMap<T, u64>, counted: Vec<Counted<T>>) {
    for Counted { record, count } in counted {
        *records.entry(record).or_default() += count;
    }
}

/// Serializes records and their counts as a list of [`Counted`].
fn counted<T: Serialize, S: Serializer>(
    records: &BTreeMap<T, u64>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut list = serializer.serialize_seq(Some(records.len()))?;
    for (record, count) in records {
        list.serialize_element(&Counted { record, count: *count })?;
    }
    list.end()
}

/// Serializes the code of each address as its bytecode.
fn bytecode<S: Serializer>(
    code: &BTreeMap<Account, Code>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_map(
        code.iter()
            .map(|(address, code)| (address, &code.bytecode)),
    )
}

/// Serializes hashes and their inputs as a list of [`Hash`].
fn hashes<S: Serializer>(hashes: &BTreeMap<B256, Bytes>, serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Borrowed<'a> {
        hash: &'a B256,
        input: &'a Bytes,
    }
    let mut list = serializer.serialize_seq(Some(hashes.len()))?;
    for (hash, input) in hashes {
        list.serialize_element(&Borrowed { hash, input })?;
    }
    list.end()
}

/// A coverage file: the run it describes, then what was recorded.
#[derive(Serialize)]
struct CoverageFile<'a> {
    chain: &'a str,
    protocol_system: &'a str,
    passed: bool,
    #[serde(flatten)]
    recorded: &'a Recorded,
}

/// Collects what the traced execution checks of a run executed. Pass it to
/// [`simulate_swap_transaction`](super::simulate_swap_transaction) for every batch of the run,
/// [`stop_fork`](Self::stop_fork) when the checks on a block are done, and
/// [`write`](Self::write) the coverage file when the run ends.
///
/// The coverage traces run on a local anvil fork of the run's RPC, pinned at the block whose state
/// the batch simulates on. The recorder starts a fork for the first batch on a block, stopping the
/// one it runs for another block, and keeps it for the batches on the same block that follow.
#[derive(Default)]
pub struct CoverageRecorder {
    recorded: Mutex<Recorded>,
    fork: Mutex<Option<Fork>>,
}

impl CoverageRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Notes the attribute names of components the run tested, and the accounts whose storage the
    /// indexer tracked for them.
    pub async fn note_components(
        &self,
        attributes: impl IntoIterator<Item = String>,
        indexed_contracts: impl IntoIterator<Item = Address>,
    ) {
        let mut recorded = self.recorded.lock().await;
        recorded.attributes.extend(attributes);
        recorded.indexed_contracts.extend(
            indexed_contracts
                .into_iter()
                .map(Account),
        );
    }

    /// Stops the anvil fork the recorder runs, if it runs one.
    pub async fn stop_fork(&self) {
        let running = self.fork.lock().await.take();
        if let Some(fork) = running {
            fork.stop().await;
        }
    }

    /// Writes the coverage file of the run to `path`. `passed` is whether the run as a whole
    /// passed.
    pub async fn write(
        &self,
        path: &Path,
        chain: &str,
        protocol_system: &str,
        passed: bool,
    ) -> miette::Result<()> {
        let recorded = self.recorded.lock().await;
        let file = CoverageFile { chain, protocol_system, passed, recorded: &recorded };
        let json = serde_json::to_string_pretty(&file)
            .into_diagnostic()
            .wrap_err("Failed to serialize the coverage file")?;
        std::fs::write(path, json)
            .into_diagnostic()
            .wrap_err_with(|| format!("Failed to write the coverage file {}", path.display()))
    }

    /// Traces each of `inputs` once more on the state `base` names for `block`, under the
    /// JavaScript tracer, on an anvil fork of the node at `rpc_url` pinned at that state's block,
    /// and adds what they executed. `planted` names the contracts the inputs' state overwrites
    /// plant code at.
    ///
    /// # Errors
    /// When the state's block is pending, when the fork does not start (see [`Fork::start`]), and
    /// as [`record_on`](Self::record_on).
    pub(super) async fn record(
        &self,
        rpc_url: &str,
        inputs: &[&SimulationInput],
        block: &Block,
        base: SimulationBase,
        planted: BTreeMap<Address, PlantedContract>,
    ) -> miette::Result<()> {
        let state_block = state_block_number(block, base)?;
        let mut running = self.fork.lock().await;
        let fork = match running.take() {
            Some(fork) if fork.block() == state_block => fork,
            other => {
                if let Some(fork) = other {
                    fork.stop().await;
                }
                let fork = Fork::start(ANVIL, rpc_url, state_block).await?;
                info!("Started an anvil fork at block {state_block} for the coverage traces");
                fork
            }
        };
        let fork = running.insert(fork);
        self.record_on(fork.url(), inputs, block, base, planted)
            .await
            .wrap_err_with(|| {
                format!("Failed to record coverage on the anvil fork at block {state_block}")
            })
    }

    /// [`record`](Self::record) on the node at `node_url`, which must hold the state `base` names
    /// for `block`. The bytecode of an address whose code ran is what the input's state overwrites
    /// plant there, and otherwise read from that node.
    ///
    /// # Errors
    /// When the node refuses a trace or its result is not the tracer's, when it does not return
    /// an address's code, and when an address ran other code in a trace of another block.
    async fn record_on(
        &self,
        node_url: &str,
        inputs: &[&SimulationInput],
        block: &Block,
        base: SimulationBase,
        planted: BTreeMap<Address, PlantedContract>,
    ) -> miette::Result<()> {
        let state_block = state_block_number(block, base)?;
        let client: RpcClient = ClientBuilder::default().http(
            node_url
                .parse()
                .into_diagnostic()
                .wrap_err("The URL of the node to trace on does not parse")?,
        );
        let block_id = base.state_block_id(block);
        let client = &client;
        // Built up front: a lazy iterator over the borrowed inputs, held in the stream across
        // its awaits, keeps the compiler from proving this future `Send` (rust-lang/rust#100013).
        let calls: Vec<_> = inputs
            .iter()
            .map(|input| trace_call_params(input, block, base, javascript_tracer()))
            .collect();
        let mut traces = stream::iter(calls.into_iter().enumerate())
            .map(|(index, params)| async move { (index, trace(client, &params).await) })
            .buffer_unordered(MAX_CONCURRENT_TRACES);

        let mut recorded = self.recorded.lock().await;
        while let Some((index, trace)) = traces.next().await {
            let input = inputs[index];
            let trace = trace?;
            for Counted { record: Frame { code, key: _ }, count: _ } in &trace.frames {
                let bytecode = match planted_code(input, &code.0) {
                    Some(bytecode) => bytecode.clone(),
                    None if recorded.has_code_at(*code, state_block) => continue,
                    None => client
                        .request("eth_getCode", (code.0, block_id))
                        .await
                        .into_diagnostic()
                        .wrap_err_with(|| {
                            format!("Failed to read the code of {:#x} for the coverage", code.0)
                        })?,
                };
                recorded.keep_code(*code, bytecode, state_block)?;
            }
            recorded.add(trace);
        }
        recorded.harness_contracts.extend(
            planted
                .into_iter()
                .map(|(address, contract)| (Account(address), contract)),
        );
        Ok(())
    }
}

/// The number of the block whose state a simulation for `block` on `base` reads.
///
/// # Errors
/// When no mined block has that state, as for a pending block: a fork is pinned at a mined block.
fn state_block_number(block: &Block, base: SimulationBase) -> miette::Result<u64> {
    base.state_block_number(block)
        .ok_or_else(|| {
            miette!(
                "Coverage is traced on a fork pinned at a mined block, and the state to simulate \
                 on is that of a pending block"
            )
        })
}

/// Checks that the anvil a [`CoverageRecorder`] starts its forks with is installed.
///
/// # Errors
/// When `anvil` is not on the PATH or does not run.
pub async fn require_anvil() -> miette::Result<()> {
    fork::require(ANVIL).await
}

fn javascript_tracer() -> GethDebugTracerType {
    GethDebugTracerType::JsTracer(TRACER.to_string())
}

/// Sends one `debug_traceCall` whose tracer is [`TRACER`].
async fn trace(
    client: &RpcClient,
    params: &(TransactionRequest, BlockId, GethDebugTracingCallOptions),
) -> miette::Result<Trace> {
    client
        .request("debug_traceCall", params)
        .await
        .map_err(|e| miette!("The node did not trace a call under the coverage tracer: {e}"))
}

/// The bytecode `input`'s state overwrites plant at `address`, if they plant any.
fn planted_code<'a>(input: &'a SimulationInput, address: &Address) -> Option<&'a Bytes> {
    input
        .state_overwrites
        .as_ref()?
        .get(address)?
        .code
        .as_ref()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};

    use alloy::{
        primitives::{address, b256, bytes, map::AddressHashMap},
        rpc::types::state::AccountOverride,
    };
    use mockito::Request;
    use serde_json::{json, Value};

    use super::*;

    /// What the tracer returned for `balanceOf(0xb4e16d0168e52d35cacd2c6185b44281ec28c9dc)` on
    /// USDC, traced at Ethereum block 19701397 on an anvil fork.
    const USDC_BALANCE_OF: &str = include_str!("fixtures/usdc_balance_of.json");

    const USDC: Address = address!("a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48");

    fn trace(json: &str) -> Trace {
        serde_json::from_str(json).expect("a tracer result")
    }

    /// The coverage file of `recorded` for a failed run of `uniswap_v3` on Ethereum.
    fn file(recorded: &Recorded) -> Value {
        let file = CoverageFile {
            chain: "ethereum",
            protocol_system: "uniswap_v3",
            passed: false,
            recorded,
        };
        serde_json::to_value(file).expect("a coverage file serializes")
    }

    /// The recorded call runs two frames. USDC is a proxy, so the top frame runs the proxy's code
    /// (0xa0b8…): the call carries more than four bytes (JUMPI 12 falls through), its selector is
    /// none of the proxy's five functions (JUMPIs 64, 75, 86, 97 and 108 fall through), and the
    /// fallback reads the admin slot (keccak256("org.zeppelinos.proxy.admin"), 0x10d6…) at 1747
    /// and the implementation slot (keccak256("org.zeppelinos.proxy.implementation"), 0x7050…)
    /// at 1660, then DELEGATECALLs the implementation at 1680. The second frame runs the
    /// implementation's code (0x4350…) on the proxy's storage, where it reads the holder's
    /// balance at 16895 from slot keccak256(holder ‖ 9), the one KECCAK256 of the call. Every pc
    /// holds the opcode its record names in the two contracts' bytecode at that block.
    ///
    /// Tracing the call twice counts every record twice and keeps the hash once. Records are
    /// listed by code address, so the implementation's come first.
    #[test]
    fn a_call_traced_twice_counts_each_record_twice() {
        let mut recorded = Recorded::default();

        recorded.add(trace(USDC_BALANCE_OF));
        recorded.add(trace(USDC_BALANCE_OF));

        let proxy = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
        let implementation = "0x43506849d7c04f9138d1a2050bbf3a0c054402dd";
        let key = "0x70a08231";
        let edge = |code: &str, pc: u64, edge: &str| json!({ "code": code, "key": key, "pc": pc, "edge": edge, "count": 2 });
        let read = |code: &str, pc: u64, slot: &str| {
            json!({
                "code": code, "storage": proxy, "key": key, "pc": pc, "op": "SLOAD",
                "slot": slot, "count": 2
            })
        };
        assert_eq!(
            file(&recorded),
            json!({
                "chain": "ethereum",
                "protocol_system": "uniswap_v3",
                "passed": false,
                "traces": 2,
                "harness_contracts": {},
                "code": {},
                "frames": [
                    { "code": implementation, "key": key, "count": 2 },
                    { "code": proxy, "key": key, "count": 2 },
                ],
                "edges": [
                    edge(implementation, 11, "taken"),
                    edge(implementation, 25, "fallthrough"),
                    edge(implementation, 42, "taken"),
                    edge(implementation, 478, "fallthrough"),
                    edge(implementation, 489, "fallthrough"),
                    edge(implementation, 500, "fallthrough"),
                    edge(implementation, 511, "fallthrough"),
                    edge(implementation, 522, "taken"),
                    edge(implementation, 2542, "taken"),
                    edge(proxy, 12, "fallthrough"),
                    edge(proxy, 64, "fallthrough"),
                    edge(proxy, 75, "fallthrough"),
                    edge(proxy, 86, "fallthrough"),
                    edge(proxy, 97, "fallthrough"),
                    edge(proxy, 108, "fallthrough"),
                    edge(proxy, 1459, "taken"),
                    edge(proxy, 1694, "fallthrough"),
                ],
                "reads": [
                    read(
                        implementation,
                        16895,
                        "0x28c0947f463362aab09a2d7896ccc847fb7e52633a16b978fb2caf3db1a9b8f8",
                    ),
                    read(
                        proxy,
                        1660,
                        "0x7050c9e0f4ca769c69bd3a8ef740bc37934f8e2c036e5a723fd8ee048ed3f8c3",
                    ),
                    read(
                        proxy,
                        1747,
                        "0x10d6a54a4754c8869d6886b5f5d7fbfa5b4522237ea5c60d11bc4e7a1ff9390b",
                    ),
                ],
                "calls": [{
                    "code": proxy, "key": key, "pc": 1680, "op": "DELEGATECALL",
                    "target": implementation, "selector": key, "count": 2
                }],
                "hashes": [{
                    "hash": "0x28c0947f463362aab09a2d7896ccc847fb7e52633a16b978fb2caf3db1a9b8f8",
                    "input": "0x000000000000000000000000b4e16d0168e52d35cacd2c6185b44281ec28c9dc\
                              0000000000000000000000000000000000000000000000000000000000000009"
                }],
                "attributes": [],
                "indexed_contracts": [],
            })
        );
    }

    /// Two traces that share some records: a shared record's counts add up (the taken edge 3 + 1,
    /// the CALL 1 + 4, the frame 1 + 1), a record of one trace keeps its count, and the hash both
    /// computed, of no bytes, is listed once. Addresses come out in lowercase, attribute names
    /// once each.
    #[tokio::test]
    async fn traces_merge_by_record() {
        let recorder = CoverageRecorder::new();
        recorder
            .note_components(
                ["tick".to_string(), "fee".to_string(), "tick".to_string()],
                [address!("00000000000000000000000000000000000000CC")],
            )
            .await;
        let first = r#"{
            "frames": [{"code": "0x00000000000000000000000000000000000000AA", "key": "empty", "count": 1}],
            "edges": [{"code": "0x00000000000000000000000000000000000000AA", "key": "empty", "pc": 5, "edge": "taken", "count": 3}],
            "reads": [{"code": "0x00000000000000000000000000000000000000AA", "storage": "0x00000000000000000000000000000000000000BB", "key": "empty", "pc": 9, "op": "TLOAD", "slot": "0x0000000000000000000000000000000000000000000000000000000000000001", "count": 2}],
            "calls": [{"code": "0x00000000000000000000000000000000000000AA", "key": "empty", "pc": 20, "op": "CALL", "target": "0x00000000000000000000000000000000000000BB", "selector": "0xa9", "count": 1}],
            "hashes": [{"hash": "0xc5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470", "input": "0x"}]
        }"#;
        let second = r#"{
            "frames": [
                {"code": "0x00000000000000000000000000000000000000aa", "key": "empty", "count": 1},
                {"code": "0x00000000000000000000000000000000000000bb", "key": "0xa9", "count": 1}
            ],
            "edges": [
                {"code": "0x00000000000000000000000000000000000000aa", "key": "empty", "pc": 5, "edge": "fallthrough", "count": 2},
                {"code": "0x00000000000000000000000000000000000000aa", "key": "empty", "pc": 5, "edge": "taken", "count": 1}
            ],
            "reads": [],
            "calls": [
                {"code": "0x00000000000000000000000000000000000000aa", "key": "empty", "pc": 20, "op": "CALLCODE", "target": "0x00000000000000000000000000000000000000bb", "selector": "empty", "count": 1},
                {"code": "0x00000000000000000000000000000000000000aa", "key": "empty", "pc": 20, "op": "CALL", "target": "0x00000000000000000000000000000000000000bb", "selector": "0xa9", "count": 4}
            ],
            "hashes": [{"hash": "0xc5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470", "input": "0x"}]
        }"#;

        let mut recorded = recorder.recorded.lock().await;
        recorded.add(trace(first));
        recorded.add(trace(second));

        let a = "0x00000000000000000000000000000000000000aa";
        let b = "0x00000000000000000000000000000000000000bb";
        assert_eq!(
            file(&recorded),
            json!({
                "chain": "ethereum",
                "protocol_system": "uniswap_v3",
                "passed": false,
                "traces": 2,
                "harness_contracts": {},
                "code": {},
                "frames": [
                    { "code": a, "key": "empty", "count": 2 },
                    { "code": b, "key": "0xa9", "count": 1 },
                ],
                "edges": [
                    { "code": a, "key": "empty", "pc": 5, "edge": "taken", "count": 4 },
                    { "code": a, "key": "empty", "pc": 5, "edge": "fallthrough", "count": 2 },
                ],
                "reads": [{
                    "code": a, "storage": b, "key": "empty", "pc": 9, "op": "TLOAD",
                    "slot": "0x0000000000000000000000000000000000000000000000000000000000000001",
                    "count": 2
                }],
                "calls": [
                    {
                        "code": a, "key": "empty", "pc": 20, "op": "CALL", "target": b,
                        "selector": "0xa9", "count": 5
                    },
                    {
                        "code": a, "key": "empty", "pc": 20, "op": "CALLCODE", "target": b,
                        "selector": "empty", "count": 1
                    },
                ],
                "hashes": [{
                    "hash": "0xc5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470",
                    "input": "0x"
                }],
                "attributes": ["fee", "tick"],
                "indexed_contracts": ["0x00000000000000000000000000000000000000cc"],
            })
        );
    }

    fn request_json(request: &Request) -> Value {
        serde_json::from_slice(
            request
                .body()
                .expect("request has a body"),
        )
        .expect("request body is JSON")
    }

    /// The `balanceOf` call of the recording, with code planted at USDC, and the block it reads.
    fn usdc_balance_of() -> (SimulationInput, Block) {
        let input = SimulationInput {
            tx: TransactionRequest::default()
                .to(USDC)
                .input(
                    bytes!(
                        "70a08231000000000000000000000000b4e16d0168e52d35cacd2c6185b44281ec28c9dc"
                    )
                    .into(),
                ),
            state_overwrites: Some(AddressHashMap::from_iter([(
                USDC,
                AccountOverride::default().with_code(bytes!("6000")),
            )])),
            overwrite_metadata: None,
        };
        let mut block: Block = Block::default();
        block.header.hash =
            b256!("00000000000000000000000000000000000000000000000000000000000000aa");
        block.header.number = 19_701_397;
        (input, block)
    }

    /// A node that answers every `debug_traceCall` with the recording and every `eth_getCode`
    /// with `0x6001`, or with `0x6002` at block 19701398 (0x12c9e96), and the calls it received.
    async fn recording_node() -> (mockito::ServerGuard, mockito::Mock, Arc<StdMutex<Vec<Value>>>) {
        let mut server = mockito::Server::new_async().await;
        let requests = Arc::new(StdMutex::new(Vec::new()));
        let seen = requests.clone();
        let node = server
            .mock("POST", "/")
            .with_header("content-type", "application/json")
            .with_body_from_request(move |request| {
                let call = request_json(request);
                let result: Value = if call["method"] == "debug_traceCall" {
                    serde_json::from_str(USDC_BALANCE_OF).expect("the recording is JSON")
                } else if call["params"][1] == "0x12c9e96" {
                    json!("0x6002")
                } else {
                    json!("0x6001")
                };
                let response = json!({ "jsonrpc": "2.0", "id": call["id"], "result": result });
                seen.lock()
                    .expect("the lock is not poisoned")
                    .push(call);
                serde_json::to_vec(&response).expect("the response serializes")
            })
            .create_async()
            .await;
        (server, node, requests)
    }

    /// A coverage trace is the input's own `debug_traceCall` (transaction, block, state
    /// overwrites) under the tracer. The bytecode of a planted contract is the planted one, and
    /// that of any other address whose code ran is read from the node at the traced block, once
    /// for the two traces of that block.
    #[tokio::test]
    async fn a_coverage_trace_repeats_the_call_and_collects_the_code_that_ran() {
        let (server, _node, requests) = recording_node().await;
        let (input, block) = usdc_balance_of();
        let recorder = CoverageRecorder::new();

        for _batch in 0..2 {
            recorder
                .record_on(
                    &server.url(),
                    &[&input],
                    &block,
                    SimulationBase::AfterBlock,
                    BTreeMap::from([(USDC, PlantedContract::Router)]),
                )
                .await
                .expect("the node traces the call");
        }

        let requests = requests
            .lock()
            .expect("the lock is not poisoned")
            .clone();
        let methods: Vec<&Value> = requests
            .iter()
            .map(|call| &call["method"])
            .collect();
        assert_eq!(methods, ["debug_traceCall", "eth_getCode", "debug_traceCall"]);
        let traced = &requests[0]["params"];
        let traced_tx: TransactionRequest =
            serde_json::from_value(traced[0].clone()).expect("a transaction request");
        assert_eq!(traced_tx, input.tx);
        assert_eq!(traced[1], "0x12c9e95");
        assert_eq!(traced[2]["tracer"], TRACER);
        assert_eq!(
            traced[2]["stateOverrides"]["0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48"]["code"],
            "0x6000"
        );
        let code_read: (Address, String) =
            serde_json::from_value(requests[1]["params"].clone()).expect("an address and a block");
        assert_eq!(
            code_read,
            (address!("43506849d7c04f9138d1a2050bbf3a0c054402dd"), "0x12c9e95".to_string())
        );

        let file = file(&*recorder.recorded.lock().await);
        assert_eq!(file["traces"], 2);
        assert_eq!(
            file["harness_contracts"],
            json!({ "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48": "router" })
        );
        assert_eq!(
            file["code"],
            json!({
                "0x43506849d7c04f9138d1a2050bbf3a0c054402dd": "0x6001",
                "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48": "0x6000",
            })
        );
    }

    /// The implementation's code is `0x6001` at block 19701397 and `0x6002` at block 19701398, and
    /// one file cannot say which of them an edge's `pc` is an offset in.
    #[tokio::test]
    async fn an_address_with_other_code_at_another_block_fails_naming_both_blocks() {
        let (server, _node, _requests) = recording_node().await;
        let (input, block) = usdc_balance_of();
        let mut next_block = block.clone();
        next_block.header.number = 19_701_398;
        let recorder = CoverageRecorder::new();
        recorder
            .record_on(
                &server.url(),
                &[&input],
                &block,
                SimulationBase::AfterBlock,
                BTreeMap::new(),
            )
            .await
            .expect("the node traces the call");

        let error = recorder
            .record_on(
                &server.url(),
                &[&input],
                &next_block,
                SimulationBase::AfterBlock,
                BTreeMap::new(),
            )
            .await
            .expect_err("the implementation's code differs");

        assert_eq!(
            error.to_string(),
            "The code of 0x43506849d7c04f9138d1a2050bbf3a0c054402dd at block 19701398 differs \
             from its code at block 19701397. A coverage file holds one bytecode per address, so \
             one run cannot cover both blocks: record the tests of each in a run of its own, \
             with `--match-test`."
        );
    }

    /// The same code at a later block is kept as one bytecode, and code that differs from it is
    /// compared against the latest block it was seen at.
    #[test]
    fn code_seen_again_at_another_block_is_kept_once() {
        let mut recorded = Recorded::default();
        let account = Account(USDC);

        recorded
            .keep_code(account, bytes!("6001"), 5)
            .expect("the first code of the address");
        recorded
            .keep_code(account, bytes!("6001"), 8)
            .expect("the same code");
        let error = recorded
            .keep_code(account, bytes!("6002"), 9)
            .expect_err("other code");

        assert_eq!(
            file(&recorded)["code"],
            json!({ "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48": "0x6001" })
        );
        assert!(
            error.to_string().starts_with(
                "The code of 0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48 at block 9 differs \
                     from its code at block 8."
            ),
            "{error}"
        );
    }

    /// A simulation on a pending block, whose hash is zero, has no mined block to pin a fork at.
    #[tokio::test]
    async fn a_pending_block_fails_before_a_fork_is_started() {
        let (input, mut block) = usdc_balance_of();
        block.header.hash = B256::ZERO;

        let error = CoverageRecorder::new()
            .record(
                "http://localhost:1",
                &[&input],
                &block,
                SimulationBase::AfterBlock,
                BTreeMap::new(),
            )
            .await
            .expect_err("the block is pending");

        assert_eq!(
            error.to_string(),
            "Coverage is traced on a fork pinned at a mined block, and the state to simulate on \
             is that of a pending block"
        );
    }

    /// A node that refuses the tracer fails the recording with the node's error.
    #[tokio::test]
    async fn a_node_refusing_the_tracer_fails_with_its_error() {
        let mut server = mockito::Server::new_async().await;
        let _node = server
            .mock("POST", "/")
            .with_header("content-type", "application/json")
            .with_body_from_request(|request| {
                let call = request_json(request);
                let response = json!({
                    "jsonrpc": "2.0",
                    "id": call["id"],
                    "error": { "code": -32000, "message": "tracer not found" },
                });
                serde_json::to_vec(&response).expect("the response serializes")
            })
            .create_async()
            .await;
        let (input, block) = usdc_balance_of();

        let error = CoverageRecorder::new()
            .record_on(
                &server.url(),
                &[&input],
                &block,
                SimulationBase::AfterBlock,
                BTreeMap::new(),
            )
            .await
            .expect_err("the node refuses the tracer");

        assert_eq!(
            error.to_string(),
            "The node did not trace a call under the coverage tracer: server returned an error \
             response: error code -32000: tracer not found"
        );
    }
}
