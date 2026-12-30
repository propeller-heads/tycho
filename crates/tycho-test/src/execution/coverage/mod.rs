//! Records what the traced execution checks of a run executed, by tracing each of them once more
//! under the node's call tracer and its opcode logger, and writes the result as a coverage file.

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
use alloy_rpc_types_trace::geth::{
    CallFrame, GethDebugBuiltInTracerType, GethDebugTracerType, GethDebugTracingCallOptions,
    GethDebugTracingOptions, GethDefaultTracingOptions,
};
use futures::{stream, StreamExt};
use miette::{miette, IntoDiagnostic, WrapErr};
use serde::{ser::SerializeSeq, Serialize, Serializer};
use tokio::sync::Mutex;

use crate::execution::{
    coverage::trace::{Executed, StepLog},
    encoding::PlantedContract,
    execution_simulator::{trace_call_params, SimulationBase},
    models::SimulationInput,
};

mod trace;

/// The opcode logger's result for one call is tens of megabytes when the call is a long one, so
/// only a few are fetched at once.
const MAX_CONCURRENT_TRACES: usize = 4;

/// An address that serializes as lowercase hex, the form a coverage file uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Account(Address);

impl Serialize for Account {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&format_args!("{:#x}", self.0))
    }
}

/// A call frame: the address whose bytecode ran and the entry key of the frame's input.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Frame {
    code: Account,
    key: String,
}

/// Which way a JUMPI went.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
enum Direction {
    Taken,
    Fallthrough,
}

/// One edge of the JUMPI at `pc`, executed in a frame of `code` entered with `key`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Edge {
    code: Account,
    key: String,
    #[serde(serialize_with = "alloy::serde::quantity::serialize")]
    pc: u64,
    edge: Direction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "UPPERCASE")]
enum ReadOp {
    Sload,
    Tload,
}

/// A read of `slot` of the account `storage` by the opcode at `pc`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Read {
    code: Account,
    storage: Account,
    key: String,
    #[serde(serialize_with = "alloy::serde::quantity::serialize")]
    pc: u64,
    op: ReadOp,
    slot: B256,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "UPPERCASE")]
enum CallOp {
    Call,
    Staticcall,
    Delegatecall,
    Callcode,
}

impl CallOp {
    /// The opcode's name, as the call tracer gives it.
    fn name(self) -> &'static str {
        match self {
            Self::Call => "CALL",
            Self::Staticcall => "STATICCALL",
            Self::Delegatecall => "DELEGATECALL",
            Self::Callcode => "CALLCODE",
        }
    }
}

/// A call to `target` by the opcode at `pc`; `selector` is the entry key of the frame it opens.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Call {
    code: Account,
    key: String,
    #[serde(serialize_with = "alloy::serde::quantity::serialize")]
    pc: u64,
    op: CallOp,
    target: Account,
    selector: String,
}

