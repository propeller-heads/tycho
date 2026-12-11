# tycho-client

Consumer library implementing the snapshot + deltas pattern for real-time protocol state.

## Module Map

```
rpc.rs              HTTP snapshot client — fetches protocol state at a block height
deltas.rs           WebSocket client — streams real-time state deltas
stream.rs           Builder entry point — wires RPC + WS clients into a TychoStream.
                    build() eagerly loads and validates the chain registry before any network I/O
client_metadata.rs  X-Tycho-Client-Metadata header (CLIENT_METADATA_HEADER, size caps);
                    TychoStreamBuilder::add_client_metadata. Server half: indexer services/client_metadata.rs
feed/
  mod.rs            BlockSynchronizer — aligns N synchronizers by block, emits FeedMessage
  dto.rs            Consumer-facing feed types: ComponentWithState, Snapshot, StateSyncMessage, FeedMessage
  synchronizer.rs   ProtocolStateSynchronizer — manages snapshot + delta sync for one extractor
  component_tracker.rs  Filters components with a TVL filter or an id filter; keeps paused
                    components out of the feed until a block or the pause check after a restart
                    unpauses them, then re-adds those that pass the filter
  block_history.rs  Validates block chain continuity; classifies incoming blocks
cli.rs / main.rs    CLI binary for manual testing
```

## Connections

```
TychoStreamBuilder (stream.rs)
  └─ creates ProtocolStateSynchronizer per extractor (feed/synchronizer.rs)
       ├─ ComponentTracker (feed/component_tracker.rs) → HttpRPCClient (rpc.rs)
       ├─ WsDeltasClient (deltas.rs) for live deltas
       └─ StateSyncMessage → BlockSynchronizer (feed/mod.rs)
            ├─ BlockHistory (feed/block_history.rs) for chain validation
            └─ FeedMessage → consumer channel
```

## Sync Lifecycle

1. `WsDeltasClient` subscribes; first message determines snapshot block.
   On a restart after a synced block that requests a snapshot (snapshots on and at least one
   tracked component), the synchronizer discards deltas for a random delay in
   `[0, snapshot_jitter]` (default `DEFAULT_SNAPSHOT_JITTER`, 60 s; at least
   `MIN_SNAPSHOT_JITTER`, 5 s) to spread snapshot requests across clients; the first block after
   the delay sets the snapshot.
   The server sends each pause and unpause once, so the synchronizer records both from every
   message it consumes while starting. On a restart after a gap, it asks the server whether the
   tracked components, and the ones it recorded as paused, are paused now. Before the first
   snapshot it stops tracking the paused components and starts tracking the unpaused ones that
   pass the filter. When no snapshot follows, it queues those for a background snapshot instead.
   On a restart it reports the stopped ones as removed in the first message.
   Until the next subscription, a pause or unpause event outweighs the server's answer about
   that component, since the server process answering can lag behind the one that sent it.
2. `HttpRPCClient` fetches initial snapshot at that block synchronously; all subsequent new
   components are fetched via background tasks (`spawn_snapshot_task`) so the delta loop never
   blocks on RPC. Each component moves through `SnapshotStatus` (`Deferred` → `InFlight`
   → removed on success, or `Backoff` / `Blacklisted` on failure). A transient failure,
   including a stale snapshot block from an extractor that is still syncing, starts a backoff
   for the whole extractor. Until it ends, every component that needs a snapshot waits in
   `Backoff`; the first delta after it re-queues them together. The backoff doubles with each
   consecutive failure up to a cap (`SNAPSHOT_BACKOFF_MAX`) and resets on the next successful
   snapshot. Results of tasks spawned before the backoff started neither reset nor lengthen it.
   When `partial_blocks` is enabled, brand-new components are held in `Deferred` state until the
   first message of the next block, then promoted to `InFlight`, or to `Backoff` while one runs.
3. `BlockSynchronizer` waits for all active synchronizers, then emits one `FeedMessage` per round.
   A round whose wait runs out before any synchronizer delivered a block still goes out, with
   empty `state_msgs` and every synchronizer's `sync_states`
4. Synchronizers classified as `Started | Ready | Delayed | Stale | Advanced | Ended`; stale ones are polled after the active ones:
   each round they only consume what queued while the active ones advanced, so a stale synchronizer
   cannot hold the round to its `block_time` wait. They wait only when no synchronizer is active.
   A synchronizer more than `max_missed_blocks` behind the tip is stale: when it comes back from a
   gap, restarts behind the tip (a subscription to an extractor that is still syncing), starts
   behind the start block, or falls behind a rebuilt block history. Its replay never holds a round;
   it leaves stale once it is within that distance.
   A synchronizer that stays Delayed for `block_time * max_missed_blocks` is stale too. The wait
   starts when it turns Delayed, and blocks that leave it Delayed do not restart it.
5. `WsDeltasClient` reconnects up to `max_reconnects` consecutive failed connections. A connection
   that receives a frame other than a close starts the count again.

## CLI

The `tycho-client` binary accepts `--blocklist-config <PATH>` pointing to a TOML file of the
form `ids = ["0x...", ...]`. Components in that list are excluded from tracking.
