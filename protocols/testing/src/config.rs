use std::{
    collections::{hash_map::Entry, HashMap, HashSet},
    io::Read,
};

use alloy::primitives::Address;
use colored::Colorize;
use itertools::Itertools;
use miette::{miette, IntoDiagnostic, WrapErr};
use serde::Deserialize;
use similar::{ChangeTag, TextDiff};
use tycho_simulation::tycho_common::{models::protocol::ProtocolComponent, Bytes};
use tycho_test::expectations::check_declaration;
pub use tycho_test::expectations::{
    DeclaredBy, DeclaredTolerance, Direction, ExecutionTolerances, Harness, Limits,
    LimitsDeclaration, Skip, Tolerance,
};

/// Represents a ProtocolComponent with its main attributes
#[derive(Debug, Clone, Deserialize)]
pub struct ProtocolComponentExpectation {
    pub id: String,
    pub tokens: Vec<Bytes>,
    #[serde(default)]
    pub static_attributes: HashMap<String, Bytes>,
    /// State attributes the component holds at the test's `stop_block`. Unlisted ones are not
    /// checked.
    #[serde(default)]
    pub state_attributes: HashMap<String, Bytes>,
    pub creation_tx: Bytes,
}

/// Represents a ProtocolComponent with test configuration
#[derive(Debug, Clone, Deserialize)]
#[serde(from = "ExpectedComponentEntry")]
pub struct ProtocolComponentWithTestConfig {
    #[serde(flatten)]
    pub base: ProtocolComponentExpectation,
    pub skip_simulation: Skip,
    pub skip_execution: Skip,
    /// What the component's limits are, overriding the package's
    /// [`IntegrationTestsConfig::limits`].
    pub limits: Option<LimitsDeclaration>,
    /// Strict: why the package's balance lens cannot read this component's balances, such as a
    /// singleton that keeps no per-pool amount. Its `balances` is then reported skipped.
    pub skip_balance_check: Skip,
    /// Strict: how far the component's executions may differ from simulation, overriding the
    /// package's [`IntegrationTestsConfig::execution_tolerance`].
    pub execution_tolerance: Option<DeclaredTolerance>,
    /// Strict: the component's balances feed only TVL, so they are checked within a tolerance.
    /// The runner verifies that simulation ignores them.
    pub tvl_only: Option<DeclaredTolerance>,
}

/// An `expected_components` entry as written in the yaml, with every key at one level.
///
/// Deserializing through this flat shape, rather than `#[serde(flatten)]`, lets the parser see
/// every key, so a key nobody reads is reported instead of silently dropped.
#[derive(Deserialize)]
struct ExpectedComponentEntry {
    id: String,
    tokens: Vec<Bytes>,
    #[serde(default)]
    static_attributes: HashMap<String, Bytes>,
    #[serde(default)]
    state_attributes: HashMap<String, Bytes>,
    creation_tx: Bytes,
    #[serde(default)]
    skip_simulation: Skip,
    #[serde(default)]
    skip_execution: Skip,
    #[serde(default)]
    limits: Option<LimitsDeclaration>,
    #[serde(default)]
    skip_balance_check: Skip,
    #[serde(default)]
    execution_tolerance: Option<DeclaredTolerance>,
    #[serde(default)]
    tvl_only: Option<DeclaredTolerance>,
}

impl ProtocolComponentWithTestConfig {
    /// Why the component does not execute, if it does not: its `skip_simulation`, since execution
    /// needs a simulation, else its `skip_execution`.
    pub fn execution_skip_reason(&self) -> Option<&str> {
        self.skip_simulation
            .reason()
            .or_else(|| self.skip_execution.reason())
    }
}

impl From<ExpectedComponentEntry> for ProtocolComponentWithTestConfig {
    fn from(entry: ExpectedComponentEntry) -> Self {
        let ExpectedComponentEntry {
            id,
            tokens,
            static_attributes,
            state_attributes,
            creation_tx,
            skip_simulation,
            skip_execution,
            limits,
            skip_balance_check,
            execution_tolerance,
            tvl_only,
        } = entry;
        Self {
            base: ProtocolComponentExpectation {
                id,
                tokens,
                static_attributes,
                state_attributes,
                creation_tx,
            },
            skip_simulation,
            skip_execution,
            limits,
            skip_balance_check,
            execution_tolerance,
            tvl_only,
        }
    }
}

impl ProtocolComponentExpectation {
    pub fn compare(&self, other: &ProtocolComponent, colorize_output: bool) -> Option<String> {
        let mut diffs = Vec::new();

        // Compare id (case-insensitive)
        if self.id.to_lowercase() != other.id.to_string().to_lowercase() {
            let diff = Self::format_diff("id", &self.id, &other.id.to_string(), colorize_output);
            diffs.push(format!("Field 'id' mismatch for {}:\n{}", self.id, diff));
        }

        // Compare tokens (order-independent)
        let self_tokens_set: HashSet<_> = self.tokens.iter().collect();
        let other_tokens_set: HashSet<_> = other.tokens.iter().collect();
        if self_tokens_set != other_tokens_set {
            let self_tokens = format!("{:?}", self.tokens);
            let other_tokens = format!("{:?}", other.tokens);
            let diff = Self::format_diff("tokens", &self_tokens, &other_tokens, colorize_output);
            diffs.push(format!("Field 'tokens' mismatch for {}:\n{}", self.id, diff));
        }

        // Compare static_attributes
        for (key, value) in &self.static_attributes {
            let other_value = other.static_attributes.get(key);
            match other_value {
                Some(other_value) => {
                    if value != other_value {
                        let self_value = format!("{value:?}");
                        let other_value = format!("{other_value:?}");
                        let diff = Self::format_diff(
                            "static_attributes",
                            &self_value,
                            &other_value,
                            colorize_output,
                        );
                        diffs.push(format!(
                            "Field 'static_attributes' mismatch for {}:\n{}",
                            self.id, diff
                        ));
                    }
                }
                None => {
                    diffs.push(format!(
                        "Field 'static_attributes' mismatch for {}: Key '{}' not found. Available attributes: {:?}",
                        self.id, key, other.static_attributes,
                    ));
                }
            }
        }
        // Compare creation_tx
        if self.creation_tx != other.creation_tx {
            let self_tx = format!("{}", self.creation_tx.clone());
            let other_tx = format!("{}", other.creation_tx.clone());
            let diff = Self::format_diff("creation_tx", &self_tx, &other_tx, colorize_output);
            diffs.push(format!("Field 'creation_tx' mismatch for {}:\n{}", self.id, diff));
        }

        if diffs.is_empty() {
            None
        } else {
            Some(diffs.join("\n"))
        }
    }

    /// Compares the expected state attributes with `attributes`, the component's indexed ones.
    pub fn compare_state_attributes(&self, attributes: &HashMap<String, Bytes>) -> Option<String> {
        let mut diffs = Vec::new();
        for (key, expected) in self
            .state_attributes
            .iter()
            .sorted_by_key(|(key, _)| *key)
        {
            match attributes.get(key) {
                Some(actual) if actual == expected => {}
                Some(actual) => diffs.push(format!(
                    "State attribute '{key}' mismatch for {}: expected {expected}, found {actual}",
                    self.id
                )),
                None => diffs.push(format!(
                    "State attribute '{key}' mismatch for {}: expected {expected}, not found. \
                     Available attributes: {:?}",
                    self.id,
                    attributes
                        .keys()
                        .sorted()
                        .collect::<Vec<_>>()
                )),
            }
        }
        (!diffs.is_empty()).then(|| diffs.join("\n"))
    }

