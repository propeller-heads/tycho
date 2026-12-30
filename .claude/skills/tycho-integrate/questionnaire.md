# Research questionnaire

Write `SPEC.md`: every fact the three layers depend on, each with evidence anyone can rerun. A
person approves the spec before the design and every layer but the executor, and nothing downstream
catches a wrong model of the venue, so the spec has to let a reviewer check the protocol without
reading its contracts.

## Two passes

- **Scope pass**, before the executor is built: questions 1 to 4, 6, 13 and 14. It settles what the
  executor calls and whether the integration is worth building. List what could rule it out under
  Open risks.
- **Full pass**, with the executor and its fork tests at hand: questions 5, 7 to 12 and 15, and
  corrections to the answers of the scope pass.

## Evidence

- Every claim carries evidence: a transaction, a block, a `cast` command with its block pinned, a
  trace, or a source file at a pinned commit. A claim without evidence is written as
  **unknown**, with what would settle it. Mark the claims every layer depends on **critical**.
- The chain is the authority. Intake values, docs, the protocol's API and other open-source
  implementations are leads, never evidence on their own.
- Start from real transactions: pull live swaps and trace them (`debug_traceTransaction`, or a
  fork). A full call and storage trace per swap answers half the questions below.
- Methods: `.claude/knowledge/integration.md` § Baseline and `.claude/knowledge/verification.md`
  § Tycho and chain methods. Cite the method you used.

Pitfalls that burned earlier integrations:
- Two quantities matching at one block is a coincidence until another block or a fork shows it is
  an on-chain check.
- A tool that returns empty (some providers' `trace_filter`) is not evidence that something never
  happened; confirm with a method you have seen return a positive result.
- Config changes often emit no event; storage diffs are the ground truth.
- Behaviour in one direction says nothing about the other; check both.
- Check every proxy's implementation slot (or a beacon's `implementation()`) before reading a
  storage layout.

## Questions

1. **Contract topology**: every contract a swap touches and its role (entrypoint, settlement,
   math, config or registry, oracle, custody); proxies and implementations, with the slot; verified
   source; deployment block.
2. **Interfaces**: selectors and signatures of swap and quote entrypoints, config getters, admin
   setters, pause controls; return layouts decoded from raw words.
3. **Pricing determinism**: is the executable price a pure function of on-chain state, and of
   which contracts' storage? List the external calls, oracle reads, signature checks and block
   values on the pricing path. Then choose the integration type with
   `.claude/knowledge/architecture.md` § Choosing an integration type: the quote path (native,
   hybrid, native with a VM fallback for hooks, VM, or an off-chain price), how each dependency is
   indexed, and the evidence for both.
4. **How a swap works**: the call path, who holds the tokens, the pricing formula, fees and where
   they apply, rounding direction, exact-in and exact-out support.
5. **Limits**: per direction, what happens above capacity and the exact bound with its derivation.
   Record the kind the strict harness tests (`protocols/testing/README.md` § Limits): `hard` (the
   contract rejects any input above a bound: name the check), `soft` (it rejects no input by its
   amount: name the code that shows it), or `under_cap` (there is a bound, but the limit has to
   stay below it: say why, and how much capacity that gives up). A bound on the output that is
   inverted with a floor division is `under_cap`, not `hard`, since one unit past the limit still
   quotes. A bound that cannot be derived exactly is
   a question for the person. What the quote path checks versus what settlement checks.
6. **Freshness gates**: anything that expires (quote timestamps, deadlines, max-age getters); read
   the constants. A zero window means exact-match gating.
7. **What a quote and a swap depend on**, from the chain, not only the code. Trace a real quote and
   a real swap's settlement in every direction (`debug_traceCall` / `debug_traceTransaction` with
   `prestateTracer`), and list every account and storage slot they read as
   a `read_set` table: chain, address, slot or getter, what it holds, and either what tracks it (an
   attribute, a balance, VM storage) or why nothing needs to (immutable, constant). The lists of
   §7a add what a swap reads in the configurations no trace shows. They do not cover code that only
   a quote runs, Vyper contracts, and what a partial list leaves out. There, for every configuration
   an admin or a mutation surface can reach (§8: a custodian moved, paused, a fee or oracle changed,
   a role granted), set it up on an anvil fork, trace the same quote and swap again, and add the
   slots that path reads. A slot read only in such a configuration is still in the table. For each
   piece of state, where it lives and what changes it.
