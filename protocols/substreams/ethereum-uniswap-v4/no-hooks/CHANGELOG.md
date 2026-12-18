# Changelog

## v0.5.0

- Index only `Swap`, `ModifyLiquidity`, `Initialize` and `ProtocolFeeUpdated` logs emitted by the
  `PoolManager`: every manifest passes its address to `map_events`. Logs from other contracts
  carrying an indexed pool's id changed that pool's state.
- Add the Polygon manifest `polygon-uniswap-v4-no-hooks.yaml` (PoolManager
  `0x67366782805870060151383F4BbFF9daB53e5cD6`, deployed at block 66980384).

## v0.4.2

- Add the Robinhood Chain Uniswap V4 no-hooks manifest.