    fn format_diff(_field_name: &str, left: &str, right: &str, colorize: bool) -> String {
        let diff = TextDiff::from_lines(left, right);

        let mut result = String::new();
        for change in diff.iter_all_changes() {
            let formatted = match change.tag() {
                ChangeTag::Delete => {
                    if colorize {
                        format!("{}", format!("-{}", change.value().trim_end()).red())
                    } else {
                        format!("-{}", change.value().trim_end())
                    }
                }
                ChangeTag::Insert => {
                    if colorize {
                        format!("{}", format!("+{}", change.value().trim_end()).green())
                    } else {
                        format!("+{}", change.value().trim_end())
                    }
                }
                ChangeTag::Equal => {
                    format!(" {}", change.value().trim_end())
                }
            };
            result.push_str(&formatted);
            result.push('\n');
        }

        result
    }
}

/// An account the indexer writes at the test's start block, for a contract created before it.
///
/// An address alone reads the account's full storage with `debug_storageRangeAt`. The map form
/// reads only the listed `slots` with `eth_getStorageAt` (an empty list reads none), for nodes
/// that do not serve `debug_storageRangeAt`.
#[derive(Debug, Clone, Deserialize)]
#[serde(
    untagged,
    deny_unknown_fields,
    expecting = "an address, or a map with `address` and `slots`; quote hex values, e.g. \"0x5\""
)]
pub enum InitializedAccount {
    Address(String),
    Slots { address: String, slots: Vec<String> },
}

impl InitializedAccount {
    /// The account as `tycho-indexer` reads it: `<address>` or `<address>:<slot>:<slot>`.
    pub fn indexer_spec(&self) -> String {
        match self {
            Self::Address(address) => address.clone(),
            Self::Slots { address, slots } => format!("{address}:{}", slots.join(":")),
        }
    }
}

/// Configuration for an individual test
#[derive(Debug, Clone, Deserialize)]
pub struct IntegrationTest {
    pub name: String,
    pub start_block: u64,
    pub stop_block: u64,
    pub initialized_accounts: Option<Vec<InitializedAccount>>,
    pub expected_components: Vec<ProtocolComponentWithTestConfig>,
    #[serde(default)]
    pub excluded_components: Vec<String>,
}

/// Main integration test configuration
#[derive(Debug, Clone, Deserialize)]
pub struct IntegrationTestsConfig {
    #[serde(default)]
    pub harness: Harness,
    pub substreams_yaml_path: String,
    pub adapter_contract: Option<String>,
    pub adapter_build_signature: Option<String>,
    pub adapter_build_args: Option<String>,
    pub initialized_accounts: Option<Vec<InitializedAccount>>,
    /// Contracts DCI must not index in full: the `DCI_BLACKLIST_ADDRESSES` that a deployment of
    /// this package needs. The harness runs its indexer with exactly this list.
    #[serde(default)]
    pub dci_blacklist_addresses: Vec<Address>,
    /// Off by default. Strict mode rejects it: the package declares its `balance_lens`, and a
    /// component its lens cannot read sets its own `skip_balance_check`.
    #[serde(default)]
    pub skip_balance_check: Skip,
    /// Strict: the Solidity contract that reads each expected component's balances on chain, by
    /// name, from `protocols/adapter-integration/evm/src/` (`IBalanceLens`). Required unless every
    /// expected component skips the balance check.
    #[serde(default)]
    pub balance_lens: Option<String>,
    /// What the components' limits are, unless a component declares its own. Strict mode requires
    /// a package-level default, here: `full` and the cluster test check every pool of the
    /// protocol against it, those the tests do not list included.
    #[serde(default)]
    pub limits: Option<LimitsDeclaration>,
    /// How far executions may differ from simulation, in strict mode, unless a component declares
    /// its own. Without either, strict mode requires an exact match.
    #[serde(default)]
    pub execution_tolerance: Option<DeclaredTolerance>,
    pub protocol_type_names: Vec<String>,
    pub protocol_system: String,
    pub module_name: Option<String>,
    pub tests: Vec<IntegrationTest>,
}

/// The first declaration of each component's key, by lowercase id, for checking that every test
/// that lists the component declares the same.
struct FirstDeclared<'a, T> {
    first: HashMap<(String, &'static str), (&'a T, &'a str)>,
}

impl<T> Default for FirstDeclared<'_, T> {
    fn default() -> Self {
        Self { first: HashMap::new() }
    }
}

impl<'a, T: PartialEq> FirstDeclared<'a, T> {
    /// Notes what component `id` declares for `key` in `test`, and the problem when an earlier
    /// test declared something else.
    fn differs(
        &mut self,
        id: &str,
        key: &'static str,
        declared: &'a T,
        test: &'a str,
    ) -> Option<String> {
        match self
            .first
            .entry((id.to_lowercase(), key))
        {
            Entry::Vacant(entry) => {
                entry.insert((declared, test));
                None
            }
            Entry::Occupied(entry) => {
                let (first, first_test) = entry.get();
                (*first != declared).then(|| {
                    format!("{id} declares a different `{key}` in test {test} than in test {first_test}")
                })
            }
        }
    }
}

impl IntegrationTestsConfig {
    /// Parses a test configuration from yaml.
    ///
    /// Errors when the yaml does not parse, or a skip is an empty string or reads as yes or no. In
    /// strict mode it also errors, listing every problem at once, on keys the runner does not read,
    /// on skips written as `true` or `false` or that can have no effect, on a package-level
    /// `skip_balance_check` of any value, on a missing `balance_lens` unless every expected
    /// component skips the balance check, and on a test with no expected components. In legacy mode
    /// unknown keys are a warning, and the package keeps running as before. In both modes a
    /// `limits` declaration must have the fields its kind requires, and in strict mode the package
    /// needs a `limits` default. In both modes a declared tolerance
    /// (`execution_tolerance`, `tvl_only`) must declare `bps` or `wei` and a reason, and a
    /// component's must be the same in every test that lists it, as must its `limits`; in strict
    /// mode a component with `tvl_only` must not skip simulation. In both modes the file name of
    /// `substreams_yaml_path` must name a chain (see `tycho_test::expectations::package_chain`).
    pub fn from_yaml(reader: impl Read, source: &str) -> miette::Result<Self> {
        let mut unknown_keys = Vec::new();
        let config: Self =
            serde_ignored::deserialize(serde_yaml::Deserializer::from_reader(reader), |path| {
                unknown_keys.push(path.to_string())
            })
            .into_diagnostic()
            .wrap_err_with(|| format!("Failed to load test configuration {source}"))?;

        match config.harness {
            Harness::Strict => {
                let mut problems = config.skip_problems();
                problems.extend(config.balance_skip_problem());
                problems.extend(config.balance_lens_problem());
                problems.extend(config.empty_tests_problem());
                if !unknown_keys.is_empty() {
                    problems.push(format!(
                        "keys the runner does not read: {}. Fix the spelling or remove them",
                        unknown_keys.join(", ")
                    ));
                }
                if !problems.is_empty() {
                    return Err(miette!(
                        "{source} declares `harness: strict`, but has {}.",
                        problems.join("; ")
                    ));
                }
            }
            Harness::Legacy => {
                unknown_keys.extend(config.strict_only_keys());
                if !unknown_keys.is_empty() {
                    tracing::warn!(
                        "{source} has keys the runner does not read: {}",
                        unknown_keys.join(", ")
                    );
                }
            }
        }
        // `tycho_test::expectations::load_packages` picks each package's chain with
        // `package_chain`, so a name it cannot read is caught where the package is tested.
        tycho_test::expectations::package_chain(&config.substreams_yaml_path)
            .map_err(|e| miette!("{source}: {e}"))?;
        config.check_limits(source)?;
        config.check_tolerances(source)?;
        Ok(config)
    }

