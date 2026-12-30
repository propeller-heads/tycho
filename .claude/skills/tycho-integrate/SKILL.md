---
name: tycho-integrate
description: Integrate a DEX into Tycho (execution, simulation, indexing) as one reviewed PR, supervised, with a person at four gates (the scope, the spec, the design and the push). Researches the venue on chain into an evidence-backed SPEC.md, builds the executor first, then the encoder, the simulation and the indexing, with /tycho-review as the checker, and opens the PR on approval. Use when the user says "integrate <protocol>", "tycho-integrate", or asks to resume an integration.
---

# tycho-integrate

```
/tycho-integrate <protocol>    start a run, or resume the one that exists
```

Rules come from `.claude/knowledge/`; this skill restates none of them. Before each layer, read
that layer's knowledge doc (the table in the root `CLAUDE.md`).

`<slug>` is the protocol name in kebab case. `RUN` is `.claude/integrations/<slug>/` (gitignored),
`TREE` is `.claude/worktrees/integrate-<slug>`. Both are under the root of the person's checkout:
write them as absolute paths in every command and subagent prompt, since a relative `RUN` used from
inside TREE is a different directory.

## State and resume

`RUN/NOTES.md` is the run's only state: the current stage, the person's answers and decisions,
open items, and each layer's rounds (review report paths, findings fixed or disputed). Update it
after every step. On every invocation, if it exists, read it and `git -C TREE log --oneline
origin/main..` and continue where it says.

## 1. Intake and setup

Ask for the protocol, the chains and one anchor (a contract, docs or a swap tx). Then once:
"anything else you know?" (source repo and commit, known quirks, admin powers, a similar venue
already integrated). Everything the person gives is a lead to verify, not a fact.

Write the answers to `RUN/NOTES.md` before anything else, so that a run stopped during setup can
resume. If TREE or its branch already exists then, use it instead of creating it again.

```bash
git fetch origin main
git worktree add TREE -b integrate/<slug> origin/main
git -C TREE submodule update --init --recursive --depth 1 -- \
  crates/tycho-execution/contracts/lib protocols/adapter-integration/evm/lib
```

The submodule download takes minutes: run it in the background, and wait for it before the first
Foundry build or range run.

Link the git-ignored `.env` files from the person's checkout into TREE. All code changes happen in
TREE; never build or edit in the person's checkout. Check that `RPC_URL` (Ethereum) or
`<CHAIN>_RPC_URL` answers for each chain, and that `SUBSTREAMS_API_KEY`, or `SUBSTREAMS_API_TOKEN`
with an unexpired JWT, is set for the range runs. Ask for what is missing.

Look on main for the venue or a fork of it. Already integrated: stop and say what exists. A fork
or a partial integration: build only the layers that differ, and say which.

## 2. Scope research → `RUN/SPEC.md`

The layers are built from the swap back to the data: the executor shows what a swap needs, the
simulation needs the state that decides the swap, and the indexer delivers that state.

Spawn a subagent (fresh context) with: the intake, `questionnaire.md` from this skill,
`.claude/knowledge/integration.md` § Baseline, `.claude/knowledge/verification.md` § Tycho and
chain methods and `.claude/knowledge/architecture.md` § Choosing an integration type (pass their
contents). It answers the questions of the scope pass in `RUN/SPEC.md`, and edits no repository
code.

## 3. Gate: the scope

Show the person the path to `RUN/SPEC.md` and a summary: the integration type and why, the layers it
needs (an RFQ or a pAMM may have no indexing layer), the contracts a swap touches, the function the
executor will call, how the input is paid (callback included) and where the output arrives, freshness
gates, the sibling, whether an existing executor serves the venue, and everything found that could
rule the integration out.

No code is written before the person approves the scope. Between this gate and the approval of the
design (§ 7), the only code written is the executor with its wiring and tests.

## 4. The executor

Read `.claude/knowledge/execution.md`, `.claude/knowledge/solidity.md` and the sibling's executor.
Then, in TREE:

1. Write the Solidity executor and its wiring: the test deployment, the entries in
   `executor_deployments.json` and `test_executor_addresses.json`, and the runtime-bytecode fixture
   (`protocols/testing/README.md` § Runtime Bytecode Fixtures), one per set of constructor
   arguments. The swap data follows the sibling's; the design confirms or changes it. A venue that
   an existing executor serves (a fork, an `IPropAMM` venue) gets no new contract, only the wiring
   and the fixture it lacks.
2. Write fork tests that swap through the real TychoRouter at a pinned block, in every direction,
   with the swap data encoded by hand in the test. They check the user's balance changes and that
   nothing stays in the router.
3. Run the checks, commit, and review as in § 8, steps 2 to 4, with `--spec RUN/SPEC.md`. Tell the
   review that the encoder and the tests that need its calldata follow in the encoder layer.

A swap that cannot be made to work contradicts the scope: go back to the person with what the tests
show.

## 5. Full research

