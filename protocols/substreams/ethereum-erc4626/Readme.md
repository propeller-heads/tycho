# Ethereum ERC4626 Substreams

This Substreams package tracks ERC4626 vaults on Ethereum, emitting `ProtocolComponent`s for each vault and balance deltas for the underlying asset based on standard `Deposit` and `Withdraw` events.

- **Component balance:** the asset amount deposited minus the amount withdrawn. It leaves out
  accrued yield and doesn't show what the vault can pay out: stUSDS, for example, lends most of
  its deposits to Lockstake borrowers, so it can redeem far less than its balance. TVL built on it
  is net deposits; quotes and limits come from the vault's own getters and are unaffected.
- **Supported shape:** Any vault that follows the ERC4626 event and value semantics (event `assets` equals the underlying asset amount, event `shares` equals the share token amount).
- **Known pools:** See `params.json` for the configured vaults (e.g., `spUSDC`, `spUSDT`, `spETH`, `sUSDS`, `sUSDC`, `sDAI`, `stUSDS`).
- **Exception:** Aave `StataToken` (stata/stk tokens) is not supported because its `Deposit`/`Withdraw` events can surface wrapped Aave aToken amounts instead of ERC4626 asset/share amounts, which breaks the standard assumptions used by this stream. Ethena is also excluded because its `redeem` is currently disabled (cooldown requirement), so it does not follow standard ERC4626 behavior.

## Adding an ERC4626 pool

1. Add a new object to `params.json` following the existing format (include the creation block):
   - `name`: human-readable vault name.
   - `address`: ERC4626 vault address (lowercase, no `0x`).
   - `tx_hash`: transaction hash that created/initialized the vault; used to emit the component in that block.
   - `block`: block number where the vault is created/initialized.
   - `asset`: underlying asset address (lowercase, no `0x`).
   - `extra_entrypoints` (optional): DCI entrypoints traced in addition to the standard ones,
     each a `signature` (e.g. `str()`) and its full `calldata` (hex, no `0x`). See
     [Entrypoints](#entrypoints).

   The vault's `balanceOf` must read a plain Solidity mapping declared at one of the base slots in
   `SHARE_BALANCE_MAPPING_SLOTS` (`crates/tycho-simulation/src/evm/protocol/erc4626/vm.rs`), or
   its component fails to decode.
2. Generate the encoded params string:
   ```bash
   python params.py
   ```
3. Copy the output and replace the `params.map_protocol_components` value in `substreams.yaml`
   (keep it quoted as a single string, after the `&vaults` anchor). `map_protocol_changes` reads
   the same string through `*vaults`.
4. Rebuild the Substreams package if needed for deployment or testing.

## Entrypoints

At a vault's first `Deposit`/`Withdraw`, `map_protocol_changes` emits the standard ERC4626 DCI
entrypoints (`src/modules.rs`) plus the vault's `extra_entrypoints`. DCI indexes only the storage
slots of the vault a trace reads, and that first trace runs on whatever branch the vault was on at
that block. A vault that reads part of its rate only on some branches therefore needs an extra
entrypoint that reads that state directly:

- `stUSDS`: `str()`. Its rate reads `str` only when `block.timestamp > rho`, and every deposit and
  withdrawal sets `rho` to the block's timestamp, so the first trace never reads it.
- `spUSDC`, `spUSDT`, `spETH`: `vsr()`. Spark Vault V2's `nowChi()` reads `vsr` on the same
  accrual-only branch.
- `sUSDS`: `ssr()`, for the same reason. `sUSDC`: `ssr()`, which it forwards to sUSDS.

Extra entrypoints are emitted only at a vault's first interaction, so adding one to an indexed
vault takes effect only after a resync from that vault's first interaction.

## Upgrade boundary

Every vault except sDAI is an ERC1967 proxy. The package and the simulation rely on these
properties of the implementations live at block 26,692,905:

| Vault | Implementation | Share balances | Other contracts its getters read |
|---|---|---|---|
| spUSDC, spUSDT, spETH | `0x1b992302652a92611dcd5090d1cb388c6377f455` | mapping at slot 9 | the asset's balance of the vault (idle liquidity) |
| sUSDS | `0x4e7991e5c547ce825bdeb665ee14a3274f9f61e0` | mapping at slot 2 | none (only `drip` calls the Vat) |
| sUSDC | `0xf943cb8d5f06f2bbf352878ebef3ec5c537a20ba` | mapping at slot 2 | sUSDS and the UsdsPsmWrapper `0xa188eec8f81263234da3622a406892f3d630f98c` (both immutable); through the wrapper, the DssLitePsm `0xf6e72db5454dd049d0788e411b06cfaf16853042` (`tin`, `tout`, its DAI balance) and the USDC balance of its pocket `0x37305b1cd40574e4c5ce33f8e8306be057fd7341` |
| stUSDS | `0x7a61b7adcfd493f7cf0f86dfcecb94b72c227f22` | mapping at slot 2 | Vat, Jug, LockstakeClipper (all immutable) |
| sDAI | not a proxy | mapping at slot 1 | Pot, which DCI indexes in full |

After an implementation change, re-check:

- **Share balances:** a moved mapping makes the component fail to decode, so it shows up at once.
- **Rate reads:** state the new implementation reads only on the accrual branch needs an
  [extra entrypoint](#entrypoints) and a resync. DCI re-traces when a slot holding an address the
  trace called changes, as the implementation slot does, but on the branch the upgrade block
  takes. Upgrade spells usually drip, so that is often the branch on which
  `rho == block.timestamp`, which skips the rate: the gap the extra entrypoints close.
- **Other contracts:** a new Vat, Jug or Clipper address also needs the
  [Deployment](#deployment) blacklist updated.

## Deployment

stUSDS's `maxRedeem` reads `vat.ilks(ilk)` from the MakerDAO Vat
(`0x35d1b3f3d7966a1dfe207aa4514c12a259a0492b`), `jug.ilks(ilk)` from the Jug
(`0x19c0976f590d67707e62397c87829d896dc0f1f1`) and `Due()` from the LockstakeClipper
(`0x836f56750517b1528b5078cba4ac4b94fbe4a399`). DCI indexes the full storage of a traced contract
that is not a token, unless it is listed in the indexer's `DCI_BLACKLIST_ADDRESSES`
(comma-separated). The Vat holds about 140k storage slots, so without the blacklist the erc4626
extractor stores and streams all of them to every client. Before deploying, add the Vat (and
optionally the Jug and the Clipper) to `DCI_BLACKLIST_ADDRESSES` of the indexer running the
erc4626 extractor; DCI then keeps only the slots the traces read. The variable applies to every
extractor of that indexer, so it must not list a contract another protocol needs in full.
