# Changelog

## 0.8.3

### Fixed

- `extract_balance_deltas_from_tx` no longer emits deltas for an ERC-20 `Transfer` whose `from` and `to` are the same address. It used to emit a debit and a credit with the same ordinal, and `store_balance_changes` panicked on the repeated ordinal. A Curve pool that receives its own swap output (`exchange_received` with the pool as receiver) halted the Base Curve package this way.

## 0.8.2

### Fixed

- `extract_contract_changes` and `extract_contract_changes_builder` now take native balance changes from every call of a transaction instead of only the calls executed by a tracked contract. Firehose records a value transfer on the callee's call frame, so the native balance a tracked contract sent to an untracked address was never emitted and stayed stale in the indexer.

## 0.8.1

### Fixed

- `ContractChange::is_empty` now accounts for `token_balances`, so contract changes carrying only token balance updates are no longer dropped by `TransactionChangesBuilder` (#1056).

## 0.2.0

### Updated

- Protobuf struct updated to align with recent changes in the indexer.

### Changed

- Removed the distinction between VM and native implementations. Now, there is a single implementation type that can extract both contracts and protocol state.
- Enabled the attachment of dynamic attributes to protocol components.