Spawn a subagent (fresh context) with everything the scope research got, `RUN/SPEC.md`, the
executor with its fork tests, and `.claude/skills/bytecode-analysis/SKILL.md`. It answers the
questions of the full pass in `RUN/SPEC.md`, corrects what the executor showed to be wrong, and
writes the static lists under `RUN/bytecode/` (questionnaire § 7a). It may write fork setup scripts
under `RUN/fork/`. The only file it writes in TREE is the declaration file of the lists,
`protocols/testing/bytecode/<protocol_system>.yaml`, with `examples` and `excluded`. Commit it.

Then spawn a second fresh subagent to break the spec: give it `SPEC.md`, the same knowledge
sections and the executor's fork tests, and ask it to rerun the evidence of every critical claim and
to look for a block, a direction, a component or an admin-reachable configuration where the claim
fails, and for a slot that only the quote reads and the read set leaves out. Give it `RUN/bytecode/`
and `.claude/skills/bytecode-analysis/formats.md` too, and ask it to attack every contract the spec
leaves out of the static lists (a call into it with a selector outside the standard ERC-20 set, or
behaviour of it the quote depends on) and to look for a listed read, writer, call site or
environment read that the spec does not account for.
Refuted claims go back to research once; anything still contested is marked so in SPEC.md as an open
risk.

## 6. Gate: the spec

Show the person the path to `RUN/SPEC.md` and a summary: what changed since the scope gate, what the
executor's fork tests cover, contracts and proxies, limits per direction, the read set with every
slot nothing tracks and why, the contracts left out of the static lists and why, what the lists show
that nothing accounts for (a read nothing tracks, a writer of a read slot with no block or fork case
that exercises it, a call whose target the code does not fix, an environment read), any list marked
partial, components and dependencies, balances, gas per direction, the test range, unknowns and open
risks. In the same question, ask the design questions that have no precedent on main, and every
trade-off with a quantified cost (an inexact limit, an execution tolerance), each with its options
and their cost.

The design starts when the person approves the spec. A correction goes back to research and the gate
repeats. Anything learned later that changes an approved claim goes back to the person before the
code built on it changes.

## 7. Design → `RUN/DESIGN.md`, and its gate

Before any code but the executor, write `RUN/DESIGN.md` from the approved spec:

- **Cross-layer agreements**: `protocol_system`; the component id and its encoding; each attribute's
  name, byte format, writer and readers; how each balance reaches the simulation (absolute or delta,
  through which decoder path: snapshot, confirmed block with attribute changes, confirmed block with
  balance changes only, pending block) and what it is keyed by; the token order every layer relies
  on; the swap data, as the executor of § 4 decodes it or with the change it needs.
- **Read-set coverage**: every row of the spec's read set mapped to the attribute, balance or
  storage that carries it, or to the simulation refusing the direction while that configuration
  holds. A slot with neither is a design question. Every read of the static lists is a row, traced
  or not, and every writer of one is mapped to the test that exercises it.
- **Design questions**: each with at least three options when three exist, one of them tracking
  the state fully, each with its cost (code, RPC calls, inexact limits, refused directions).

Spawn a fresh subagent to review DESIGN.md against the spec and `.claude/knowledge/architecture.md`
(read whole): a missing agreement, a read-set row with no mapping, a question with an option left
out. Fix what it finds, then show the person DESIGN.md and ask the design questions. No further code
before they approve it; a later change to an agreement goes back to them.

## 8. Build, one layer at a time

For each layer of the route, in order (encoder → simulation → indexing), and only after the
previous one is done:

1. Read the layer's knowledge doc and the nearest sibling's code on main. Implement the layer in
   TREE against SPEC.md, DESIGN.md and the person's decisions. Test every boundary the layer owns
   with the real producer on the other side: the simulation applies each update shape DESIGN.md
   lists through the real decoder (`TychoStreamDecoder`), not a hand-built delta, and checks that
   balances and attributes change; the encoder's output decodes in the executor. The range runs
   decode snapshots and never replay updates block by block, so these tests are the only check of
   that path this skill runs. What each layer adds:
   - **Encoder**: the Rust encoder, and the router tests of § 4 repeated with its calldata.
   - **Simulation**: no indexer exists yet, so a test reads the state from a fork, writes it in the
     format DESIGN.md fixes, and passes it through the real decoder. It compares the quote, in every
     direction, with the venue's quote function and with what the executor pays out on the same
     fork.
   - **Indexing**: the Substreams package and its integration test yamls. The decoder tests of the
     simulation are repeated with updates the package produced. The yamls declare `harness: strict`
     when the protocol is new and has its own executor. A fork follows the protocol it forks: strict
     if that protocol's test yamls are strict, legacy (no `harness` key) if they are not. For
     example, a Uniswap V3 fork stays legacy as long as `ethereum-uniswap-v3`'s test is. Record the
     mode and the reason in NOTES.md. The layer also completes the declaration file of § 5, under
     the name DESIGN.md gives the `protocol_system`, and closes the bytecode check (step 2).

   When the executor has to change, repeat its fork tests, regenerate its fixture and write the
   static lists again (§ 5).
