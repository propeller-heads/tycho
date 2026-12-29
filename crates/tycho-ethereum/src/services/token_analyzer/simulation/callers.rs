//! Who may call the token's privileged functions: the owner, an address the token stores, or a
//! holder of a role the analysis grants. The probes call those functions from these callers.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use alloy::{
    primitives::{Address, Bytes, B256},
    rpc::types::{state::StateOverride, BlockNumberOrTag, TransactionRequest},
    sol,
    sol_types::SolCall,
};

use super::{
    code::{getOwnerCall, ownerCall, CodeSummary, FunctionSummary, StoredAddresses},
    error::AnalysisError,
    evm::{first_word, mapping_entry},
};
use crate::{
    rpc::{errors::RPCError, EthereumRpcClient},
    services::token_analyzer::common::zero_price_call,
};

sol! {
    function renounceOwnership();
    function transferOwnership(address newOwner);
}

/// They write the owner slot most transfer paths read, but never unlock, and would take the
/// owner's power away from later calls.
pub const NEVER_CALLED: [[u8; 4]; 2] =
    [renounceOwnershipCall::SELECTOR, transferOwnershipCall::SELECTOR];
/// Upper bound on privileged calls of one kind tried per token, each costing one simulation.
pub const MAX_PRIVILEGED_CALLS: usize = 24;
/// Privileged-call simulations of one token run at the same time; most tokens have fewer, so
/// they run in one round trip.
pub const PRIVILEGED_CALL_CONCURRENCY: usize = 24;

/// Returns `owner()`, else `getOwner()`. `Some(Address::ZERO)` means ownership was renounced;
/// `None` means the token exposes neither function. Fails when the node could not answer, so
/// that a transient error does not pass for a token without an owner.
pub async fn read_owner(
    rpc: &EthereumRpcClient,
    token: Address,
    block: BlockNumberOrTag,
) -> Result<Option<Address>, AnalysisError> {
    let getters =
        [("owner()", ownerCall {}.abi_encode()), ("getOwner()", getOwnerCall {}.abi_encode())];
    for (signature, calldata) in getters {
        let result = rpc
            .eth_call(zero_price_call(Address::ZERO, token, calldata), block)
            .await;
        let out = RPCError::none_if_execution_failed(result)
            .map_err(|e| AnalysisError::rpc(format!("{signature} of {token:#x}"), e))?;
        if let Some(out) = out.filter(|out| out.len() == 32) {
            return Ok(Some(Address::from_word(first_word(out.as_ref()).into())));
        }
    }
    Ok(None)
}

/// The possible callers of each privileged function, and the token storage that lets the role
/// holder pass role and allowlist checks.
#[derive(Debug, Clone, Default)]
pub struct CallerCandidates {
    /// Possible callers of each function, most likely first, never empty.
    by_function: HashMap<Bytes, Vec<Address>>,
    /// Entries of the address mappings role-gated functions read, set to 1 for the role holder.
    grants: BTreeMap<B256, B256>,
}

