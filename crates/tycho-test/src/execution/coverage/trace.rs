//! Derives what a traced call executed from two traces of it that nodes build in: the call
//! tracer's tree of calls, which has the input of every call, and the opcode logger's list of
//! steps, which has the stack before every opcode.

use std::{
    collections::{BTreeMap, HashMap},
    fmt, slice,
};

use alloy::primitives::{hex, keccak256, Address, Bytes, B256, U256};
use alloy_rpc_types_trace::geth::CallFrame;
use miette::miette;
use serde::{
    de::{SeqAccess, Visitor},
    Deserialize, Deserializer,
};

use super::{Account, Call, CallOp, Direction, Edge, Frame, Read, ReadOp};

/// The opcode logger's result for one call.
#[derive(Debug, Deserialize)]
pub(super) struct StepLog {
    #[serde(rename = "structLogs")]
    steps: Vec<Step>,
}

/// One executed opcode, with the stack as it is before the opcode runs.
#[derive(Debug, Deserialize)]
struct Step {
    pc: u64,
    op: Op,
    /// The depth of the frame that runs the opcode, 1 for the top frame.
    depth: usize,
    #[serde(default)]
    stack: StackTop,
}

/// The opcodes [`Executed`] is derived from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum Op {
    Jumpi,
    Sload,
    Tload,
    Mstore,
    /// Nodes name the opcode by either of its two names.
    #[serde(alias = "SHA3")]
    Keccak256,
    Call,
    Callcode,
    Delegatecall,
    Staticcall,
    Create,
    Create2,
    #[serde(other)]
    Other,
}

/// The two topmost words of a stack. A trace lists the whole stack at every step, up to 1024
/// words, and no opcode of [`Op`] needs more than these two.
#[derive(Clone, Copy, Debug, Default)]
struct StackTop {
    first: Option<U256>,
    second: Option<U256>,
}

impl<'de> Deserialize<'de> for StackTop {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Words;

        impl<'de> Visitor<'de> for Words {
            type Value = StackTop;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a list of stack words, the topmost last")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<StackTop, A::Error> {
                let mut top = StackTop::default();
                while let Some(word) = seq.next_element()? {
                    top = StackTop { first: Some(word), second: top.first };
                }
                Ok(top)
            }
        }

        deserializer.deserialize_seq(Words)
    }
}

impl Step {
    /// The two topmost words of the stack, the topmost first.
    fn operands(&self) -> miette::Result<(U256, U256)> {
        match self.stack {
            StackTop { first: Some(first), second: Some(second) } => Ok((first, second)),
            StackTop { .. } => Err(self.short_stack()),
        }
    }

    fn short_stack(&self) -> miette::Report {
        miette!(
            "The opcode trace has too short a stack for the {:?} at pc {}, depth {}",
            self.op,
            self.pc,
            self.depth
        )
    }
}

/// What one traced call executed, with how often each record occurred.
#[derive(Debug, Default)]
pub(super) struct Executed {
    pub(super) frames: BTreeMap<Frame, u64>,
    pub(super) edges: BTreeMap<Edge, u64>,
    pub(super) reads: BTreeMap<Read, u64>,
    pub(super) calls: BTreeMap<Call, u64>,
    /// The KECCAK256 results over two words, by result.
    pub(super) hashes: BTreeMap<B256, Bytes>,
}

/// A call frame while its steps are read.
struct OpenFrame<'a> {
    /// The address whose code runs, or `None` for initcode, which is not the runtime bytecode of
    /// any address: its opcodes leave no record.
    code: Option<Account>,
    /// The account whose storage the frame uses.
    storage: Account,
    key: String,
    /// The calls and creations of the frame that are still to come.
    children: slice::Iter<'a, CallFrame>,
    /// The words the frame stored with MSTORE, by memory offset.
    words: HashMap<U256, U256>,
}