    /// The tolerances executions are checked with: in strict mode, a component's declaration,
    /// else the package's, else exact; in legacy mode, [`Tolerance::LEGACY`] whatever is declared.
    pub fn tolerances(&self) -> ExecutionTolerances {
        ExecutionTolerances::new(
            self.harness,
            self.execution_tolerance.as_ref(),
            self.tests
                .iter()
                .flat_map(|test| &test.expected_components)
                .filter_map(|component| {
                    component
                        .execution_tolerance
                        .as_ref()
                        .map(|declared| (component.base.id.as_str(), declared))
                }),
        )
    }

    /// Every declared tolerance declares `bps` or `wei` and a reason, in both modes. A component's
    /// `execution_tolerance` and `tvl_only` describe its simulation whatever the block, so each is
    /// the same in every test that lists the component. In strict mode a component with
    /// `tvl_only` must also be simulated, since the runner verifies the declaration by quoting.
    fn check_tolerances(&self, source: &str) -> miette::Result<()> {
        let mut invalid = Vec::new();
        if let Some(declared) = &self.execution_tolerance {
            let problems = declared.problems();
            if !problems.is_empty() {
                invalid.push(format!("`execution_tolerance`: {}", problems.join("; ")));
            }
        }
        let mut first_declared = FirstDeclared::default();
        for test in &self.tests {
            for component in &test.expected_components {
                let id = &component.base.id;
                for (key, declared) in [
                    ("execution_tolerance", &component.execution_tolerance),
                    ("tvl_only", &component.tvl_only),
                ] {
                    invalid.extend(first_declared.differs(id, key, declared, &test.name));
                    let Some(declared) = declared else {
                        continue;
                    };
                    let mut problems = declared.problems();
                    if let ("tvl_only", Harness::Strict, Some(reason)) =
                        (key, self.harness, component.skip_simulation.reason())
                    {
                        problems.push(format!(
                            "the runner verifies `tvl_only` by quoting the component, but it sets \
                             `skip_simulation` ({reason})"
                        ));
                    }
                    if !problems.is_empty() {
                        invalid.push(format!(
                            "{id}'s `{key}` in test {}: {}",
                            test.name,
                            problems.join("; ")
                        ));
                    }
                }
            }
        }
        if invalid.is_empty() {
            return Ok(());
        }
        Err(miette!("{source} has invalid tolerances: {}", invalid.join(". ")))
    }

    /// The limit declared for `direction` of `component`, from the most specific declaration:
    /// the component's for that direction, the component's default, the package's for that
    /// direction, then the package's default. The runner reads [`Self::declaration_for`]; the
    /// tests compare this with `PackageExpectations::limits_for`.
    #[cfg(test)]
    pub fn limits_for<'a>(
        &'a self,
        component: &'a ProtocolComponentWithTestConfig,
        direction: &Direction,
    ) -> Option<&'a Limits> {
        tycho_test::expectations::limits_for(
            component.limits.as_ref(),
            self.limits.as_ref(),
            direction,
        )
    }

    /// The limit declared for `direction` of `component`, with which declaration it comes from:
    /// the component's for that direction, the component's default, the package's for that
    /// direction, then the package's default.
    pub fn declaration_for<'a>(
        &'a self,
        component: &'a ProtocolComponentWithTestConfig,
        direction: &Direction,
    ) -> Option<(&'a Limits, DeclaredBy)> {
        tycho_test::expectations::declaration_for(
            component.limits.as_ref(),
            self.limits.as_ref(),
            direction,
        )
    }

    /// Every check on the `limits` declarations, in both modes:
    ///
    /// - each has the fields its kind requires;
    /// - a component declares the same `limits` in every test that lists it, since a pool's limits
    ///   do not depend on the block, and `full` and the cluster test read one declaration per pool;
    /// - a component's direction is one of its token pairs, and a package's direction is one of
    ///   some expected component's;
    /// - in strict mode, the package declares a default (`limits: {kind: ...}`, or a `default` in
    ///   its map), so every direction of every pool has a declaration: `full` and the cluster test
    ///   check pools the tests do not list, against the package's declarations.
    fn check_limits(&self, source: &str) -> miette::Result<()> {
        let mut problems = Vec::new();
        let mut all_directions = HashSet::new();
        let mut first_declared = FirstDeclared::default();

        for test in &self.tests {
            for component in &test.expected_components {
                let location = format!("test `{}`, component {}", test.name, component.base.id);
                problems.extend(first_declared.differs(
                    &component.base.id,
                    "limits",
                    &component.limits,
                    &test.name,
                ));
                let directions = component_directions(component);
                if let Some(declaration) = &component.limits {
                    check_declaration(declaration, &location, &mut problems);
                    for direction in declaration.directions().sorted() {
                        if !directions.contains(direction) {
                            problems.push(format!(
                                "{location}: {direction} is not one of its directions"
                            ));
                        }
                    }
                }
                all_directions.extend(directions);
            }
        }
        if let Some(declaration) = &self.limits {
            check_declaration(declaration, "package", &mut problems);
            for direction in declaration.directions().sorted() {
                if !all_directions.contains(direction) {
                    problems.push(format!(
                        "package: {direction} is not a direction of any expected component"
                    ));
                }
            }
        }

        if !problems.is_empty() {
            return Err(miette!(
                "{source} has invalid `limits` declarations: {}",
                problems.join("; ")
            ));
        }
        let package_default = self
            .limits
            .as_ref()
            .is_some_and(|declaration| declaration.default_limits().is_some());
        if self.harness == Harness::Strict && !package_default {
            return Err(miette!(
                "{source} declares `harness: strict`, which needs a package-level `limits` \
                 default: `full` and the cluster test check every pool of the protocol, those the \
                 tests do not list included, against the package's declarations. Declare \
                 `limits: {{kind: hard | soft | under_cap, ...}}` for the package, or a `default` \
                 in its `limits` map; a component's own `limits` overrides it"
            ));
        }
        Ok(())
    }

    /// Strict mode's problems with the skips, one entry per kind of problem: a skip is written
    /// as its reason, so `true` (no reason) and `false` (the default) are errors, and so is a
    /// `skip_execution` next to a `skip_simulation`, since execution never runs without
    /// simulation and the reason would be read nowhere.
    fn skip_problems(&self) -> Vec<String> {
        let mut unexplained = Vec::new();
        let mut redundant = Vec::new();
        let mut unread = Vec::new();
        let mut note = |flag: &str, location: &str, skip: &Skip| match skip {
            Skip::Bool(true) => unexplained.push(format!("{flag} ({location})")),
            Skip::Bool(false) => redundant.push(format!("{flag} ({location})")),
            Skip::No | Skip::Reason(_) => {}
        };
        // The package's `skip_balance_check` is rejected whatever its value, by
        // `balance_skip_problem`.
        for test in &self.tests {
            for component in &test.expected_components {
                let location = format!("test `{}`, component {}", test.name, component.base.id);
                note("skip_simulation", &location, &component.skip_simulation);
                note("skip_execution", &location, &component.skip_execution);
                note("skip_balance_check", &location, &component.skip_balance_check);
                if component.skip_simulation.is_skipped() && component.skip_execution.is_skipped() {
                    unread.push(location);
                }
            }
        }

        let mut problems = Vec::new();
        if !unexplained.is_empty() {
            problems.push(format!(
                "skips written as `true`, which gives no reason: {}. Write the reason instead, \
                 as `<flag>: \"...\"`",
                unexplained.join(", ")
            ));
        }
        if !redundant.is_empty() {
            problems.push(format!(
                "skips written as `false`, which is the default: {}. Remove them",
                redundant.join(", ")
            ));
        }
        if !unread.is_empty() {
            problems.push(format!(
                "`skip_execution` next to `skip_simulation`, where execution never runs: {}. \
                 Remove the `skip_execution`",
                unread.join(", ")
            ));
        }
        problems
    }

    /// Strict mode's problem with the package-level `skip_balance_check`, whatever its value:
    /// strict mode checks every expected component's balances with the package's lens.
    /// The strict-mode keys the yaml writes that legacy mode does not read: `balance_lens` and a
    /// component's `skip_balance_check`, as `serde_ignored` names a key it does not know, so legacy
    /// mode warns about them as it did before strict mode read them.
    fn strict_only_keys(&self) -> Vec<String> {
        let lens = self
            .balance_lens
            .is_some()
            .then(|| "balance_lens".to_string());
        let component_skips = self
            .tests
            .iter()
            .enumerate()
            .flat_map(|(test, config)| {
                config
                    .expected_components
                    .iter()
                    .enumerate()
                    .filter(|(_, component)| component.skip_balance_check != Skip::No)
                    .map(move |(component, _)| {
                        format!("tests.{test}.expected_components.{component}.skip_balance_check")
                    })
            });
        lens.into_iter()
            .chain(component_skips)
            .collect()
    }

    fn balance_skip_problem(&self) -> Option<String> {
        if self.skip_balance_check == Skip::No {
            return None;
        }
        Some(
            "`skip_balance_check` on the package, which strict mode does not accept, since it \
             checks every expected component's balances. Remove it, name the contract that reads \
             them with `balance_lens` (README, \"Balances\"), and give a component the lens \
             cannot read its own `skip_balance_check` with the reason"
                .to_string(),
        )
    }

    /// Strict mode's problem with a missing `balance_lens`, when some expected component does not
    /// skip the balance check.
    fn balance_lens_problem(&self) -> Option<String> {
        if self.balance_lens.is_some() {
            return None;
        }
        let checked: Vec<&str> = self
            .tests
            .iter()
            .flat_map(|test| &test.expected_components)
            .filter(|component| {
                !component
                    .skip_balance_check
                    .is_skipped()
            })
            .map(|component| component.base.id.as_str())
            .unique()
            .collect();
        (!checked.is_empty()).then(|| {
            format!(
                "no `balance_lens` to read the balances of {}: name the contract that reads them \
                 (README, \"Balances\"), such as `ComponentIdBalances` for a component that holds \
                 its own tokens",
                checked.join(", ")
            )
        })
    }

    /// Strict mode's problem with tests that list no expected component: strict mode checks each
    /// expected component, so such a test would check nothing.
    fn empty_tests_problem(&self) -> Option<String> {
        let empty: Vec<String> = self
            .tests
            .iter()
            .filter(|test| test.expected_components.is_empty())
            .map(|test| format!("`{}`", test.name))
            .collect();
        (!empty.is_empty()).then(|| {
            format!(
                "tests that list no expected components: {}. Strict mode checks each expected \
                 component, so list the ones the test is about",
                empty.join(", ")
            )
        })
    }
}

