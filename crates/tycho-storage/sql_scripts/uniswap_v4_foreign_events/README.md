# Uniswap V4 foreign-event correction

Uniswap V4 pool ids are `keccak256(PoolKey)` and carry no `PoolManager` address, so any contract
can emit a log with a `PoolManager` event signature and the id of a real pool. `map_events` of
`ethereum-uniswap-v4` before no-hooks 0.5.0 and with-hooks 0.10.0 indexed such logs. A
database written by those versions holds wrong current state for every pool that such a
**foreign log** touched:

| Foreign log          | Wrong until                                                        |
|----------------------|--------------------------------------------------------------------|
| `ModifyLiquidity`    | ticks and balances: never corrected; `liquidity`: the next swap     |
| `Swap`               | balances: never; `sqrt_price_x96`, `tick`, `liquidity`: the next swap |
| `Initialize`         | nothing directly; price and tick stores until the next swap         |
| `ProtocolFeeUpdated` | `protocol_fees/*`: the next real fee update                         |

Real `ModifyLiquidity` logs that arrive while the price is wrong change balances by wrong amounts,
which is never corrected either.

This directory sets that state to what the fixed package holds at the extractor's last stored
block, so the fixed package can continue from there without a resync.

## Contents

- `protocols/substreams/ethereum-uniswap-v4/foreign-events/`: a Substreams package, never released.
  It imports the fixed package as `fixed` (path in `FIXED_SPKG`), finds the foreign logs that
  carry a registered pool's id, and `map_corrections` emits, for every pool they touched, the
  fixed package's `liquidity`, `sqrt_price_x96`, `tick`, protocol fees, the net liquidity of every
  tick a foreign log touched (a tick without net liquidity as a deleted attribute) and both token
  balances. Its imported modules have the same hashes as the released package's, so a run
  reuses the stores the indexer's deployment caches, and the reverse.
- `correct_state.sql`: applies those values to the current rows of one database in one
  transaction, after checking that the extractor's extraction state is at the block the package
  ran at. It updates differing attributes and balances in place, closes the current rows of ticks without net liquidity at the block's
  timestamp, recreates current rows of ticks a foreign log removed, and recomputes the pools'
  TVL. Versioned reads from a row's `valid_from` on return the corrected value; rows closed
  before that keep the wrong ones. It leaves the balances of Euler hook pools alone, as the
  indexer takes those from the hook. It claims the writer epoch, so an indexer still running
  stops at its next write.
- `correct_uniswap_v4_foreign_events.sh`: reads the block from the database, runs
  `map_corrections` there, prints the touched pools and the changes (dry run), and applies them
  after confirmation. Inputs and logs land in a new directory under the current one.

## Runbook, per chain and database

Dev databases only. Prod gets the corrected state when the dev database is promoted, with the
prod values switched to the fixed package in the same rollout.

1. Release the fixed package from `main`. It lands at
   `s3://repo.propellerheads-propellerheads/substreams/ethereum-uniswap-v4/<no-hooks|with-hooks>/<manifest>-<version>.spkg`.
   Download it.
2. Warm the caches, a day ahead on chains with a long history: run `map_corrections` at the
   chain head. This backfills the fixed package's stores and this package's own stores, and
   shows which pools will be corrected. From the repository root, with `SUBSTREAMS_API_TOKEN`
   set, build the way the script does (in `protocols/substreams`, whose toolchain the module
   hashes depend on) and run:

   ```sh
   (cd protocols/substreams &&
       cargo build --release --target wasm32-unknown-unknown -p ethereum-uniswap-v4-foreign-events)
   FIXED_SPKG=$PWD/<spkg> substreams run \
       protocols/substreams/ethereum-uniswap-v4/foreign-events/foreign-events.yaml map_corrections \
       -e <endpoint> -s <head> -t +1 -p map_foreign_logs=<PoolManager> \
       --production-mode --limit-processed-blocks 0 -o json
   ```

   `<PoolManager>` is the param of the fixed package's `map_events` (`substreams info <spkg> --json`).
   `FIXED_SPKG` must be absolute: the manifest resolves paths relative to its own directory.

   An output without `pools`: the chain only needs the package switch (step 5 without step 4).
3. Stop the chain's indexer (it runs every extractor of the chain), then snapshot the database.
4. Forward the database port to localhost and run the script from the repository root, with
   `SUBSTREAMS_API_TOKEN` set and the extractor name as the protocol system. It asks for the
   database user and password, and writes its inputs and logs to a new directory under the
   current one:

   ```sh
   crates/tycho-storage/sql_scripts/uniswap_v4_foreign_events/correct_uniswap_v4_foreign_events.sh \
       <database> uniswap_v4 bsc <spkg> bnb.streamingfast.io:443 [<port>]
   ```

   The database stays at the extractor's last stored block, so the fixed package resumes from the
   next one.
5. Switch the indexer values to the fixed package. The deployment restarts the indexer, and every
   client reconnects and fetches fresh snapshots; the RPC and entity caches start empty.
6. Once it has caught up, compare the corrected pools' `liquidity`, `sqrt_price_x96` and `tick`
   with `StateView` on chain.