/// A record and how many times it was executed.
#[derive(Debug, Serialize)]
struct Counted<T> {
    #[serde(flatten)]
    record: T,
    count: u64,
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
    fn add(&mut self, executed: Executed) {
        let Executed { frames, edges, reads, calls, hashes } = executed;
        self.traces += 1;
        add_counts(&mut self.frames, frames);
        add_counts(&mut self.edges, edges);
        add_counts(&mut self.reads, reads);
        add_counts(&mut self.calls, calls);
        self.hashes.extend(hashes);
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

fn add_counts<T: Ord>(records: &mut BTreeMap<T, u64>, counts: BTreeMap<T, u64>) {
    for (record, count) in counts {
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

/// Serializes hashes and their inputs as a list of records.
fn hashes<S: Serializer>(hashes: &BTreeMap<B256, Bytes>, serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Hash<'a> {
        hash: &'a B256,
        input: &'a Bytes,
    }
    let mut list = serializer.serialize_seq(Some(hashes.len()))?;
    for (hash, input) in hashes {
        list.serialize_element(&Hash { hash, input })?;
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
/// and [`write`](Self::write) the coverage file when the run ends.
#[derive(Default)]
pub struct CoverageRecorder {
    recorded: Mutex<Recorded>,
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

    /// Traces each of `inputs` once more on the state `base` names for `block`, on the node at
    /// `rpc_url`, and adds what they executed. `planted` names the contracts the inputs' state
    /// overwrites plant code at. The bytecode of an address whose code ran is what the input's
    /// state overwrites plant there, and otherwise read from the node.
    ///
    /// # Errors
    /// When the state's block is pending, when the node refuses a trace or its two traces of a
    /// call do not agree, when it does not return an address's code, and when an address ran other
    /// code in a trace of another block.
    pub(super) async fn record(
        &self,
        rpc_url: &str,
        inputs: &[&SimulationInput],
        block: &Block,
        base: SimulationBase,
        planted: BTreeMap<Address, PlantedContract>,
    ) -> miette::Result<()> {
        let state_block = base
            .state_block_number(block)
            .ok_or_else(|| {
                miette!("Coverage is recorded on the state of a mined block, not a pending one")
            })?;
        let client: RpcClient = ClientBuilder::default().http(
            rpc_url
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
            .map(|input| {
                (
                    trace_call_params(input, block, base, call_tracer()),
                    trace_call_params(input, block, base, opcode_logger()),
                )
            })
            .collect();
        let mut traces = stream::iter(calls.into_iter().enumerate())
            .map(|(index, (call_params, step_params))| async move {
                (index, trace(client, &call_params, &step_params).await)
            })
            .buffer_unordered(MAX_CONCURRENT_TRACES);

        let mut recorded = self.recorded.lock().await;
        while let Some((index, trace)) = traces.next().await {
            let input = inputs[index];
            let trace = trace?;
            for Frame { code, key: _ } in trace.frames.keys() {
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

/// The options of the trace whose result is a tree of [`CallFrame`]s.
fn call_tracer() -> GethDebugTracingOptions {
    GethDebugTracingOptions {
        tracer: Some(GethDebugTracerType::BuiltInTracer(GethDebugBuiltInTracerType::CallTracer)),
        ..Default::default()
    }
}

/// The options of the trace whose result is a [`StepLog`]: naming no tracer selects the opcode
/// logger. Memory stays out of it, as it is by default: listed at every step, it takes the result
/// of a call of a million gas past the response size a hosted node allows.
fn opcode_logger() -> GethDebugTracingOptions {
    GethDebugTracingOptions {
        config: GethDefaultTracingOptions { disable_storage: Some(true), ..Default::default() },
        ..Default::default()
    }
}

type TraceCallParams = (TransactionRequest, BlockId, GethDebugTracingCallOptions);

/// Traces one call under the call tracer and the opcode logger, and returns what it executed.
async fn trace(
    client: &RpcClient,
    call_params: &TraceCallParams,
    step_params: &TraceCallParams,
) -> miette::Result<Executed> {
    let (call, steps): (CallFrame, StepLog) = tokio::try_join!(
        client.request("debug_traceCall", call_params),
        client.request("debug_traceCall", step_params),
    )
    .map_err(|e| miette!("The node did not trace a call for the coverage: {e}"))?;
    Executed::from_traces(&call, &steps)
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

    /// What a node returned for `balanceOf(0xb4e16d0168e52d35cacd2c6185b44281ec28c9dc)` on USDC at
    /// Ethereum block 19701397, under the call tracer and under the opcode logger.
    const USDC_BALANCE_OF_CALLS: &str = include_str!("fixtures/usdc_balance_of.calls.json");
    const USDC_BALANCE_OF_STEPS: &str = include_str!("fixtures/usdc_balance_of.steps.json");

    const USDC: Address = address!("a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48");

    fn usdc_balance_of_executed() -> Executed {
        let call = serde_json::from_str(USDC_BALANCE_OF_CALLS).expect("a call trace");
        let steps = serde_json::from_str(USDC_BALANCE_OF_STEPS).expect("an opcode trace");
        Executed::from_traces(&call, &steps).expect("the traces are of one call")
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

        recorded.add(usdc_balance_of_executed());
        recorded.add(usdc_balance_of_executed());

        let proxy = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
        let implementation = "0x43506849d7c04f9138d1a2050bbf3a0c054402dd";
        let key = "0x70a08231";
        let edge = |code: &str, pc: u64, edge: &str| json!({ "code": code, "key": key, "pc": format!("{pc:#x}"), "edge": edge, "count": 2 });
        let read = |code: &str, pc: u64, slot: &str| {
            json!({
                "code": code, "storage": proxy, "key": key, "pc": format!("{pc:#x}"), "op": "SLOAD",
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
                    "code": proxy, "key": key, "pc": "0x690", "op": "DELEGATECALL",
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
    /// the frame 1 + 1), a record of one trace keeps its count, and the hash both computed is
    /// listed once. Addresses come out in lowercase, attribute names once each.
    #[tokio::test]
    async fn traces_merge_by_record() {
        let recorder = CoverageRecorder::new();
        recorder
            .note_components(
                ["tick".to_string(), "fee".to_string(), "tick".to_string()],
                [address!("00000000000000000000000000000000000000CC")],
            )
            .await;
        let code = Account(address!("00000000000000000000000000000000000000AA"));
        let frame = |key: &str| Frame { code, key: key.to_string() };
        let edge = |edge| Edge { code, key: "empty".to_string(), pc: 5, edge };
        let hash = b256!("00000000000000000000000000000000000000000000000000000000000000ee");
        let first = Executed {
            frames: BTreeMap::from([(frame("empty"), 1)]),
            edges: BTreeMap::from([(edge(Direction::Taken), 3)]),
            hashes: BTreeMap::from([(hash, bytes!("01"))]),
            ..Default::default()
        };
        let second = Executed {
            frames: BTreeMap::from([(frame("empty"), 1), (frame("0xa9"), 1)]),
            edges: BTreeMap::from([(edge(Direction::Fallthrough), 2), (edge(Direction::Taken), 1)]),
            hashes: BTreeMap::from([(hash, bytes!("01"))]),
            ..Default::default()
        };

        let mut recorded = recorder.recorded.lock().await;
        recorded.add(first);
        recorded.add(second);

        let a = "0x00000000000000000000000000000000000000aa";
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
                    { "code": a, "key": "0xa9", "count": 1 },
                    { "code": a, "key": "empty", "count": 2 },
                ],
                "edges": [
                    { "code": a, "key": "empty", "pc": "0x5", "edge": "taken", "count": 4 },
                    { "code": a, "key": "empty", "pc": "0x5", "edge": "fallthrough", "count": 2 },
                ],
                "reads": [],
                "calls": [],
                "hashes": [{
                    "hash": "0x00000000000000000000000000000000000000000000000000000000000000ee",
                    "input": "0x01"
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

    /// A node that answers `debug_traceCall` with the recording of its tracer and `eth_getCode`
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
                    let recording = if call["params"][2]["tracer"] == "callTracer" {
                        USDC_BALANCE_OF_CALLS
                    } else {
                        USDC_BALANCE_OF_STEPS
                    };
                    serde_json::from_str(recording).expect("the recording is JSON")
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
    /// overwrites) under the call tracer and under the opcode logger. The bytecode of a planted
    /// contract is the planted one, and that of any other address whose code ran is read from the
    /// node at the traced block, once for the two traces of that block.
    #[tokio::test]
    async fn a_coverage_trace_repeats_the_call_and_collects_the_code_that_ran() {
        let (server, _node, requests) = recording_node().await;
        let (input, block) = usdc_balance_of();
        let recorder = CoverageRecorder::new();

        for _batch in 0..2 {
            recorder
                .record(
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
        let (traces, others): (Vec<&Value>, Vec<&Value>) = requests
            .iter()
            .partition(|call| call["method"] == "debug_traceCall");
        assert_eq!(traces.len(), 4);
        for traced in &traces {
            let traced = &traced["params"];
            let traced_tx: TransactionRequest =
                serde_json::from_value(traced[0].clone()).expect("a transaction request");
            assert_eq!(traced_tx, input.tx);
            assert_eq!(traced[1], "0x12c9e95");
            assert_eq!(
                traced[2]["stateOverrides"]["0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48"]["code"],
                "0x6000"
            );
        }
        let with_call_tracer = traces
            .iter()
            .filter(|call| call["params"][2]["tracer"] == "callTracer")
            .count();
        assert_eq!(with_call_tracer, 2);
        assert_eq!(others.len(), 1);
        assert_eq!(others[0]["method"], "eth_getCode");
        let code_read: (Address, String) =
            serde_json::from_value(others[0]["params"].clone()).expect("an address and a block");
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
            .record(&server.url(), &[&input], &block, SimulationBase::AfterBlock, BTreeMap::new())
            .await
            .expect("the node traces the call");

        let error = recorder
            .record(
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

    /// A simulation on a pending block, whose hash is zero, has no block number to keep the code
    /// by.
    #[tokio::test]
    async fn a_pending_block_fails() {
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
            "Coverage is recorded on the state of a mined block, not a pending one"
        );
    }

    /// A node that refuses a trace fails the recording with the node's error.
    #[tokio::test]
    async fn a_node_refusing_a_trace_fails_with_its_error() {
        let mut server = mockito::Server::new_async().await;
        let _node = server
            .mock("POST", "/")
            .with_header("content-type", "application/json")
            .with_body_from_request(|request| {
                let call = request_json(request);
                let response = json!({
                    "jsonrpc": "2.0",
                    "id": call["id"],
                    "error": { "code": -32000, "message": "debug_traceCall is disabled" },
                });
                serde_json::to_vec(&response).expect("the response serializes")
            })
            .create_async()
            .await;
        let (input, block) = usdc_balance_of();

        let error = CoverageRecorder::new()
            .record(&server.url(), &[&input], &block, SimulationBase::AfterBlock, BTreeMap::new())
            .await
            .expect_err("the node refuses the trace");

        assert_eq!(
            error.to_string(),
            "The node did not trace a call for the coverage: server returned an error response: \
             error code -32000: debug_traceCall is disabled"
        );
    }
}