/// Every swap direction between the component's expected tokens.
pub fn component_directions(component: &ProtocolComponentWithTestConfig) -> Vec<Direction> {
    let tokens = &component.base.tokens;
    let mut directions = Vec::new();
    for token_in in tokens {
        for token_out in tokens {
            if token_in != token_out {
                directions
                    .push(Direction { token_in: token_in.clone(), token_out: token_out.clone() });
            }
        }
    }
    directions
}

#[cfg(test)]
mod tests {
    use tycho_simulation::evm::protocol::checkable::LimitKind;

    use super::*;

    /// A minimal package config, with `extra` inserted as top-level keys and `component_extra` as
    /// keys of the one expected component.
    fn yaml(extra: &str, component_extra: &str) -> String {
        format!(
            r#"{extra}
substreams_yaml_path: ./substreams.yaml
protocol_type_names: ["foo_pool"]
protocol_system: vm:foo
tests:
  - name: test_foo
    start_block: 100
    stop_block: 200
    expected_components:
      - id: "0xAbC"
        tokens: ["0x01", "0x02"]
        creation_tx: "0x03"
{component_extra}
"#
        )
    }

    /// Strict mode with a balance lens, for tests about something else.
    const STRICT: &str = "harness: strict\nbalance_lens: ComponentIdBalances";

    /// Strict mode with every direction's limit declared, for tests about something else.
    const STRICT_WITH_LIMITS: &str =
        "harness: strict\nlimits: {kind: hard}\nbalance_lens: ComponentIdBalances";

    fn parse(yaml: &str) -> miette::Result<IntegrationTestsConfig> {
        IntegrationTestsConfig::from_yaml(yaml.as_bytes(), "test.yaml")
    }

    const ACCOUNT_A: &str = "0xd2002373543ce3527023c75e7518c274a51ce712";
    const ACCOUNT_B: &str = "0x5ef72230578b3e399e6c6f4f6360edf95e83bbfd";
    const ACCOUNT_C: &str = "0xa5961898870943c68037f6848d2d866ed2016bcb";

    #[test]
    fn initialized_accounts_take_an_address_or_listed_slots() {
        let accounts = format!(
            r#"initialized_accounts:
  - "{ACCOUNT_A}"
  - address: "{ACCOUNT_B}"
    slots: []
  - address: "{ACCOUNT_C}"
    slots: ["0x5", "0x6"]"#
        );
        for mode in ["", STRICT_WITH_LIMITS] {
            let config = parse(&yaml(&format!("{mode}\n{accounts}"), "")).unwrap();
            let specs: Vec<String> = config
                .initialized_accounts
                .iter()
                .flatten()
                .map(InitializedAccount::indexer_spec)
                .collect();
            assert_eq!(
                specs,
                [ACCOUNT_A.to_string(), format!("{ACCOUNT_B}:"), format!("{ACCOUNT_C}:0x5:0x6")],
                "mode: {mode:?}"
            );
        }
    }

    #[test]
    fn dci_blacklist_addresses_default_to_none() {
        let config = parse(&yaml("", "")).unwrap();
        assert!(config
            .dci_blacklist_addresses
            .is_empty());
    }

    #[test]
    fn dci_blacklist_addresses_parse_the_listed_addresses() {
        let config =
            parse(&yaml(&format!("dci_blacklist_addresses: [\"{ACCOUNT_A}\"]"), "")).unwrap();
        assert_eq!(config.dci_blacklist_addresses, [ACCOUNT_A.parse::<Address>().unwrap()]);
    }

    #[test]
    fn dci_blacklist_addresses_reject_a_malformed_address() {
        let malformed = format!("dci_blacklist_addresses: [\"{}\"]", &ACCOUNT_A[..40]);
        assert!(parse(&yaml(&malformed, "")).is_err());
    }