impl<'a> OpenFrame<'a> {
    /// The frame `call` opens, running the code of its target on the storage of `storage`.
    fn runtime(call: &'a CallFrame, target: Address, storage: Account) -> Self {
        Self {
            code: Some(Account(target)),
            storage,
            key: entry_key(&call.input),
            children: call.calls.iter(),
            words: HashMap::new(),
        }
    }

    fn initcode(creation: &'a CallFrame, created: Address) -> Self {
        Self {
            code: None,
            storage: Account(created),
            key: String::new(),
            children: creation.calls.iter(),
            words: HashMap::new(),
        }
    }

    /// The two words the frame stored at `offset`, if it stored a word at `offset` and one right
    /// after it.
    fn two_words_at(&self, offset: U256) -> Option<[u8; 64]> {
        let first = self.words.get(&offset)?;
        let second = self
            .words
            .get(&offset.checked_add(U256::from(32))?)?;
        let mut words = [0; 64];
        words[..32].copy_from_slice(&first.to_be_bytes::<32>());
        words[32..].copy_from_slice(&second.to_be_bytes::<32>());
        Some(words)
    }
}

/// The entry key of a frame whose input is `input`: its first four bytes, all of a shorter input,
/// or `empty`.
fn entry_key(input: &[u8]) -> String {
    if input.is_empty() {
        "empty".to_string()
    } else {
        hex::encode_prefixed(&input[..input.len().min(4)])
    }
}

impl Executed {
    /// Reads what a call executed off its call tree and its steps.
    ///
    /// # Errors
    /// When the two traces do not describe the same execution.
    pub(super) fn from_traces(call: &CallFrame, log: &StepLog) -> miette::Result<Self> {
        let mut executed = Self::default();
        let mut open: Vec<OpenFrame> = Vec::new();
        for (index, step) in log.steps.iter().enumerate() {
            if open.is_empty() {
                let target = call
                    .to
                    .ok_or_else(|| miette!("The call trace names no target for the traced call"))?;
                executed.open(&mut open, OpenFrame::runtime(call, target, Account(target)));
            }
            // A step above the depth of the last one means the frames below it have ended.
            open.truncate(step.depth);
            let depth = open.len();
            let frame = open
                .last_mut()
                .filter(|_| depth == step.depth)
                .ok_or_else(|| {
                    miette!(
                        "The opcode trace runs pc {} at depth {}, where the call trace has no call",
                        step.pc,
                        step.depth
                    )
                })?;
            let next = log.steps.get(index + 1);
            if let Some(opened) = executed.step(frame, step, next)? {
                executed.open(&mut open, opened);
            }
        }
        Ok(executed)
    }

