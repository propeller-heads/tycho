//! Fixtures shared by the BaiBai v2.2 state and feed tests: live Base mainnet recordings, the
//! states they describe, and a fake JSON-RPC node that serves one.

use std::{collections::HashMap, sync::Arc};

use alloy::{
    primitives::{address, aliases::U40, Address, Bytes as AlloyBytes, B256, I256, U256},
    providers::{
        bindings::IMulticall3::{
            aggregate3Call, getBlockNumberCall, getChainIdCall, getCurrentBlockTimestampCall,
            Result as Call3Result,
        },
        MULTICALL3_ADDRESS,
    },
    sol_types::{SolCall, SolValue},
};
use serde::{de, Deserialize, Deserializer};
use tycho_common::{
    models::{token::Token, Chain},
    Bytes,
};

use crate::{
    book::BookFeedConfig,
    pamm::protocols::baibai::{
        reader::{
            callerSurchargePipsCall, factoryCall, getPairStateCall, isApprovedVaultCall,
            isFactoryVaultCall, pair_storage_slot, quoteTokenCall, routedBasesCall, vaultsForCall,
            DEFAULT_PRICERCall, PairStateView, QUOTE_TOKENCall, ROUTERCall, TokenState,
            IMPLEMENTATION_SLOT, STATUS_CUSTOM_PRICER,
        },
        state::{BaibaiState, VaultPairState},
        Deployment, BASE_DEPLOYMENT, BASE_ROUTER, KINKED_CURVE_PRICER_VERSION,
    },
    snapshot_feed::http::test_support::{spawn_http_server, MockHttpServer, MockRequest},
};

/// Recorded by `testdata/record_fixture.py` on Base mainnet after the BaiBai v2.2 cutover:
/// 1. Block 64,740,000 (US market hours): both WETH (`MajorsVault`) and NVDAc (`StocksVault`, B20)
///    are live and actively quoting, with kink crossings and `quoteAt` age-cliff / tip vectors.
/// 2. Block 64,978,876 (after market hours): WETH live at `age > 0`, NVDAc paused/expired, and cNGN
///    registered with a zero quote word.
const RECORDINGS: [&str; 2] =
    [include_str!("testdata/live_64740000.json"), include_str!("testdata/live_64978876.json")];

const BASE_WETH: Address = address!("4200000000000000000000000000000000000006");
const BASE_NVDAC: Address = address!("b20000000000000000000078ee7ce2fE4908108C");
const BASE_CNGN: Address = address!("46C85152bFe9f96829aA94755D9f915F9B10EF5F");

fn de_i128<'de, D: Deserializer<'de>>(d: D) -> Result<i128, D::Error> {
    let s = String::deserialize(d)?;
    s.parse::<i128>()
        .map_err(de::Error::custom)
}