    #[test]
    fn initialized_accounts_reject_an_unknown_key_or_unquoted_hex() {
        let entries = [
            format!(r#"{{ address: "{ACCOUNT_A}", slots: [], note: x }}"#),
            format!(r#"{{ address: "{ACCOUNT_A}", slots: [0x5] }}"#),
            format!(r#"{{ address: "{ACCOUNT_A}", slot: ["0x5"] }}"#),
        ];
        for entry in entries {
            for mode in ["", STRICT_WITH_LIMITS] {
                let yaml = yaml(&format!("{mode}\ninitialized_accounts:\n  - {entry}"), "");
                let err = format!("{:?}", parse(&yaml).unwrap_err());
                assert!(err.contains("quote hex values"), "{entry} (mode {mode:?}): {err}");
            }
        }
    }

    #[test]
    fn a_config_without_harness_is_legacy_with_defaults() {
        let config = parse(&yaml("", "")).unwrap();
        assert_eq!(config.harness, Harness::Legacy);
        assert_eq!(config.protocol_system, "vm:foo");
        let component = &config.tests[0].expected_components[0];
        assert_eq!(component.base.id, "0xAbC");
        assert_eq!(component.base.tokens.len(), 2);
        assert!(component
            .base
            .static_attributes
            .is_empty());
        assert_eq!(component.skip_simulation, Skip::No);
        assert_eq!(component.skip_execution, Skip::No);
        assert!(config.tests[0]
            .excluded_components
            .is_empty());
    }

    /// `PackageExpectations` agrees with the test configuration on fixtures that declare limits
    /// on the package and a component, a tolerance and `tvl_only`.
    #[test]
    fn the_shared_reader_agrees_with_the_configuration_on_declared_fixtures() {
        let fixtures = [
            yaml(STRICT_WITH_LIMITS, ""),
            yaml(
                "harness: strict\nbalance_lens: ComponentIdBalances\nlimits: {kind: soft, reason: \"r\"}\nexecution_tolerance: {bps: \
                 3, reason: \"r\"}",
                "        limits: {\"0x01->0x02\": {kind: hard}}\n        tvl_only: {bps: 5, \
                 reason: \"r\"}\n        execution_tolerance: {wei: 2, reason: \"r\"}",
            ),
        ];
        for fixture in fixtures {
            let config = parse(&fixture).unwrap();
            let package = tycho_test::expectations::PackageExpectations::from_yaml(
                fixture.as_bytes(),
                "test.yaml",
            )
            .unwrap();
            assert_eq!(package.tolerances(), config.tolerances(), "{fixture}");
            let component = &config.tests[0].expected_components[0];
            for direction in component_directions(component) {
                assert_eq!(
                    package.limits_for(&component.base.id, &direction),
                    config.limits_for(component, &direction),
                    "{fixture}: {direction}"
                );
            }
            assert_eq!(
                package
                    .component(&component.base.id)
                    .and_then(|declared| declared.tvl_only.as_ref()),
                component.tvl_only.as_ref(),
                "{fixture}"
            );
        }
    }

    #[test]
    fn a_manifest_that_names_no_chain_is_an_error() {
        let config = yaml("", "").replace("./substreams.yaml", "./mainnet-foo.yaml");
        let err = parse(&config).unwrap_err().to_string();
        assert!(err.contains("cannot tell the chain of `./mainnet-foo.yaml`"), "{err}");
    }

    #[test]
    fn component_keys_reach_the_component() {
        let config = parse(&yaml(
            STRICT_WITH_LIMITS,
            "        static_attributes: {fee: \"0x0bb8\"}\n        skip_execution: \"r\"\n        limits: {kind: hard}",
        ))
        .unwrap();
        assert_eq!(config.harness, Harness::Strict);
        let component = &config.tests[0].expected_components[0];
        assert_eq!(component.base.static_attributes["fee"], Bytes::from("0x0bb8"));
        assert!(!component.skip_simulation.is_skipped());
        assert!(component.skip_execution.is_skipped());
        let limits = component.limits.as_ref().unwrap();
        assert_eq!(limits.default_limits(), Some(&hard()));
        assert_eq!(limits.directions().count(), 0);
    }

    #[test]
    fn strict_mode_rejects_unknown_keys_and_names_each() {
        let err = parse(&yaml(
            "harness: strict\nbalance_lens: ComponentIdBalances\nskip_balance_checks: true",
            "        skip_simulaton: true",
        ))
        .unwrap_err()
        .to_string();
        assert!(err.contains("test.yaml"), "{err}");
        assert!(err.contains("skip_balance_checks"), "{err}");
        assert!(err.contains("skip_simulaton"), "{err}");
    }

    #[test]
    fn strict_mode_rejects_unknown_keys_in_a_test() {
        let config = yaml(STRICT, "")
            .replace("    stop_block: 200\n", "    stop_block: 200\n    expected_state: {}\n");
        let err = parse(&config).unwrap_err().to_string();
        assert!(err.contains("expected_state"), "{err}");
    }

    #[test]
    fn legacy_mode_accepts_unknown_keys() {
        let config =
            parse(&yaml("skip_balance_checks: true", "        skip_simulaton: true")).unwrap();
        assert_eq!(config.harness, Harness::Legacy);
        assert_eq!(config.tests[0].expected_components[0].skip_simulation, Skip::No);
    }

    #[test]
    fn an_unknown_harness_is_an_error() {
        let err = parse(&yaml("harness: strikt", "")).unwrap_err();
        assert!(format!("{err:?}").contains("strikt"), "{err:?}");
    }

    #[test]
    fn a_missing_required_key_names_the_source() {
        let config = yaml("", "").replace("protocol_system: vm:foo\n", "");
        let err = parse(&config).unwrap_err();
        let message = format!("{err:?}");
        assert!(message.contains("test.yaml"), "{message}");
        assert!(message.contains("protocol_system"), "{message}");
    }

    #[test]
    fn a_skip_is_its_reason() {
        for harness in ["", STRICT_WITH_LIMITS] {
            let config =
                parse(&yaml(harness, "        skip_execution: \"no fork state\"")).unwrap();
            let skip = &config.tests[0].expected_components[0].skip_execution;
            assert_eq!(skip, &Skip::Reason("no fork state".to_string()));
            assert!(skip.is_skipped());
            assert_eq!(skip.reason(), Some("no fork state"));
        }
    }

    #[test]
    fn legacy_mode_accepts_true_and_false() {
        let config = parse(&yaml(
            "skip_balance_check: false",
            "        skip_simulation: true\n        skip_execution: false",
        ))
        .unwrap();
        let component = &config.tests[0].expected_components[0];
        assert!(component.skip_simulation.is_skipped());
        assert_eq!(component.skip_simulation.reason(), Some("no reason given"));
        assert!(!component.skip_execution.is_skipped());
        assert_eq!(component.skip_execution.reason(), None);
        assert_eq!(config.skip_balance_check.reason(), None);
    }

    #[test]
    fn strict_mode_rejects_true_and_names_each_flag_and_component() {
        let err = parse(&yaml(STRICT, "        skip_simulation: true"))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(
                "skips written as `true`, which gives no reason: skip_simulation (test \
                 `test_foo`, component 0xAbC)"
            ),
            "{err}"
        );
    }

    #[test]
    fn strict_mode_gives_a_balance_skip_one_error_whatever_its_value() {
        for value in ["true", "false", "\"held by the vault\""] {
            let err = parse(&yaml(&format!("harness: strict\nbalance_lens: ComponentIdBalances\nskip_balance_check: {value}"), ""))
                .unwrap_err()
                .to_string();
            assert!(
                err.contains(
                    "`skip_balance_check` on the package, which strict mode does not accept"
                ),
                "{err}"
            );
            assert!(!err.contains("skips written as"), "{value}: {err}");
            assert!(err.contains("its own `skip_balance_check` with the reason"), "{value}: {err}");
        }
    }

    #[test]
    fn strict_mode_rejects_a_test_without_expected_components() {
        let config = yaml(STRICT_WITH_LIMITS, "").replace(
            "    expected_components:\n      - id: \"0xAbC\"\n        tokens: [\"0x01\", \"0x02\"]\n        \
             creation_tx: \"0x03\"\n",
            "    expected_components: []\n",
        );
        assert!(config.contains("expected_components: []"), "{config}");
        let err = parse(&config).unwrap_err().to_string();
        assert!(err.contains("tests that list no expected components: `test_foo`"), "{err}");
    }

    #[test]
    fn legacy_mode_accepts_a_balance_skip_and_no_key_runs_the_check() {
        assert!(parse(&yaml("skip_balance_check: \"held by the vault\"", ""))
            .unwrap()
            .skip_balance_check
            .is_skipped());
        // Without the key, the check runs, so a strict package need not write `false`.
        assert!(!parse(&yaml(STRICT_WITH_LIMITS, ""))
            .unwrap()
            .skip_balance_check
            .is_skipped());
    }

    #[test]
    fn strict_mode_needs_a_balance_lens_unless_every_component_skips_the_check() {
        let strict = "harness: strict\nlimits: {kind: hard}";
        let err = parse(&yaml(strict, ""))
            .unwrap_err()
            .to_string();
        assert!(err.contains("no `balance_lens` to read the balances of 0xAbC"), "{err}");
        assert_eq!(
            parse(&yaml(&format!("{strict}\nbalance_lens: ComponentIdBalances"), ""))
                .unwrap()
                .balance_lens
                .as_deref(),
            Some("ComponentIdBalances")
        );
        let skipped = parse(&yaml(strict, "        skip_balance_check: \"a singleton\"")).unwrap();
        assert_eq!(
            skipped.tests[0].expected_components[0]
                .skip_balance_check
                .reason(),
            Some("a singleton")
        );
        // Legacy mode needs no lens.
        assert!(parse(&yaml("", "")).is_ok());
    }

    #[test]
    fn strict_mode_needs_a_reason_for_a_component_balance_skip() {
        let err = parse(&yaml(STRICT_WITH_LIMITS, "        skip_balance_check: true"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("skip_balance_check (test `test_foo`, component 0xAbC)"), "{err}");
    }

    #[test]
    fn strict_mode_rejects_false_and_names_each_flag_and_component() {
        let err = parse(&yaml(STRICT, "        skip_execution: false"))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(
                "skips written as `false`, which is the default: skip_execution (test \
                 `test_foo`, component 0xAbC). Remove them"
            ),
            "{err}"
        );
    }

    #[test]
    fn strict_mode_rejects_a_skip_execution_next_to_a_skip_simulation() {
        let both = "        skip_simulation: \"no adapter\"\n        skip_execution: \"no fork\"";
        let err = parse(&yaml(STRICT, both))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(
                "`skip_execution` next to `skip_simulation`, where execution never runs: test \
                 `test_foo`, component 0xAbC"
            ),
            "{err}"
        );
        assert!(parse(&yaml("", both)).is_ok());
    }

    #[test]
    fn legacy_mode_names_the_strict_only_keys_it_ignores_as_it_names_unknown_keys() {
        let config = parse(&yaml(
            "balance_lens: ComponentIdBalances",
            "        skip_balance_check: \"held by the vault\"",
        ))
        .unwrap();
        assert_eq!(
            config.strict_only_keys(),
            ["balance_lens", "tests.0.expected_components.0.skip_balance_check"]
        );
        // The same path serde_ignored gives a key it does not know at that place.
        let mut unknown = Vec::new();
        let _: IntegrationTestsConfig = serde_ignored::deserialize(
            serde_yaml::Deserializer::from_str(&yaml("", "        skip_balance_checkx: x")),
            |path| unknown.push(path.to_string()),
        )
        .unwrap();
        assert_eq!(unknown, ["tests.0.expected_components.0.skip_balance_checkx"]);
        // Nothing written, nothing named.
        assert!(parse(&yaml("", ""))
            .unwrap()
            .strict_only_keys()
            .is_empty());
    }

    #[test]
    fn strict_mode_reports_skip_problems_and_unknown_keys_together() {
        let err = parse(&yaml(
            "harness: strict\nbalance_lens: ComponentIdBalances\nskip_balance_checks: x",
            "        skip_execution: false",
        ))
        .unwrap_err()
        .to_string();
        assert!(err.contains("skips written as `false`"), "{err}");
        assert!(err.contains("keys the runner does not read: skip_balance_checks"), "{err}");
    }

    #[test]
    fn a_skip_that_reads_as_yes_or_no_is_an_error_in_both_modes() {
        for word in ["no", "\"false\"", "off", "Yes", "\"TRUE\"", "n"] {
            for harness in ["", STRICT] {
                let err = parse(&yaml(harness, &format!("        skip_execution: {word}")))
                    .unwrap_err()
                    .chain()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(": ");
                assert!(err.contains("reads as yes or no, not as a reason"), "{word}: {err}");
            }
        }
        // A reason that merely contains such a word is a reason.
        let config = parse(&yaml("", "        skip_execution: \"no fork state\"")).unwrap();
        assert!(config.tests[0].expected_components[0]
            .skip_execution
            .is_skipped());
    }

    #[test]
    fn a_component_that_skips_simulation_does_not_execute_either() {
        let config = parse(&yaml("", "        skip_simulation: \"no adapter\"")).unwrap();
        let component = &config.tests[0].expected_components[0];
        assert_eq!(component.execution_skip_reason(), Some("no adapter"));
        let config = parse(&yaml("", "        skip_execution: \"no fork\"")).unwrap();
        assert_eq!(config.tests[0].expected_components[0].execution_skip_reason(), Some("no fork"));
        let config = parse(&yaml("", "")).unwrap();
        assert_eq!(config.tests[0].expected_components[0].execution_skip_reason(), None);
    }

    #[test]
    fn a_skip_is_a_non_empty_string_or_a_bool() {
        for (component_extra, expected) in [
            ("        skip_execution: \"  \"", "empty"),
            ("        skip_execution: {reason: \"r\"}", "the reason for the skip, as a string"),
            ("        skip_execution: 3", "the reason for the skip, as a string"),
        ] {
            for harness in ["", STRICT] {
                let err = format!("{:?}", parse(&yaml(harness, component_extra)).unwrap_err());
                assert!(err.contains(expected), "{component_extra} ({harness}): {err}");
            }
        }
    }

    fn direction(key: &str) -> Direction {
        key.parse().unwrap()
    }

    fn hard() -> Limits {
        Limits::Hard {}
    }

    /// The kind declared for each direction of the one expected component.
    fn kinds(config: &IntegrationTestsConfig) -> Vec<(String, Option<LimitKind>)> {
        let component = &config.tests[0].expected_components[0];
        component_directions(component)
            .into_iter()
            .map(|direction| {
                let kind = config
                    .limits_for(component, &direction)
                    .map(Limits::kind);
                (direction.to_string(), kind)
            })
            .collect()
    }

    const UNDER_CAP: &str = "{kind: under_cap, reason: \"r; gives up 2%\"}";

    #[test]
    fn strict_mode_requires_a_package_limits_default() {
        let needs_default = |package: &str, component: &str| {
            let err = parse(&yaml(&format!("{STRICT}\n{package}"), component))
                .unwrap_err()
                .to_string();
            assert!(err.contains("needs a package-level `limits` default"), "{err}");
        };
        needs_default("", "");
        // A component that declares every direction still needs it, for the pools no test lists.
        needs_default("", "        limits: {kind: hard}");
        needs_default("limits: {\"0x01->0x02\": {kind: hard}}", "");

        assert!(parse(&yaml(
            "harness: strict\nbalance_lens: ComponentIdBalances\nlimits: {kind: hard}",
            ""
        ))
        .is_ok());
        assert!(parse(&yaml(
            "harness: strict\nbalance_lens: ComponentIdBalances\nlimits: {default: {kind: hard}, \"0x01->0x02\": {kind: soft, reason: r}}",
            ""
        ))
        .is_ok());
        // Legacy mode tests no limits, so it needs no declaration.
        assert!(parse(&yaml("", "")).is_ok());
    }

    #[test]
    fn the_most_specific_declaration_applies() {
        let soft = "{kind: soft, reason: \"constant product\"}";
        // The package's default, and its entry for one direction.
        let package =
            format!("harness: strict\nbalance_lens: ComponentIdBalances\nlimits: {{default: {soft}, \"0x02->0x01\": {UNDER_CAP}}}");
        assert_eq!(
            kinds(&parse(&yaml(&package, "")).unwrap()),
            vec![
                ("0x01->0x02".to_string(), Some(LimitKind::Soft)),
                ("0x02->0x01".to_string(), Some(LimitKind::UnderCap)),
            ]
        );

        // A component's entry for a direction overrides the package.
        let component = "        limits: {\"0x01->0x02\": {kind: hard}}";
        assert_eq!(
            kinds(&parse(&yaml(&package, component)).unwrap()),
            vec![
                ("0x01->0x02".to_string(), Some(LimitKind::Hard)),
                ("0x02->0x01".to_string(), Some(LimitKind::UnderCap)),
            ]
        );

        // So does a component's default, even over the package's entry for that direction.
        let component = "        limits: {kind: hard}";
        assert_eq!(
            kinds(&parse(&yaml(&package, component)).unwrap()),
            vec![
                ("0x01->0x02".to_string(), Some(LimitKind::Hard)),
                ("0x02->0x01".to_string(), Some(LimitKind::Hard)),
            ]
        );
    }

    #[test]
    fn a_soft_or_under_cap_limit_requires_a_reason_in_both_modes() {
        for (declaration, problem) in [
            ("{kind: soft}", "missing field `reason`"),
            ("{kind: under_cap}", "missing field `reason`"),
            ("{kind: soft, reason: \" \"}", "component 0xAbC, default: the reason is empty"),
            ("{\"0x01->0x02\": {kind: soft}}", "limits `0x01->0x02`: missing field `reason`"),
        ] {
            for harness in ["", STRICT] {
                let err = parse(&yaml(harness, &format!("        limits: {declaration}")))
                    .unwrap_err()
                    .chain()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(": ");
                assert!(err.contains(problem), "{declaration}: {err}");
            }
        }
        assert!(parse(&yaml(STRICT_WITH_LIMITS, &format!("        limits: {UNDER_CAP}"))).is_ok());
    }

    #[test]
    fn a_declaration_names_where_it_comes_from() {
        let package = format!("limits: {{default: {{kind: hard}}, \"0x02->0x01\": {UNDER_CAP}}}");
        let by = |component_limits: &str| {
            let config = parse(&yaml(&package, component_limits)).unwrap();
            let component = &config.tests[0].expected_components[0];
            ["0x01->0x02", "0x02->0x01"].map(|key| {
                config
                    .declaration_for(component, &direction(key))
                    .map(|(_, by)| by)
            })
        };
        assert_eq!(by(""), [Some(DeclaredBy::PackageDefault), Some(DeclaredBy::Package)]);
        assert_eq!(
            by("        limits: {\"0x01->0x02\": {kind: hard}}"),
            [Some(DeclaredBy::Component), Some(DeclaredBy::Package)]
        );
        assert_eq!(
            by("        limits: {kind: hard}"),
            [Some(DeclaredBy::ComponentDefault), Some(DeclaredBy::ComponentDefault)]
        );
    }

    #[test]
    fn a_limit_declares_only_its_kind_and_reason() {
        for invalid in [
            "{kind: hard, bound: output}",
            "{kind: under_cap, reason: r, bound: input}",
            "{kind: hard, rounding: 2}",
        ] {
            assert!(parse(&yaml("", &format!("        limits: {invalid}"))).is_err(), "{invalid}");
        }
    }

    #[test]
    fn a_direction_must_be_one_the_components_trade() {
        let err = parse(&yaml("", "        limits: {\"0x01->0x03\": {kind: hard}}"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("component 0xAbC: 0x01->0x03 is not one of its directions"), "{err}");

        let err = parse(&yaml("limits: {\"0x03->0x01\": {kind: hard}}", ""))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("package: 0x03->0x01 is not a direction of any expected component"),
            "{err}"
        );
    }

    #[test]
    fn a_malformed_declaration_is_an_error() {
        for (declaration, expected) in [
            ("{kind: exact}", "unknown variant `exact`"),
            ("{kind: hard, because: \"x\"}", "unknown field `because`"),
            ("{kind: under_cap, reason: \"r\", evidence: \"e\"}", "unknown field `evidence`"),
            ("{1: {kind: hard}}", "a `limits` key is not a string"),
            ("{\"0x01-0x02\": {kind: hard}}", "is not a direction"),
            ("{\"0x01->0x01\": {kind: hard}}", "sells and buys the same token"),
            ("{\"0x01->usdc\": {kind: hard}}", "is not an address"),
            ("{\"0x01->0x02\": {kind: hard}, \"0x01 -> 0x02\": {kind: hard}}", "declared twice"),
            ("hard", "`limits` is `{kind: ...}`"),
        ] {
            let err = parse(&yaml("", &format!("        limits: {declaration}")))
                .unwrap_err()
                .chain()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(": ");
            assert!(err.contains(expected), "{declaration}: {err}");
        }
    }

    #[test]
    fn a_field_the_kind_does_not_have_is_an_error() {
        for declaration in [
            "{kind: hard, reason: \"r\"}",
            "{kind: soft, reason: \"r\", lost_capacity: \"2%\"}",
            "{kind: under_cap, reason: \"r\", lost_capacity: \"2%\"}",
        ] {
            let err = parse(&yaml("", &format!("        limits: {declaration}")))
                .unwrap_err()
                .chain()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(": ");
            assert!(err.contains("unknown field"), "{declaration}: {err}");
        }
    }

    const TOLERANCE: &str =
        "execution_tolerance: {bps: 3, reason: \"vault rounding; 2.1 bps over 100 blocks\"}";

    /// The tolerance `config` checks an execution of the fixture's component with.
    fn tolerance_of(config: &IntegrationTestsConfig) -> Tolerance {
        config
            .tolerances()
            .get("0xabc", &Bytes::from("0x02"))
    }

    #[test]
    fn strict_mode_is_exact_unless_a_tolerance_is_declared() {
        assert_eq!(tolerance_of(&parse(&yaml(STRICT_WITH_LIMITS, "")).unwrap()), Tolerance::EXACT);
        let declared = parse(&yaml(&format!("{STRICT_WITH_LIMITS}\n{TOLERANCE}"), "")).unwrap();
        assert_eq!(tolerance_of(&declared), Tolerance { centi_bps: 300, wei: 0 });
        for (declaration, expected) in [
            ("{wei: 2, reason: r}", Tolerance { centi_bps: 0, wei: 2 }),
            ("{bps: 0.25, wei: 2, reason: r}", Tolerance { centi_bps: 25, wei: 2 }),
        ] {
            let config = parse(&yaml(
                &format!("{STRICT_WITH_LIMITS}\nexecution_tolerance: {declaration}"),
                "",
            ))
            .unwrap();
            assert_eq!(tolerance_of(&config), expected, "{declaration}");
        }
    }

    #[test]
    fn a_component_tolerance_overrides_the_package_one() {
        let config = parse(&yaml(
            &format!("{STRICT_WITH_LIMITS}\n{TOLERANCE}"),
            "        execution_tolerance: {wei: 2, reason: \"stETH rounding\"}",
        ))
        .unwrap();
        assert_eq!(tolerance_of(&config), Tolerance { centi_bps: 0, wei: 2 });
        assert_eq!(
            config
                .tolerances()
                .get("0xdef", &Bytes::from("0x02")),
            Tolerance { centi_bps: 300, wei: 0 }
        );
    }

    #[test]
    fn legacy_mode_keeps_half_a_percent_whatever_is_declared() {
        assert_eq!(tolerance_of(&parse(&yaml("", "")).unwrap()), Tolerance::LEGACY);
        let declared =
            parse(&yaml(TOLERANCE, "        execution_tolerance: {wei: 2, reason: r}")).unwrap();
        assert_eq!(tolerance_of(&declared), Tolerance::LEGACY);
    }

    #[test]
    fn a_tolerance_needs_a_reason_and_a_sensible_size() {
        for (declaration, problem) in [
            ("{bps: 0, reason: r}", "from 0.01 to 9999.99"),
            ("{bps: 0.001, reason: r}", "from 0.01 to 9999.99"),
            ("{bps: 10000, reason: r}", "from 0.01 to 9999.99"),
            ("{wei: 0, reason: r}", "nonzero"),
            ("{bps: 2, wei: 0, reason: r}", "nonzero"),
            ("{reason: r}", "neither `bps` nor `wei`"),
            ("{bps: 3, reason: \" \"}", "the reason is empty"),
            ("{bps: 3}", "missing field `reason`"),
            ("{bps: 3, reason: r, cause: c}", "unknown field `cause`"),
        ] {
            for harness in ["", STRICT_WITH_LIMITS] {
                for (package, component) in [
                    (format!("{harness}\nexecution_tolerance: {declaration}"), String::new()),
                    (harness.to_string(), format!("        execution_tolerance: {declaration}")),
                    (harness.to_string(), format!("        tvl_only: {declaration}")),
                ] {
                    let err = parse(&yaml(&package, &component))
                        .unwrap_err()
                        .chain()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(": ");
                    assert!(err.contains(problem), "{package} {component}: {err}");
                }
            }
        }
    }

    const TVL_ONLY: &str =
        "        tvl_only: {bps: 10, reason: \"fee bucket; 6 bps over 40 components\"}";

    #[test]
    fn tvl_only_parses_in_both_modes_into_a_tolerance() {
        for harness in ["", STRICT_WITH_LIMITS] {
            let config = parse(&yaml(harness, TVL_ONLY)).unwrap();
            let tvl_only = config.tests[0].expected_components[0]
                .tvl_only
                .as_ref()
                .unwrap();
            assert_eq!(
                tvl_only.tolerance(&Bytes::from("0x01")),
                Tolerance { centi_bps: 1000, wei: 0 }
            );
        }
        let config = parse(&yaml("", "")).unwrap();
        assert!(config.tests[0].expected_components[0]
            .tvl_only
            .is_none());
    }

    #[test]
    fn a_component_declares_one_tolerance_of_each_kind_in_every_test() {
        for key in ["tvl_only", "execution_tolerance"] {
            let declared = format!("        {key}: {{bps: 10, reason: \"fee bucket\"}}");
            for harness in ["", STRICT_WITH_LIMITS] {
                let config = yaml(harness, &declared);
                let tests = &config[config.find("tests:").unwrap() + "tests:\n".len()..];
                let differs = format!(
                    "{config}{}",
                    tests
                        .replace("test_foo", "test_bar")
                        .replace("bps: 10", "bps: 20")
                );
                let err = parse(&differs).unwrap_err().to_string();
                assert!(
                    err.contains(&format!(
                        "declares a different `{key}` in test test_bar than in test test_foo"
                    )),
                    "{err}"
                );
                let same = format!("{config}{}", tests.replace("test_foo", "test_bar"));
                assert!(parse(&same).is_ok(), "{same}");

                // A test that declares none differs from one that does.
                let undeclared = yaml(harness, "");
                let undeclared_tests =
                    &undeclared[undeclared.find("tests:").unwrap() + "tests:\n".len()..];
                let one_declares =
                    format!("{config}{}", undeclared_tests.replace("test_foo", "test_bar"));
                assert!(
                    parse(&one_declares)
                        .unwrap_err()
                        .to_string()
                        .contains(&format!("declares a different `{key}`")),
                    "{one_declares}"
                );
                // The id is matched whatever its case.
                let other_case = format!(
                    "{config}{}",
                    tests
                        .replace("test_foo", "test_bar")
                        .replace("0xAbC", "0xABC")
                        .replace("bps: 10", "bps: 20")
                );
                assert!(parse(&other_case).is_err(), "{other_case}");
            }
        }
    }

    #[test]
    fn a_component_declares_the_same_limits_in_every_test() {
        for harness in ["", STRICT_WITH_LIMITS] {
            let config = yaml(harness, "        limits: {kind: hard}");
            let tests = &config[config.find("tests:").unwrap() + "tests:\n".len()..];
            let second = |tests: &str| format!("{config}{}", tests.replace("test_foo", "test_bar"));

            let differs = second(&tests.replace("{kind: hard}", "{kind: soft, reason: \"r\"}"));
            let err = parse(&differs).unwrap_err().to_string();
            assert!(
                err.contains(
                    "0xAbC declares a different `limits` in test test_bar than in test test_foo"
                ),
                "{err}"
            );
            assert!(parse(&second(tests)).is_ok());

            // A test that leaves the pool to the package's default differs from one that declares.
            let undeclared = yaml(harness, "");
            let undeclared_tests =
                &undeclared[undeclared.find("tests:").unwrap() + "tests:\n".len()..];
            assert!(parse(&second(undeclared_tests)).is_err());
            // The id is matched whatever its case.
            assert!(parse(&second(
                &tests
                    .replace("0xAbC", "0xABC")
                    .replace("hard", "soft, reason: \"r\"")
            ))
            .is_err());
        }
    }

    #[test]
    fn strict_tvl_only_needs_the_component_simulated() {
        let skipped = format!("{TVL_ONLY}\n        skip_simulation: \"no adapter\"");
        let err = parse(&yaml(STRICT_WITH_LIMITS, &skipped))
            .unwrap_err()
            .to_string();
        assert!(err.contains("0xAbC's `tvl_only` in test test_foo"), "{err}");
        assert!(err.contains("sets `skip_simulation` (no adapter)"), "{err}");
        let skipped = format!("{TVL_ONLY}\n        skip_simulation: true");
        assert!(parse(&yaml("", &skipped)).is_ok());
    }
}