    fn open<'a>(&mut self, open: &mut Vec<OpenFrame<'a>>, frame: OpenFrame<'a>) {
        if let Some(code) = frame.code {
            *self
                .frames
                .entry(Frame { code, key: frame.key.clone() })
                .or_default() += 1;
        }
        open.push(frame);
    }

    /// Records one step of `frame`, and returns the frame it opens if `next` runs in one.
    fn step<'a>(
        &mut self,
        frame: &mut OpenFrame<'a>,
        step: &Step,
        next: Option<&Step>,
    ) -> miette::Result<Option<OpenFrame<'a>>> {
        match step.op {
            Op::Jumpi => {
                // The destination is on top of the stack, the condition below it.
                let (_, condition) = step.operands()?;
                let edge =
                    if condition.is_zero() { Direction::Fallthrough } else { Direction::Taken };
                if let Some(code) = frame.code {
                    let edge = Edge { code, key: frame.key.clone(), pc: step.pc, edge };
                    *self.edges.entry(edge).or_default() += 1;
                }
                Ok(None)
            }
            Op::Sload => self.read(frame, step, ReadOp::Sload),
            Op::Tload => self.read(frame, step, ReadOp::Tload),
            Op::Mstore => {
                let (offset, word) = step.operands()?;
                frame.words.insert(offset, word);
                Ok(None)
            }
            Op::Keccak256 => {
                let (offset, size) = step.operands()?;
                // The result is on top of the stack of the frame's next step. It decides whether
                // the two words are what was hashed: memory is also written by other opcodes.
                let result = next.and_then(|next| next.stack.first);
                if let (Some(words), Some(result), true) =
                    (frame.two_words_at(offset), result, size == U256::from(64))
                {
                    let hash = keccak256(words);
                    if hash == B256::from(result) {
                        self.hashes
                            .insert(hash, Bytes::copy_from_slice(&words));
                    }
                }
                Ok(None)
            }
            Op::Call => self.call(frame, step, next, CallOp::Call),
            Op::Callcode => self.call(frame, step, next, CallOp::Callcode),
            Op::Delegatecall => self.call(frame, step, next, CallOp::Delegatecall),
            Op::Staticcall => self.call(frame, step, next, CallOp::Staticcall),
            Op::Create | Op::Create2 => {
                let created = frame.children.next();
                if !opens_frame(step, next) {
                    return Ok(None);
                }
                match created {
                    Some(creation @ CallFrame { to: Some(address), typ, .. })
                        if typ.starts_with("CREATE") =>
                    {
                        Ok(Some(OpenFrame::initcode(creation, *address)))
                    }
                    _ => Err(unmatched(step)),
                }
            }
            Op::Other => Ok(None),
        }
    }

    fn read<'a>(
        &mut self,
        frame: &OpenFrame<'a>,
        step: &Step,
        op: ReadOp,
    ) -> miette::Result<Option<OpenFrame<'a>>> {
        let slot = step
            .stack
            .first
            .ok_or_else(|| step.short_stack())?;
        if let Some(code) = frame.code {
            let read = Read {
                code,
                storage: frame.storage,
                key: frame.key.clone(),
                pc: step.pc,
                op,
                slot: B256::from(slot),
            };
            *self.reads.entry(read).or_default() += 1;
        }
        Ok(None)
    }

    fn call<'a>(
        &mut self,
        frame: &mut OpenFrame<'a>,
        step: &Step,
        next: Option<&Step>,
        op: CallOp,
    ) -> miette::Result<Option<OpenFrame<'a>>> {
        // The gas is on top of the stack, the target below it.
        let (_, target) = step.operands()?;
        let target = Address::from_word(B256::from(target));
        let opens = opens_frame(step, next);
        let Some(callee) = frame.children.next() else {
            // The call tracer lists every call but one whose opcode ran out of gas, which ends
            // the frame.
            return if opens { Err(unmatched(step)) } else { Ok(None) };
        };
        if callee.to != Some(target) || callee.typ != op.name() {
            return Err(unmatched(step));
        }
        if let Some(code) = frame.code {
            let call = Call {
                code,
                key: frame.key.clone(),
                pc: step.pc,
                op,
                target: Account(target),
                selector: entry_key(&callee.input),
            };
            *self.calls.entry(call).or_default() += 1;
        }
        if !opens {
            return Ok(None);
        }
        let storage = match op {
            CallOp::Call | CallOp::Staticcall => Account(target),
            CallOp::Delegatecall | CallOp::Callcode => frame.storage,
        };
        Ok(Some(OpenFrame::runtime(callee, target, storage)))
    }
}

/// Whether the opcode of `step` opened a frame that ran code: the next step is one deeper.
fn opens_frame(step: &Step, next: Option<&Step>) -> bool {
    next.is_some_and(|next| next.depth > step.depth)
}