fn de_u128<'de, D: Deserializer<'de>>(d: D) -> Result<u128, D::Error> {
    let s = String::deserialize(d)?;
    s.parse::<u128>()
        .map_err(de::Error::custom)
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct Fixture {
    pub block: u64,
    pub timestamp: u64,
    pub taker: Address,
    pub entrypoint: Address,
    pub entrypoint_implementation: Address,
    pub factory: Address,
    pub default_pricer: Address,
    pub quote: Address,
    pub pairs: Vec<FixturePair>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct FixturePair {
    pub base: Address,
    pub symbol: String,
    pub vaults: Vec<FixtureVault>,
    pub cases: Vec<FixtureCase>,
    pub quote_at_cases: Vec<FixtureQuoteAtCase>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct FixtureVault {
    pub vault: Address,
    pub is_factory_vault: bool,
    pub is_approved_vault: bool,
    pub pair_status: u8,
    pub caller_surcharge_pips: u32,
    pub max_in_sell: U256,
    pub max_in_buy: U256,
    pub state: FixturePairState,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct FixturePairState {
    pub config: FixturePairConfig,
    pub base_state: FixtureTokenState,
    pub quote_state: FixtureTokenState,
    pub word: U256,
    pub net_atoms: I256,
    pub free_base_balance: U256,
    pub free_quote_balance: U256,
    pub b20_paused: bool,
    pub quote_data: AlloyBytes,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct FixturePairConfig {
    pub quote_store: Address,
    pub ref_sqrt_x96: U256,
    pub ref_epoch: u8,
    pub band_ppm: u32,
    pub offset_step_ppb: u32,
    #[serde(deserialize_with = "de_u128")]
    pub lot: u128,
    pub age_step_pips: u16,
    pub age_slope_pips_per_block: u16,
    pub protocol_fee_pips: u16,
    pub oracle: Address,
    pub oracle_kind: u8,
    pub oracle_max_age: u32,
    pub b20_registry: Address,
    pub cached_multiplier: U256,
    pub base_decimals: u8,
    pub quote_decimals: u8,
    pub listed: bool,
    pub paused: bool,
    pub min_cliff_blocks: u16,
    pub max_age_blocks: u16,
    pub priority_tip_floor_mwei: u16,
    pub priority_pips_per_mwei: u16,
    pub priority_cap_pips: u16,
    pub pending_protocol_fee_pips: u16,
    pub has_pending_protocol_fee: bool,
    pub last_ref_update_ts: u64,
    pub pricer: Address,
    pub pricer_version: u16,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct FixtureTokenState {
    #[serde(deserialize_with = "de_i128")]
    pub cum_atoms: i128,
    #[serde(deserialize_with = "de_u128")]
    pub protocol_fees_owed: u128,
    #[serde(deserialize_with = "de_u128")]
    pub bucket_avail: u128,
    #[serde(deserialize_with = "de_u128")]
    pub bucket_cap: u128,
    pub refill_rate_per_sec: u64,
    pub last_refill_ts: u64,
}

/// One recorded `Entrypoint.quoteFor` check.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct FixtureCase {
    pub sell_base: bool,
    pub amount_in: U256,
    pub amount_out: U256,
    pub fee: U256,
}

/// One recorded `PropVault.quoteAt` check across block ages and priority tips.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct FixtureQuoteAtCase {
    pub sell_base: bool,
    pub amount_in: U256,
    pub block_number: u64,
    pub tip_wei: U256,
    pub amount_out: U256,
    pub fee: U256,
}

pub(super) fn fixtures() -> Vec<Fixture> {
    RECORDINGS
        .iter()
        .map(|recording| serde_json::from_str(recording).unwrap())
        .collect()
}

/// The block 64,740,000 recording, where both WETH and NVDAc are live.
pub(super) fn fixture() -> Fixture {
    serde_json::from_str(RECORDINGS[0]).unwrap()
}

/// The block 64,978,876 recording, with WETH live, NVDAc paused/expired, and cNGN unquoted.
pub(super) fn mixed_fixture() -> Fixture {
    serde_json::from_str(RECORDINGS[1]).unwrap()
}

pub(super) fn bytes(address: Address) -> Bytes {
    Bytes::from(address.to_vec())
}

pub(super) fn weth() -> Address {
    BASE_WETH
}

pub(super) fn nvdac() -> Address {
    BASE_NVDAC
}

pub(super) fn token(address: Address) -> Token {
    let (symbol, decimals) = match address {
        a if a == BASE_WETH => ("WETH", 18),
        a if a == BASE_NVDAC => ("NVDAc", 8),
        a if a == BASE_CNGN => ("cNGN", 6),
        a if a == BASE_DEPLOYMENT.quote => ("USDC", 6),
        _ => ("TKN", 18),
    };
    Token::new(&bytes(address), symbol, decimals, 0, &[Some(10_000)], Chain::Base, 100)
}

/// The recorded deployment's Base tokens, with no TVL floor.
pub(super) fn book_config() -> BookFeedConfig {
    let tokens: HashMap<Bytes, Token> = [BASE_WETH, BASE_NVDAC, BASE_CNGN, BASE_DEPLOYMENT.quote]
        .into_iter()
        .map(|address| (bytes(address), token(address)))
        .collect();
    BookFeedConfig { chain: Chain::Base, tokens: Arc::new(tokens), min_tvl_usd: 0.0 }
}

/// Builds the live [`BaibaiState`] for `pair` at `fixture.block`, or `None` if no vault is live
/// and valid (matching the assembler's filtering of paused/expired/unquoted pairs).
pub(super) fn state(fixture: &Fixture, pair: &FixturePair) -> Option<BaibaiState> {
    state_at(fixture, pair, fixture.block)
}

/// Builds the live [`BaibaiState`] for `pair` priced at `block_number`, or `None` if no vault is
/// live and valid.
pub(super) fn state_at(
    fixture: &Fixture,
    pair: &FixturePair,
    block_number: u64,
) -> Option<BaibaiState> {
    let mut vaults = Vec::new();
    for v in &pair.vaults {
        let cfg = &v.state.config;
        if !v.is_factory_vault ||
            !v.is_approved_vault ||
            (v.pair_status & STATUS_CUSTOM_PRICER) != 0 ||
            !cfg.listed ||
            cfg.paused ||
            v.state.b20_paused ||
            v.state.word.is_zero() ||
            cfg.pricer != BASE_DEPLOYMENT.kinked_curve_pricer ||
            cfg.pricer_version != KINKED_CURVE_PRICER_VERSION
        {
            continue;
        }
        let vs = VaultPairState {
            vault: v.vault,
            pricer: cfg.pricer,
            pricer_version: cfg.pricer_version,
            has_b20: cfg.b20_registry != Address::ZERO,
            ref_sqrt_x96: cfg.ref_sqrt_x96,
            ref_epoch: cfg.ref_epoch,
            band_ppm: cfg.band_ppm,
            offset_step_ppb: cfg.offset_step_ppb,
            lot: cfg.lot,
            min_cliff_blocks: cfg.min_cliff_blocks,
            max_age_blocks: cfg.max_age_blocks,
            age_step_pips: cfg.age_step_pips,
            age_slope_pips_per_block: cfg.age_slope_pips_per_block,
            protocol_fee_pips: cfg.protocol_fee_pips,
            priority_tip_floor_mwei: cfg.priority_tip_floor_mwei,
            priority_pips_per_mwei: cfg.priority_pips_per_mwei,
            priority_cap_pips: cfg.priority_cap_pips,
            caller_surcharge_pips: v.caller_surcharge_pips,
            cum_atoms: v.state.base_state.cum_atoms,
            protocol_fees_owed: v.state.quote_state.protocol_fees_owed,
            base_bucket_avail: U256::from(v.state.base_state.bucket_avail),
            quote_bucket_avail: U256::from(v.state.quote_state.bucket_avail),
            free_base: v.state.free_base_balance,
            free_quote: v.state.free_quote_balance,
            word: v.state.word,
        };
        if vs.validated(block_number).is_ok() {
            vaults.push(vs);
        }
    }
    if vaults.is_empty() {
        return None;
    }
    BaibaiState {
        base_token: token(pair.base),
        quote_token: token(fixture.quote),
        block_number,
        vaults,
    }
    .validated()
    .ok()
}

pub(super) fn weth_state() -> BaibaiState {
    let f = fixture();
    state(&f, &f.pairs[0]).unwrap()
}

pub(super) fn nvdac_state() -> BaibaiState {
    let f = fixture();
    state(&f, &f.pairs[1]).unwrap()
}

/// A fake Base JSON-RPC node serving a v2.2 recording, with knobs for fault injection in tests.
#[derive(Clone)]
pub(super) struct FakeNode {
    pub fixture: Fixture,
    pub block: u64,
    pub timestamp: u64,
    pub chain_id: u64,
    pub taker: Address,
    pub entrypoint_implementation: Address,
    pub entrypoint_factory: Address,
    pub factory_default_pricer: Address,
    pub reverting: Vec<[u8; 4]>,
    pub reverting_vaults: Vec<(Address, [u8; 4])>,
    pub storage_fails: bool,
}

impl FakeNode {
    pub(super) fn new() -> Self {
        Self::from_fixture(fixture())
    }

    pub(super) fn from_fixture(fixture: Fixture) -> Self {
        Self {
            block: fixture.block,
            timestamp: fixture.timestamp,
            chain_id: BASE_DEPLOYMENT.chain.id(),
            taker: BASE_ROUTER,
            entrypoint_implementation: BASE_DEPLOYMENT.entrypoint_implementation,
            entrypoint_factory: BASE_DEPLOYMENT.factory,
            factory_default_pricer: BASE_DEPLOYMENT.kinked_curve_pricer,
            reverting: Vec::new(),
            reverting_vaults: Vec::new(),
            storage_fails: false,
            fixture,
        }
    }

    pub(super) async fn spawn(self) -> MockHttpServer {
        spawn_http_server(move |request| Some(("200 OK", self.answer(request)))).await
    }

    pub(super) async fn spawn_shared(shared: Arc<std::sync::RwLock<Self>>) -> MockHttpServer {
        spawn_http_server(move |request| {
            let guard = shared.read().unwrap();
            Some(("200 OK", guard.answer(request)))
        })
        .await
    }

    fn answer(&self, request: &MockRequest) -> String {
        let request: serde_json::Value = serde_json::from_str(&request.body).unwrap();
        let answer = match request.as_array() {
            Some(batch) => batch
                .iter()
                .map(|request| self.answer_one(request))
                .collect(),
            None => self.answer_one(&request),
        };
        answer.to_string()
    }

    fn answer_one(&self, request: &serde_json::Value) -> serde_json::Value {
        match request["method"].as_str() {
            Some("eth_call") => self.answer_call(request),
            Some("eth_getStorageAt") => self.answer_storage(request),
            method => panic!("the fake node does not serve {method:?}"),
        }
    }

    fn answer_storage(&self, request: &serde_json::Value) -> serde_json::Value {
        let params = &request["params"];
        assert_eq!(params[2], "latest", "a read asks for the latest block");
        if self.storage_fails {
            let error = serde_json::json!({ "code": -32000, "message": "header not found" });
            return serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "error": error });
        }
        let target: Address = serde_json::from_value(params[0].clone()).unwrap();
        let slot: U256 = serde_json::from_value(params[1].clone()).unwrap();
        let slot_b256 = B256::from(slot);
        if slot_b256 == IMPLEMENTATION_SLOT {
            let implementation = if target == BASE_DEPLOYMENT.entrypoint {
                self.entrypoint_implementation
            } else {
                Address::ZERO
            };
            return serde_json::json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "result": implementation.into_word()
            });
        }
        for pair in &self.fixture.pairs {
            if slot_b256 == pair_storage_slot(pair.base) {
                if let Some(fv) = pair
                    .vaults
                    .iter()
                    .find(|v| v.vault == target)
                {
                    let word = U256::from_be_slice(fv.state.config.quote_store.as_slice()) |
                        (U256::from(fv.state.config.ref_epoch) << 160) |
                        (U256::from(fv.pair_status) << 168);
                    return serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request["id"],
                        "result": B256::from(word)
                    });
                }
            }
        }
        panic!("the fake node does not serve storage slot {slot_b256} on {target}");
    }

    fn answer_call(&self, request: &serde_json::Value) -> serde_json::Value {
        let block = &request["params"][1];
        assert_eq!(*block, "latest", "a read asks for the latest block");
        let input = request["params"][0]["input"]
            .as_str()
            .or_else(|| request["params"][0]["data"].as_str())
            .unwrap();
        let input = alloy::primitives::hex::decode(input).unwrap();
        let calls = aggregate3Call::abi_decode(&input)
            .unwrap()
            .calls;
        let mut answers = Vec::with_capacity(calls.len());
        for call in &calls {
            let answer = self.call(call.target, &call.callData);
            if answer.is_none() && !call.allowFailure {
                let error = serde_json::json!({ "code": 3, "message": "Multicall3: call failed" });
                return serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "error": error });
            }
            answers.push(Call3Result {
                success: answer.is_some(),
                returnData: answer.unwrap_or_default().into(),
            });
        }
        let encoded = aggregate3Call::abi_encode_returns(&answers);
        let result = format!("0x{}", alloy::primitives::hex::encode(encoded));
        serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "result": result })
    }

    fn find_vault(&self, vault: Address, base: Address) -> Option<&FixtureVault> {
        self.fixture
            .pairs
            .iter()
            .find(|p| p.base == base)
            .and_then(|p| {
                p.vaults
                    .iter()
                    .find(|v| v.vault == vault)
            })
    }

    fn find_any_vault(&self, vault: Address) -> Option<&FixtureVault> {
        self.fixture
            .pairs
            .iter()
            .flat_map(|p| p.vaults.iter())
            .find(|v| v.vault == vault)
    }

    fn call(&self, target: Address, data: &[u8]) -> Option<Vec<u8>> {
        let Deployment { entrypoint, factory, quote, .. } = BASE_DEPLOYMENT;
        let Ok(selector) = <[u8; 4]>::try_from(&data[..4]) else {
            panic!("a call to {target} carries no selector");
        };
        if target != MULTICALL3_ADDRESS &&
            (self.reverting.contains(&selector) ||
                self.reverting_vaults
                    .contains(&(target, selector)))
        {
            return None;
        }
        let answer = match (target, selector) {
            (t, getBlockNumberCall::SELECTOR) if t == MULTICALL3_ADDRESS => {
                U256::from(self.block).abi_encode()
            }
            (t, getChainIdCall::SELECTOR) if t == MULTICALL3_ADDRESS => {
                U256::from(self.chain_id).abi_encode()
            }
            (t, getCurrentBlockTimestampCall::SELECTOR) if t == MULTICALL3_ADDRESS => {
                U256::from(self.timestamp).abi_encode()
            }
            (t, factoryCall::SELECTOR) if t == entrypoint => self.entrypoint_factory.abi_encode(),
            (t, quoteTokenCall::SELECTOR) if t == entrypoint => quote.abi_encode(),
            (t, routedBasesCall::SELECTOR) if t == entrypoint => {
                let bases: Vec<Address> = self
                    .fixture
                    .pairs
                    .iter()
                    .map(|p| p.base)
                    .collect();
                routedBasesCall::abi_encode_returns(&bases)
            }
            (t, vaultsForCall::SELECTOR) if t == entrypoint => {
                let base = vaultsForCall::abi_decode(data)
                    .unwrap()
                    .base;
                let vaults: Vec<Address> = self
                    .fixture
                    .pairs
                    .iter()
                    .find(|p| p.base == base)
                    .map(|p| {
                        p.vaults
                            .iter()
                            .map(|v| v.vault)
                            .collect()
                    })
                    .unwrap_or_default();
                vaultsForCall::abi_encode_returns(&vaults)
            }
            (t, ROUTERCall::SELECTOR) if t == factory => entrypoint.abi_encode(),
            (t, QUOTE_TOKENCall::SELECTOR) if t == factory => quote.abi_encode(),
            (t, DEFAULT_PRICERCall::SELECTOR) if t == factory => {
                self.factory_default_pricer.abi_encode()
            }
            (t, isFactoryVaultCall::SELECTOR) if t == factory => {
                let vault = isFactoryVaultCall::abi_decode(data)
                    .unwrap()
                    .vault;
                let ok = self
                    .find_any_vault(vault)
                    .is_some_and(|v| v.is_factory_vault);
                ok.abi_encode()
            }
            (t, isApprovedVaultCall::SELECTOR) if t == factory => {
                let vault = isApprovedVaultCall::abi_decode(data)
                    .unwrap()
                    .vault;
                let ok = self
                    .find_any_vault(vault)
                    .is_some_and(|v| v.is_approved_vault);
                ok.abi_encode()
            }
            (vault, getPairStateCall::SELECTOR) => {
                let base = getPairStateCall::abi_decode(data)
                    .unwrap()
                    .base;
                let fv = self.find_vault(vault, base)?;
                getPairStateCall::abi_encode_returns(&to_sol_pair_state(&fv.state))
            }
            (vault, callerSurchargePipsCall::SELECTOR) => {
                let call = callerSurchargePipsCall::abi_decode(data).unwrap();
                assert_eq!(call.caller, self.taker, "books are priced for the configured taker");
                let fv = self.find_vault(vault, call.base)?;
                fv.caller_surcharge_pips.abi_encode()
            }
            _ => panic!("the fake node does not answer {selector:?} on {target}"),
        };
        Some(answer)
    }
}