7a. **Static lists**: what the code can do, next to what the traces of §7 saw it do. Run
   `analyse.py` (`.claude/skills/bytecode-analysis/SKILL.md` § Static lists) from our executor, once
   per chain, with the code of its runtime-bytecode fixture and the swap transactions of §7 as
   examples, and keep the lists under `RUN/bytecode/`. Every contract of §1 in which a swap executes
   code has a list, with the entry keys the traced swaps entered. The lists do not cover code that
   only the simulation runs, for an amount, a price or a limit. A contract is left out only when it
   is a traded token and neither the quote nor the swap depends on more than the token moving the
   requested amounts (`.claude/skills/bytecode-analysis/SKILL.md` § Static lists). Show this once
   for the venue. Propose any other exclusion with its evidence. Then reconcile the lists with the
   rest of the spec:
   - every slot of the read set belongs to a listed read, and a listed read that no trace touched
     is a row of the read set too, marked as not exercised, with the configuration that reaches it
     when you can find one;
   - every writer of a listed read is a mutation surface of §8;
   - every call whose target or selector the code does not fix, and every environment read, is
     listed with what decides it and what it means for a quote;
   - a list marked partial is reported as partial, with its reason.
8. **Mutation surfaces**: every way that state changes (swaps, liquidity, fee or config writes,
   pause, upgrade, admin keys): who can trigger it, its signal (event, or storage write only), and
   blocks where it fired. Start from the `writers` in the lists of §7a. Add what these do not hold:
   the writers of state that only a quote reads, of Vyper contracts and of contracts left out.
9. **Components and dependencies**: what one component is, how components are discovered (factory
   event, config write, registry), the id format, tokens, attributes, and the directions each
   trades. Every contract a quote calls that the package never sees created (deployed before the
   start block, or re-pointable: oracles, rate providers, base pools), where its address comes
   from, and whether this chain's RPC serves `debug_storageRangeAt` (DCI,
   `.claude/knowledge/indexing.md` § DCI).
10. **Balances**: where each component's tokens sit (`balance-counts-only-payable-inventory`,
    `vm-balance-is-real-balanceof`), and which balance lens reads them: a stock one
    (`protocols/testing/README.md` § Balances) or one of the venue's own (what it calls). Tokens the protocol does not
    account per component.
11. **How quotes are checked**: the venue's own quote function (an independent oracle through
    `eth_call`), checked against a real swap; golden vectors: real swaps in both directions, near
    capacity, and around mutation events.
11a. **Gas**: per direction and chain, the gas of the venue call as the executor will make it
    (`gas-measured-as-engine-calls-it` in `.claude/knowledge/verification.md`). Pick about 20 real
    swaps per direction, of different sizes. Re-run each venue call on its own, not inside its
    original transaction, where earlier steps may have warmed the state it reads:
    - `debug_traceCall` with `callTracer`, from the TychoRouter address, on the state of the block
      before the swap, with state overrides for the router's balance and allowance.
    - From the `gasUsed` of the top call, subtract the transaction's own cost (21,000 plus the
      calldata gas) and add 2,600 for the cold access to the venue: the target of a traced call
      starts warm, but the router pays for it.
    - A swap that reverts this way is reported with its reason, not dropped.

    Record the maximum with its transaction, and the median. The simulation's gas figure is that
    maximum plus 5%, rounded up to the next 100. The 5% is a margin for swaps costlier than the
    sample, not a measured quantity.
12. **Test range**: a block range on one chain that meets this skill's own coverage target, which
    the harness does not check: at least 20 blocks in which an expected component changes, every
    expected component changing in at least 2 blocks, every tradable direction quoted. Report the
    counts the range reaches. Count the venue's events on chain to pick it. With too little
    activity, write a fork setup script that creates the state on an anvil fork, and say so.
13. **Nearest integrated sibling** on main and the differences from it.
14. **Other implementations**: open-source aggregator code (`kyberswap-dex-lib`,
    `paraswap-dex-lib`, others) for this venue, with each repo's license. A lead, not evidence.
15. **Open risks** and **out of scope**.

## SPEC.md layout

Sections in this order: Summary (integration type, chains, scope, sibling), Contracts and proxies,
Interfaces, How a swap works, Pricing and integration type, Limits, Freshness, Read set (§7, per
configuration), Static lists and scope (§7a), Mutation surfaces, Components and dependencies, Balances, Quote checks and golden
vectors, Gas, Test range, Differences from the sibling, Other implementations, Unknowns, Open risks,
Out of scope.

Each claim is one bullet: the claim, `[critical]` where it applies, and its evidence inline.
Questions only a person can answer (the team's intent, off-chain behaviour) go under Unknowns.
