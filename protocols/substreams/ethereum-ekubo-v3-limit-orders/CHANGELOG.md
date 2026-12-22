# Changelog

## v0.1.0

### Added

- Index the Ekubo v3 LimitOrders contract on Ethereum as the native protocol
  `ekubo_v3_limit_orders`: one component per bitmap word of a book, the 256 levels a take reads
  with one bitmap load, created by the first write to one of its levels. Each level's unfilled head
  size and queued size are decoded from the contract's storage writes into attributes, deleted when
  they reach zero, and a band's balance of each token is the sum of the sizes its levels sell in
  it.
