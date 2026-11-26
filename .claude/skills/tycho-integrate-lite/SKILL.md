---
name: tycho-integrate-lite
description: Integrate a DEX into Tycho (indexing, simulation, execution) as one reviewed PR, supervised, with a person at two gates (the spec and the push). Researches the venue on chain into an evidence-backed SPEC.md, builds each layer in order with /tycho-review as the checker, and opens the PR on approval. Use when the user says "integrate <protocol> lite", "tycho-integrate-lite", or asks to resume a lite integration.
---

# tycho-integrate-lite

```
/tycho-integrate-lite <protocol>    start a run, or resume the one that exists
```

Rules come from `.claude/knowledge/`; this skill restates none of them. Before each layer, read
that layer's knowledge doc (the table in the root `CLAUDE.md`).

`<slug>` is the protocol name in kebab case. `RUN` is `.claude/integrations/<slug>/` (gitignored),
`TREE` is `.claude/worktrees/integrate-<slug>`.

## State and resume

`RUN/NOTES.md` is the run's only state: the current stage, the person's answers and decisions,
open items, and each layer's rounds (review report paths, findings fixed or disputed). Update it
after every step. On every invocation, if it exists, read it and `git -C TREE log --oneline
origin/main..` and continue where it says.

## 1. Intake and setup

Ask for the protocol, the chains and one anchor (a contract, docs or a swap tx). Then once:
"anything else you know?" (source repo and commit, known quirks, admin powers, a similar venue
already integrated). Everything the person gives is a lead to verify, not a fact.

```bash
git fetch origin main
git worktree add TREE -b integrate/<slug> origin/main
```

Link the git-ignored `.env` files from the person's checkout into TREE. All code changes happen in
TREE; never build or edit in the person's checkout. Check that `RPC_URL` (Ethereum) or
`<CHAIN>_RPC_URL` answers for each chain, and ask for what is missing.

Look on main for the venue or a fork of it. Already integrated: stop and say what exists. A fork
or a partial integration: build only the layers that differ, and say which.

## 2. Research → `RUN/SPEC.md`

Spawn a subagent (fresh context) with: the intake, `questionnaire.md` from this skill,
`.claude/knowledge/integration.md` § Baseline and `.claude/knowledge/verification.md` § Tycho and
chain methods (pass their contents). It writes `RUN/SPEC.md` and may write fork setup scripts
under `RUN/fork/`; it edits no repository code.

Then spawn a second fresh subagent to break the spec: give it `SPEC.md` and the same knowledge
sections, and ask it to rerun the evidence of every critical claim and to look for a block, a
direction or a component where the claim fails. Refuted claims go back to research once; anything
still contested is marked so in SPEC.md as an open risk.

## 3. Gate: the spec

Show the person the path to `RUN/SPEC.md` and a summary: kind (native or VM), contracts and
proxies, how a swap works, limits per direction, components and dependencies, balances, the test
range, unknowns and open risks. In the same question, ask the design questions that have no
precedent on main, and every trade-off with a quantified cost (an inexact limit, an execution
tolerance), each with its options and their cost.

No code is written before the person approves the spec. A correction goes back to research and the
gate repeats. Anything learned later that changes an approved claim goes back to the person before
the code built on it changes.

## 4. Build, one layer at a time

For each layer of the route, in order (indexing → simulation → execution), and only after the
previous one is done:

1. Read the layer's knowledge doc and the nearest sibling's code on main. Implement the layer in
   TREE against SPEC.md and the person's decisions.
2. Run the layer's checks until they pass: format, clippy and tests for the touched crates
   (`.claude/knowledge/rust.md` § Commands, `solidity.md` § Commands), the Substreams wasm build,
   and from the simulation layer on the protocol-testing range run on the spec's test range
   (`protocols/testing/README.md`). Commit.
3. Run `/tycho-review` on the layer's commits. Fix each finding, or dispute it with evidence (test
   output, a block-pinned chain read, a file and line). Record both in NOTES.md.
4. Repeat from 2, at most 3 review rounds per layer. Findings still open after that: ask the
   person, with the findings and both sides' evidence.

**Never relax a test** to make it pass: no `skip_*` flag, wider tolerance, removed assertion,
`tvl_only`, changed limit kind, or change to `harness: strict`, the test harness or the knowledge
base. If one seems necessary, ask the person. Before every review and at the PR gate, show what
changed in those places:

```bash
git -C TREE diff origin/main... -- .claude/ protocols/testing/ '*.yaml' \
  | grep -nE '^[+-].*(skip_|tolerance|tvl_only|harness:|under_cap|kind:)'
```

Any hit is the person's to approve.

## 5. Final checks

1. Rebase TREE on `origin/main` if it moved, and rerun the checks of every layer.
2. The full protocol-testing range run passes on the spec's test range, with execution on (no
   `skip_execution`: the executor is in `EXECUTOR_MAPPING` with its runtime-bytecode fixture).
3. Every proxy in SPEC.md still points at the implementation the spec recorded.
4. A fresh `/tycho-review` of the whole branch, from a context that has not seen the build. A
   blocking finding sends its layer back to step 4.

## 6. Gate: the PR

Write `RUN/PR.md`: what was built per layer, verified results (commands and counts), limitations,
the decisions the person made, findings left open, and the output of the diff check in step 4.
Show it and ask for approval to push. Only on approval:

```bash
git -C TREE push -u origin integrate/<slug>
gh pr create --head integrate/<slug> --base main \
  --title "feat: integrate <protocol> as <protocol_system>" --body-file RUN/PR.md
```

(Append this session's attribution lines to the body.) Follow `.claude/knowledge/version_control.md`
for commit and PR conventions.