fn unmatched(step: &Step) -> miette::Report {
    miette!(
        "The {:?} at pc {}, depth {} of the opcode trace is not the next call of its frame in the \
         call trace",
        step.op,
        step.pc,
        step.depth
    )
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::{json, Value};

    use super::*;

    const A: &str = "0x00000000000000000000000000000000000000aa";
    const B: &str = "0x00000000000000000000000000000000000000bb";
    const C: &str = "0x00000000000000000000000000000000000000cc";

    fn step(depth: u64, pc: u64, op: &str, stack: &[&str]) -> Value {
        json!({ "pc": pc, "op": op, "gas": 100, "gasCost": 1, "depth": depth, "stack": stack })
    }

    fn call(typ: &str, to: &str, input: &str, calls: &[Value]) -> Value {
        json!({
            "type": typ, "from": A, "to": to, "gas": "0x1", "gasUsed": "0x1", "input": input,
            "calls": calls
        })
    }

    /// The two traces of one call, as a node returns them.
    fn traces(call: &Value, steps: &[Value]) -> (CallFrame, StepLog) {
        (
            CallFrame::deserialize(call).expect("a call trace"),
            serde_json::from_value(json!({ "structLogs": steps })).expect("an opcode trace"),
        )
    }

    fn account(address: &str) -> Account {
        Account(address.parse().expect("an address"))
    }

    /// A call with three bytes of input calls the identity precompile (address 4, no steps), then
    /// DELEGATECALLs B, whose code reads slot 7 of A's storage, then STATICCALLs C without input,
    /// whose code reads its own transient slot 8, and then runs a CALL that runs out of gas and
    /// has no entry in the call trace.
    #[test]
    fn calls_open_frames_on_the_storage_their_opcode_gives_them() {
        let trace = call(
            "CALL",
            A,
            "0x12ab34",
            &[
                call("CALL", "0x0000000000000000000000000000000000000004", "0x0102", &[]),
                call("DELEGATECALL", B, "0xa9059cbb00", &[]),
                call("STATICCALL", C, "0x", &[]),
            ],
        );
        let steps = [
            step(1, 10, "CALL", &["0x4", "0xffff"]),
            step(1, 20, "DELEGATECALL", &["0xbb", "0xffff"]),
            step(2, 5, "SLOAD", &["0x7"]),
            step(1, 30, "STATICCALL", &["0xcc", "0xffff"]),
            step(2, 6, "TLOAD", &["0x8"]),
            step(1, 40, "CALL", &["0xbb", "0xffff"]),
        ];

        let (call_tree, log) = traces(&trace, &steps);
        let executed = Executed::from_traces(&call_tree, &log).expect("the traces agree");

        let frame = |code: &str, key: &str| Frame { code: account(code), key: key.to_string() };
        assert_eq!(
            executed.frames,
            BTreeMap::from([
                (frame(A, "0x12ab34"), 1),
                (frame(B, "0xa9059cbb"), 1),
                (frame(C, "empty"), 1),
            ])
        );
        let read = |code: &str, storage: &str, key: &str, pc, op, slot| Read {
            code: account(code),
            storage: account(storage),
            key: key.to_string(),
            pc,
            op,
            slot: B256::with_last_byte(slot),
        };
        assert_eq!(
            executed.reads,
            BTreeMap::from([
                (read(B, A, "0xa9059cbb", 5, ReadOp::Sload, 7), 1),
                (read(C, C, "empty", 6, ReadOp::Tload, 8), 1),
            ])
        );
        let call = |pc, op, target: &str, selector: &str| Call {
            code: account(A),
            key: "0x12ab34".to_string(),
            pc,
            op,
            target: account(target),
            selector: selector.to_string(),
        };
        assert_eq!(
            executed.calls,
            BTreeMap::from([
                (call(10, CallOp::Call, "0x0000000000000000000000000000000000000004", "0x0102"), 1),
                (call(20, CallOp::Delegatecall, B, "0xa9059cbb"), 1),
                (call(30, CallOp::Staticcall, C, "empty"), 1),
            ])
        );
    }

    /// A creates a contract whose initcode branches, reads storage and calls B. The branch and the
    /// read leave no record and neither does the initcode's call, but the frame of B does. The
    /// JUMPI after the creation is A's again.
    #[test]
    fn initcode_leaves_no_record_but_the_frames_it_calls_do() {
        let trace =
            call("CALL", A, "0x", &[call("CREATE2", C, "0x6001", &[call("CALL", B, "0x", &[])])]);
        let steps = [
            step(1, 1, "CREATE2", &["0x0", "0x0"]),
            step(2, 2, "JUMPI", &["0x1", "0x9"]),
            step(2, 3, "SLOAD", &["0x7"]),
            step(2, 4, "CALL", &["0xbb", "0xffff"]),
            step(3, 5, "JUMPI", &["0x0", "0x9"]),
            step(1, 6, "JUMPI", &["0x2", "0x9"]),
        ];

        let (call_tree, log) = traces(&trace, &steps);
        let executed = Executed::from_traces(&call_tree, &log).expect("the traces agree");

        let frame = |code: &str| Frame { code: account(code), key: "empty".to_string() };
        assert_eq!(executed.frames, BTreeMap::from([(frame(A), 1), (frame(B), 1)]));
        let edge =
            |code: &str, pc, edge| Edge { code: account(code), key: "empty".to_string(), pc, edge };
        assert_eq!(
            executed.edges,
            BTreeMap::from([
                (edge(A, 6, Direction::Taken), 1),
                (edge(B, 5, Direction::Fallthrough), 1),
            ])
        );
        assert!(executed.reads.is_empty(), "{:?}", executed.reads);
        assert!(executed.calls.is_empty(), "{:?}", executed.calls);
    }

    /// `cast keccak` of the words 1 and 2 is 0xe90b…c2e0. The hash is kept when the node's result
    /// (on the next step's stack) is that one, and dropped when the memory held something else.
    #[rstest]
    #[case::the_words_were_hashed(
        "0xe90b7bceb6e7df5418fb78d8ee546e97c83a08bbccc01a0644d599ccd2a7c2e0",
        1
    )]
    #[case::other_memory_was_hashed("0x1234", 0)]
    fn a_hash_is_kept_when_the_stored_words_give_the_nodes_result(
        #[case] result: &str,
        #[case] kept: usize,
    ) {
        let steps = [
            step(1, 1, "MSTORE", &["0x1", "0x40"]),
            step(1, 2, "MSTORE", &["0x2", "0x60"]),
            step(1, 3, "SHA3", &["0x40", "0x40"]),
            step(1, 4, "POP", &[result]),
        ];

        let (call_tree, log) = traces(&call("CALL", A, "0x", &[]), &steps);
        let executed = Executed::from_traces(&call_tree, &log).expect("the traces agree");

        assert_eq!(executed.hashes.len(), kept, "{:?}", executed.hashes);
    }

    #[rstest]
    #[case::another_target(
        vec![step(1, 9, "CALL", &["0xcc", "0xffff"]), step(2, 0, "STOP", &[])],
        "The Call at pc 9, depth 1 of the opcode trace is not the next call of its frame in the \
         call trace"
    )]
    #[case::another_opcode(
        vec![step(1, 9, "STATICCALL", &["0xbb", "0xffff"]), step(2, 0, "STOP", &[])],
        "The Staticcall at pc 9, depth 1 of the opcode trace is not the next call of its frame in \
         the call trace"
    )]
    #[case::a_frame_without_a_call(
        vec![step(1, 9, "ADD", &["0x1", "0x2"]), step(2, 0, "STOP", &[])],
        "The opcode trace runs pc 0 at depth 2, where the call trace has no call"
    )]
    #[case::a_missing_stack(
        vec![json!({ "pc": 9, "op": "JUMPI", "depth": 1 })],
        "The opcode trace has too short a stack for the Jumpi at pc 9, depth 1"
    )]
    fn traces_of_different_executions_fail(#[case] steps: Vec<Value>, #[case] message: &str) {
        let trace = call("CALL", A, "0x", &[call("CALL", B, "0x", &[])]);

        let (call_tree, log) = traces(&trace, &steps);
        let error = Executed::from_traces(&call_tree, &log).expect_err("the traces disagree");

        assert_eq!(error.to_string(), message);
    }
}