fn to_sol_token_state(t: &FixtureTokenState) -> TokenState {
    TokenState {
        cumAtoms: t.cum_atoms,
        protocolFeesOwed: t.protocol_fees_owed,
        bucketAvail: t.bucket_avail,
        bucketCap: t.bucket_cap,
        refillRatePerSec: t.refill_rate_per_sec,
        lastRefillTs: U40::from(t.last_refill_ts),
    }
}

fn to_sol_pair_state(s: &FixturePairState) -> PairStateView {
    let c = &s.config;
    let u = |v: U256| B256::from(v.to_be_bytes::<32>());
    let b = |v: bool| u(U256::from(u8::from(v)));
    let config: [B256; 28] = [
        c.quote_store.into_word(),
        u(c.ref_sqrt_x96),
        u(U256::from(c.ref_epoch)),
        u(U256::from(c.band_ppm)),
        u(U256::from(c.offset_step_ppb)),
        u(U256::from(c.lot)),
        u(U256::from(c.age_step_pips)),
        u(U256::from(c.age_slope_pips_per_block)),
        u(U256::from(c.protocol_fee_pips)),
        c.oracle.into_word(),
        u(U256::from(c.oracle_kind)),
        u(U256::from(c.oracle_max_age)),
        c.b20_registry.into_word(),
        u(c.cached_multiplier),
        u(U256::from(c.base_decimals)),
        u(U256::from(c.quote_decimals)),
        b(c.listed),
        b(c.paused),
        u(U256::from(c.min_cliff_blocks)),
        u(U256::from(c.max_age_blocks)),
        u(U256::from(c.priority_tip_floor_mwei)),
        u(U256::from(c.priority_pips_per_mwei)),
        u(U256::from(c.priority_cap_pips)),
        u(U256::from(c.pending_protocol_fee_pips)),
        b(c.has_pending_protocol_fee),
        u(U256::from(c.last_ref_update_ts)),
        c.pricer.into_word(),
        u(U256::from(c.pricer_version)),
    ];
    PairStateView {
        config,
        baseState: to_sol_token_state(&s.base_state),
        quoteState: to_sol_token_state(&s.quote_state),
        word: s.word,
        netAtoms: s.net_atoms,
        freeBaseBalance: s.free_base_balance,
        freeQuoteBalance: s.free_quote_balance,
        b20Paused: s.b20_paused,
        quoteData: s.quote_data.clone(),
    }
}
