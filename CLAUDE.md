# Tycho

Commands need the tools and environment variables from `mise.toml`: after `mise install`, run them in a
shell with mise activated or prefix them with `mise exec --`.

Use the build, test and lint commands from the CI workflows in `.github/workflows/`, narrowed to what
you changed (a package, a test filter) instead of running a whole job.

## Knowledge Documents

**MANDATORY**: Before responding to any input, scan this table for trigger matches. If ANY trigger matches, you MUST
`Read` the document BEFORE doing anything else.

| Document        | Trigger                                                                 | Path                                   |
|-----------------|-------------------------------------------------------------------------|----------------------------------------|
| Architecture    | Changing code in a protocol layer (Substreams, simulation, off-chain, execution) or a shared type or registry; choosing native, hybrid or VM, whether to use DCI, or how to integrate a pAMM (§ Choosing an integration type) | `.claude/knowledge/architecture.md` |
| Indexing        | Changing a Substreams package under `protocols/substreams/`             | `.claude/knowledge/indexing.md`        |
| Simulation      | Changing protocol states in `tycho-simulation` or VM adapters under `protocols/adapter-integration/` | `.claude/knowledge/simulation.md` |
| Off-chain       | Changing `tycho-simulation`'s `snapshot_feed`, `book`, `rfq`, `pamm` or `price_level_stream` (read Simulation too) | `.claude/knowledge/offchain.md` |
| Execution       | Changing encoders, executors or the router in `tycho-execution`         | `.claude/knowledge/execution.md`       |
| Tycho helpers   | Adding a helper, type or loop in a layer: read that layer's section     | `.claude/knowledge/libraries-tycho.md` |
| Rust            | Writing or changing Rust code                                           | `.claude/knowledge/rust.md`            |
| Solidity tests  | Writing Solidity tests for the router contracts: the Testing section | `.claude/knowledge/solidity.md` |
| Version control | git, branch, commit, PR, push, rebase, merge, cherry-pick, tag, release | `.claude/knowledge/version_control.md` |
| Python          | Python code, tycho-client-py, changes to dto.rs or rpc.rs               | `.claude/knowledge/python.md`          |
| GitBook         | Writing, editing, or reviewing docs under `docs/`                       | `.claude/knowledge/gitbook.md`         |
| Router trades   | Adding a chain to, or changing, the router trades substreams or its pricing | `crates/tycho-execution/substreams/README.md` |

The rest of the knowledge base loads on request or for a review, not for every task: the general
rules (`general.md`), the rules section of `solidity.md`, the crate tables
(`libraries-rust.md`), the integration review (`integration.md`) and the evidence methods
(`verification.md`). Lints and formatters check what they can; `/tycho-review` on your own changes
checks them against the rest.