impl CallerCandidates {
    /// The possible callers of each function that may change state, most likely first, from
    /// evmole's view of the storage it reads:
    /// - only the owner, when it reads the field `owner()` returns;
    /// - else the stored addresses it reads, other than `excluded`: an `admin` or `operator` by any
    ///   name;
    /// - then `role_holder`, when it reads an `address => bool` or `address => uint8` mapping, as
    ///   OpenZeppelin's `AccessControl` and allowlists do. The holder's entry in each such mapping
    ///   is set to 1;
    /// - then the owner from `owner()` or `getOwner()`: evmole misses fields, so the owner stays a
    ///   candidate of every function.
    pub fn from_code(
        code: &CodeSummary,
        owner: Option<Address>,
        stored: &StoredAddresses,
        excluded: &[Address],
        role_holder: Address,
    ) -> Self {
        let owner = owner.filter(|o| !o.is_zero());
        let owner_fields = code.owner_fields();
        let mut callers = Self::default();
        for function in code
            .functions
            .iter()
            .filter(|f| f.may_change_state())
        {
            let reads: Vec<_> = code
                .storage
                .iter()
                .filter(|record| {
                    record
                        .reads
                        .contains(&function.selector)
                })
                .collect();
            let reads_owner = reads
                .iter()
                .any(|record| owner_fields.contains(&(record.slot, record.offset)));
            let mut candidates = Vec::new();
            if !reads_owner {
                for record in &reads {
                    let Some(address) = stored.get(&(record.slot, record.offset)) else { continue };
                    if !address.is_zero() && !excluded.contains(address) {
                        candidates.push(*address);
                    }
                }
                let role_mappings: Vec<B256> = reads
                    .iter()
                    .filter(|record| is_role_mapping(&record.r#type))
                    .map(|record| record.slot)
                    .collect();
                for slot in &role_mappings {
                    callers
                        .grants
                        .insert(mapping_entry(role_holder, *slot), B256::with_last_byte(1));
                }
                if !role_mappings.is_empty() {
                    candidates.push(role_holder);
                }
            }
            candidates.extend(owner);
            let mut seen = BTreeSet::new();
            candidates.retain(|candidate| seen.insert(*candidate));
            if !candidates.is_empty() {
                callers
                    .by_function
                    .insert(function.selector.clone(), candidates);
            }
        }
        callers
    }

    /// Keeps one caller for each function: the first candidate whose call with zero arguments
    /// does not revert. When every candidate reverts, the function may refuse zero arguments, so
    /// the last candidate stays. `from_code` puts the owner last. For a token without an owner, or
    /// with a renounced one, the last candidate is the role holder, or else a stored address.
    /// Fails when the node could not answer.
    pub async fn keep_first_passing_caller(
        self,
        rpc: &EthereumRpcClient,
        token: Address,
        block: BlockNumberOrTag,
        code: &CodeSummary,
    ) -> Result<Callers, AnalysisError> {
        let mut state = StateOverride::default();
        state
            .entry(token)
            .or_default()
            .state_diff = Some(
            self.grants
                .clone()
                .into_iter()
                .collect(),
        );
        let mut checks = Vec::new();
        for function in &code.functions {
            let Some(candidates) = self
                .by_function
                .get(&function.selector)
                .filter(|c| c.len() > 1)
            else {
                continue;
            };
            let n_arguments = function
                .arguments
                .as_deref()
                .map_or(0, |args| {
                    args.split(',')
                        .filter(|a| !a.is_empty())
                        .count()
                });
            let mut calldata = function.selector.to_vec();
            calldata.resize(4 + 32 * n_arguments, 0);
            for candidate in candidates {
                let tx = zero_price_call(*candidate, token, calldata.clone());
                let state = state.clone();
                let selector = function.selector.clone();
                let candidate = *candidate;
                checks.push(async move {
                    let result = rpc
                        .eth_call_with_state_overrides(tx, block, state)
                        .await;
                    let answer = RPCError::none_if_execution_failed(result).map_err(|e| {
                        AnalysisError::rpc(format!("calling {selector} as {candidate}"), e)
                    })?;
                    Ok::<_, AnalysisError>((selector, candidate, answer.is_some()))
                });
            }
        }
        let results = futures::future::try_join_all(checks).await?;
        let mut passing: HashMap<Bytes, Vec<Address>> = HashMap::new();
        for (selector, candidate, passes) in results {
            if passes {
                passing
                    .entry(selector)
                    .or_default()
                    .push(candidate);
            }
        }
        let mut by_function = HashMap::new();
        for (selector, candidates) in self.by_function {
            let passed = passing.get(&selector);
            let kept = candidates
                .iter()
                .find(|c| passed.is_some_and(|passed| passed.contains(c)))
                .or_else(|| candidates.last());
            if let Some(caller) = kept {
                by_function.insert(selector, *caller);
            }
        }
        Ok(Callers { by_function, grants: self.grants })
    }
}

fn is_role_mapping(abi_type: &str) -> bool {
    matches!(
        abi_type.replace(' ', "").as_str(),
        "mapping(address=>bool)" | "mapping(address=>uint8)"
    )
}

/// Who calls each privileged function, and the token storage those callers need.
#[derive(Debug, Clone, Default)]
pub struct Callers {
    by_function: HashMap<Bytes, Address>,
    grants: BTreeMap<B256, B256>,
}

impl Callers {
    pub fn caller_of(&self, selector: &Bytes) -> Option<Address> {
        self.by_function.get(selector).copied()
    }

    /// Entries of the address mappings role-gated functions read, set to 1 for the role holder.
    pub fn grants(&self) -> &BTreeMap<B256, B256> {
        &self.grants
    }

    /// Calls to every function that may change state, except those in `NEVER_CALLED`: one for
    /// each argument `arguments` gives the function, encoded as the words after the selector.
    /// Functions without a caller are left out.
    pub fn calls_to_each_function<A>(
        &self,
        code: &CodeSummary,
        token: Address,
        arguments: impl Fn(&FunctionSummary) -> Vec<(A, Vec<[u8; 32]>)>,
    ) -> Vec<PrivilegedCall<A>> {
        let mut calls = Vec::new();
        for function in &code.functions {
            if !function.may_change_state() ||
                NEVER_CALLED
                    .iter()
                    .any(|n| function.selector.as_ref() == n)
            {
                continue;
            }
            let Some(caller) = self.caller_of(&function.selector) else { continue };
            for (argument, words) in arguments(function) {
                let mut calldata = function.selector.to_vec();
                for word in words {
                    calldata.extend_from_slice(&word);
                }
                let tx = zero_price_call(caller, token, calldata);
                calls.push(PrivilegedCall { selector: function.selector.clone(), argument, tx });
            }
        }
        calls
    }
}

/// One call to a function of the token, from the caller `Callers` finds for it, with the
/// argument `A` it passes.
#[derive(Debug, Clone)]
pub struct PrivilegedCall<A> {
    pub selector: Bytes,
    pub argument: A,
    pub tx: TransactionRequest,
}

#[cfg(test)]
pub mod tests {
    use alloy::primitives::keccak256;

    use super::*;
    use crate::services::token_analyzer::simulation::code::StorageField;

    const OWNER: Address = Address::repeat_byte(1);
    const ROLE_HOLDER: Address = Address::repeat_byte(5);
    const GATE_SLOT: B256 = B256::repeat_byte(0x0a);
    const OTHER_SLOT: B256 = B256::repeat_byte(0x0b);
    const OWNER_SLOT: B256 = B256::repeat_byte(0x0c);

    /// The most likely caller of each function, without asking a node.
    fn most_likely(candidates: CallerCandidates) -> Callers {
        let by_function = candidates
            .by_function
            .into_iter()
            .map(|(selector, candidates)| (selector, candidates[0]))
            .collect();
        Callers { by_function, grants: candidates.grants }
    }

    /// The callers of a token that stores no other address than its `owner`.
    pub fn callers(code: &CodeSummary, owner: Option<Address>) -> Callers {
        most_likely(CallerCandidates::from_code(code, owner, &HashMap::new(), &[], ROLE_HOLDER))
    }

    fn selector(signature: &str) -> Bytes {
        Bytes::copy_from_slice(&keccak256(signature)[..4])
    }

    /// A field that only the function `reader` reads, when there is one.
    fn field(slot: B256, abi_type: &str, reader: Option<&str>) -> StorageField {
        StorageField {
            slot,
            offset: 0,
            r#type: abi_type.to_string(),
            reads: reader
                .map(selector)
                .into_iter()
                .collect(),
            writes: vec![],
        }
    }

    /// `setFee(uint256)` with its access check: reading `owner()`'s field, another `address`
    /// field, or a role mapping.
    fn guarded_setter(guard: StorageField) -> CodeSummary {
        let setter = "setFee(uint256)";
        let mut guard = guard;
        guard.reads.push(selector(setter));
        CodeSummary {
            functions: vec![FunctionSummary {
                selector: selector(setter),
                arguments: Some("uint256".to_string()),
                state_mutability: Some("nonpayable".to_string()),
            }],
            storage: vec![guard],
        }
    }

    #[test]
    fn the_owner_calls_functions_reading_the_owner_field() {
        let code = guarded_setter(field(OWNER_SLOT, "address", Some("owner()")));
        let admin = Address::repeat_byte(0x33);
        let stored = HashMap::from([((OWNER_SLOT, 0), admin)]);
        let callers =
            most_likely(CallerCandidates::from_code(&code, Some(OWNER), &stored, &[], ROLE_HOLDER));
        assert_eq!(callers.caller_of(&selector("setFee(uint256)")), Some(OWNER));
    }

    #[test]
    fn a_stored_admin_calls_functions_reading_its_field() {
        let admin = Address::repeat_byte(0x33);
        let code = guarded_setter(field(OTHER_SLOT, "address", None));
        let stored = HashMap::from([((OTHER_SLOT, 0), admin)]);
        let callers =
            most_likely(CallerCandidates::from_code(&code, Some(OWNER), &stored, &[], ROLE_HOLDER));
        assert_eq!(callers.caller_of(&selector("setFee(uint256)")), Some(admin));
        let excluded = most_likely(CallerCandidates::from_code(
            &code,
            Some(OWNER),
            &stored,
            &[admin],
            ROLE_HOLDER,
        ));
        assert_eq!(excluded.caller_of(&selector("setFee(uint256)")), Some(OWNER));
    }

    #[test]
    fn the_role_holder_calls_role_gated_functions_with_its_role_granted() {
        let members = field(GATE_SLOT, "mapping(address => uint8)", None);
        let callers = callers(&guarded_setter(members), None);
        assert_eq!(callers.caller_of(&selector("setFee(uint256)")), Some(ROLE_HOLDER));
        assert_eq!(
            callers.grants,
            BTreeMap::from([(mapping_entry(ROLE_HOLDER, GATE_SLOT), B256::with_last_byte(1))])
        );
    }

    #[test]
    fn without_an_owner_or_a_guard_nobody_calls() {
        let code = guarded_setter(field(OTHER_SLOT, "bool", None));
        assert_eq!(callers(&code, None).caller_of(&selector("setFee(uint256)")), None);
        let renounced = callers(&code, Some(Address::ZERO));
        assert_eq!(renounced.caller_of(&selector("setFee(uint256)")), None);
    }
}