2. Run the layer's checks until they pass: the format, lint, build and test commands of the CI
   workflows (`.github/workflows/`), narrowed to the touched crates, contracts and Substreams
   packages (their wasm build included), and at the indexing layer the protocol-testing range run on
   the spec's test range, with execution on (`protocols/testing/README.md`) and with `--coverage`.
   That run is the first check of all layers together: fix a failure in the layer that causes it,
   and rerun that layer's checks too. Then write the static lists again from its coverage file and
   run `check.py` (`.claude/skills/bytecode-analysis/SKILL.md` § Coverage and the check). Close what
   it leaves open in this order: a test case that executes the edge (for a guard's reverting edge
   that is only the swap past a `hard` limit in strict mode), a `tracked` or `constant` decision
   where its mechanical check holds, and `accepted` with a reason only for what is left. An
   integration without a range run gets the lists and the declaration file, and the check reports
   its coverage as not measured. Commit.
3. Run `/tycho-review <layer base>..integrate/<slug> --spec RUN/DESIGN.md`, where `<layer base>` is
   the commit the layer started from (record it in NOTES.md). Tell the review which layer the range
   holds, so that it does not report later layers as missing, and to run the contract checks of
   `.claude/knowledge/architecture.md` against DESIGN.md's agreements in every round. Fix each
   finding, or dispute it with evidence (test output, a block-pinned chain read, a file and line). A
   fix that touches a boundary DESIGN.md names keeps its agreement and comes with a boundary test as
   in 1; one that would change an agreement goes to the person first. Record both in NOTES.md.
4. Repeat from 2, at most 3 review rounds per layer. Findings still open after that: ask the
   person, with the findings and both sides' evidence.

**Never relax a test** to make it pass: no `skip_*` flag, wider tolerance, removed assertion,
`tvl_only`, changed limit kind, removed `harness: strict`, or change to the test harness or the
knowledge base. If one seems necessary, ask the person. One thing is not a relaxation: the entries
that register the new protocol in the harness (its state in
`protocols/testing/src/state_registry.rs`, its executor in `src/execution.rs` with the
runtime-bytecode fixture). Before every review and at the PR gate, show what changed in those
places. `SINCE` is the commit of the last check, from NOTES.md, so that a test written on this
branch and weakened later shows up; it is `origin/main` for the first check and at the PR gate.

```bash
# Changed lines that match, under the name of their file.
hits() {
  RE="$1" awk '/^diff --git/ {f = $0; next} /^(---|[+][+][+]) / {next}
    $0 ~ ENVIRON["RE"] {if (f) print f; f = ""; print}'
}
# The harness and the knowledge base: every change.
git -C TREE diff SINCE... -- .claude/ protocols/testing/ ':!protocols/testing/fixtures/'
# Test yamls: every removed line, and added skips, tolerances, limit kinds and modes.
git -C TREE diff SINCE... -- 'protocols/substreams/**/integration_test*.yaml' \
  | hits '^-|^[+].*(skip_|tolerance|tvl_only|harness:|balance_lens:|[^_a-z](kind|bps|wei):)'
# Rust and Solidity tests: removed tests and assertions, added ignores.
git -C TREE diff SINCE... -- '*.rs' '*.sol' \
  | hits '^-.*(assert|ensure!|expectRevert|expectEmit|should_panic|#[[](tokio::)?test|function test)|^[+].*(#[[]ignore|vm[.]skip)'
```

Show the person each hit, with its reason. A hit that only carries out what they already approved
(a limit kind in SPEC.md, a harness registration) needs no second approval; every other hit does.

## 9. Final checks

1. `git fetch origin main`, rebase TREE on `origin/main` if it moved, and rerun the checks of every
   layer except the range run, which is the next step.
2. The full protocol-testing range run passes on the spec's test range, with execution on (no
   `skip_execution`: the executor is in `EXECUTOR_MAPPING` with its runtime-bytecode fixture) and
   with `--coverage`.
3. Every proxy in SPEC.md still points at the implementation the spec recorded.
4. The bytecode check is closed: write the static lists again, from the coverage file of that run
   when there is one, and run `check.py`. Then spawn a fresh subagent with the check's summary, the
   lists, `.claude/skills/bytecode-analysis/formats.md` and SPEC.md, and ask it to refute each
   `accepted` reason and each exclusion with evidence; a refuted one goes back to a test case or to
   the person.
5. A fresh `/tycho-review integrate/<slug> --spec RUN/DESIGN.md` of the whole branch, from a context
   that has not seen the build. A blocking finding sends its layer back to § 8.

## 10. Gate: the PR

Write `RUN/PR.md`: what was built per layer, verified results (commands and counts), limitations,
the decisions the person made, findings left open, the output of the diff check in § 8, and the
summary `check.py` printed. Show the person every `accepted` decision and every excluded contract
with its reason: each is theirs to approve, like a relaxed test.
Show it and ask for approval to push. Only on approval:

```bash
git -C TREE push -u origin integrate/<slug>
gh pr create --head integrate/<slug> --base main \
  --title "feat: integrate <protocol> as <protocol_system>" --body-file RUN/PR.md
```

(Append this session's attribution lines to the body.) Follow `.claude/knowledge/version_control.md`
for commit and PR conventions.
