//! What the property checks in `tycho-test` need from a DollarStore pair, and, behind the
//! `proptest` feature, the pairs they check: every route kind, several decimals, any reserves and
//! queues, and the gates that refuse a direction.
use std::collections::BTreeSet;

use alloy::primitives::U256;
use num_bigint::BigUint;
use tycho_common::Bytes;

use super::state::DollarStoreState;
use crate::evm::protocol::{
    checkable::{CheckableState, LimitKind},
    u256_num::u256_to_biguint,
};

impl CheckableState for DollarStoreState {
    /// `get_limits` reports the largest input the store fills: one wei more is one unit more,
    /// which it cannot fill.
    fn limit_kind(&self, _sell_token: &Bytes, _buy_token: &Bytes) -> LimitKind {
        LimitKind::Hard
    }

    /// The store's invariants: listed assets have a scaling factor, a pair with a spoke asset has
    /// its spoke pool, each queue's head, count and depth describe the positions linked from it,
    /// each position in one queue with a non-zero amount, and at most one of the two queues holds
    /// positions.
    fn check_valid(&self) -> Result<(), String> {
        for token in &self.tokens {
            if token.listed && token.scaling.is_zero() {
                return Err(format!("{} is listed with no scaling factor", token.address));
            }
        }
        if self
            .tokens
            .iter()
            .any(|t| t.pool_id != 0) !=
            self.spoke.is_some()
        {
            return Err("the spoke pool does not match the assets' pools".to_string());
        }
        let mut seen = BTreeSet::new();
        for (q, queue) in self.queues.iter().enumerate() {
            let (mut count, mut depth, mut current) = (U256::ZERO, U256::ZERO, queue.head);
            while current != 0 {
                if !seen.insert(current) {
                    return Err(format!("position {current} is linked twice"));
                }
                let position = self
                    .positions
                    .get(&current)
                    .ok_or_else(|| format!("queue {q} links missing position {current}"))?;
                if position.amount.is_zero() {
                    return Err(format!("position {current} is empty"));
                }
                count += U256::from(1u8);
                depth += position.amount;
                current = position.next;
            }
            if count != queue.count || depth != queue.depth {
                return Err(format!(
                    "queue {q} holds {count} positions of {depth} units, but records {} of {}",
                    queue.count, queue.depth
                ));
            }
        }
        // A position is queued only after the swap drained the opposite line.
        if self.queues.iter().all(|q| q.head != 0) {
            return Err("both directed queues hold positions".to_string());
        }
        if seen.len() != self.positions.len() {
            return Err("a position is in no queue".to_string());
        }
        Ok(())
    }

    /// Around one unit of the offered token, where quoting turns from an error into one unit out
    /// and where the sub-unit dust starts.
    fn amounts(&self, sell_token: &Bytes, _buy_token: &Bytes) -> Vec<BigUint> {
        let Some(asset) = self
            .tokens
            .iter()
            .find(|t| t.address == *sell_token)
        else {
            return Vec::new();
        };
        let one = asset.scaling;
        if one.is_zero() {
            return Vec::new();
        }
        let mut amounts = vec![one, one + U256::from(1u8), one * U256::from(2u8) - U256::from(1u8)];
        amounts.push(one - U256::from(1u8));
        amounts
            .into_iter()
            .map(u256_to_biguint)
            .collect()
    }
}

#[cfg(feature = "proptest")]
mod cases {
    use std::{collections::BTreeMap, fmt::Debug};

    use alloy::primitives::{Address, U256};
    use tycho_common::{
        models::{token::Token, Chain},
        Bytes,
    };

    use super::super::state::{Asset, DollarStoreState, FeedRound, Position, Queue, Spoke};
    use crate::evm::protocol::checkable::generator::{
        proptest::prelude::*, AnyUint, Case, Domain, DomainExt, SetOf, StateCases,
    };

    const NOW: u64 = 1_800_000_000;

    /// A fixed set of values: all of them are corners.
    #[derive(Debug, Clone)]
    struct OneOf<T>(Vec<T>);

    impl<T: Clone + Debug + 'static> Domain for OneOf<T> {
        type Value = T;

        fn corners(&self) -> Vec<T> {
            self.0.clone()
        }

        fn random(&self) -> impl Strategy<Value = T> {
            prop::sample::select(self.0.clone())
        }
    }

    /// A domain whose random values come from `D`, with only `corners` swept every time: the
    /// product of every part's corners would be thousands of pairs.
    #[derive(Debug, Clone)]
    struct Corners<D: Domain>(D, Vec<D::Value>);

    impl<D: Domain> Domain for Corners<D> {
        type Value = D::Value;

        fn corners(&self) -> Vec<D::Value> {
            self.1.clone()
        }

        fn random(&self) -> impl Strategy<Value = D::Value> {
            self.0.random()
        }
    }

    /// The pools of token 0 and token 1: hub-hub, hub-spoke and spoke-hub.
    const LAYOUTS: [(u16, u16); 3] = [(0, 0), (0, 1), (1, 0)];

    /// Decimals of token 0 and token 1, one of them 6, as in every pair listed today (only USDS
    /// has more). With both above 6, `quote_at_most_spot_after` fails: an input that is not
    /// whole units buys only its whole units, and the sub-unit dust the store leaves with the
    /// caller is larger than the one-wei rounding the property allows on such an output.
    const DECIMALS: [(u8, u8); 4] = [(6, 6), (6, 18), (18, 6), (8, 6)];

    /// A gate that refuses one direction or both, or none.
    #[derive(Debug, Clone, Copy)]
    enum Gate {
        None,
        StorePaused,
        Token0DepositPaused,
        Token1FeedStale,
        SpokeWindingDown,
    }

    fn token(index: u8, decimals: u8) -> Token {
        Token::new(
            &Bytes::from(Address::with_last_byte(index + 1).as_slice()),
            &format!("T{index}"),
            u32::from(decimals),
            0,
            &[Some(100_000)],
            Chain::Ethereum,
            100,
        )
    }

    fn asset(token: &Token, pool_id: u16, reserve: u64) -> Asset {
        Asset {
            address: token.address.clone(),
            pool_id,
            scaling: U256::from(10u8).pow(U256::from(token.decimals - 6)),
            listed: true,
            deposit_paused: false,
            reserve: U256::from(reserve),
            feed: Some(FeedRound {
                round_id: U256::from(7u8),
                answer: U256::from(100_000_000u64),
                updated_at: U256::from(NOW - 60),
                answered_in_round: U256::from(7u8),
                decimals: U256::from(8u8),
            }),
        }
    }

    /// Links `amounts` (zeros dropped: the store queues none) into a queue, with ids from
    /// `next_id`.
    fn queue(amounts: &[u64], next_id: &mut u64, positions: &mut BTreeMap<u64, Position>) -> Queue {
        let amounts: Vec<u64> = amounts
            .iter()
            .copied()
            .filter(|a| *a != 0)
            .collect();
        let ids: Vec<u64> = (0..amounts.len() as u64)
            .map(|i| *next_id + i)
            .collect();
        *next_id += amounts.len() as u64;
        for (i, (&id, &amount)) in ids.iter().zip(&amounts).enumerate() {
            let next = ids.get(i + 1).copied().unwrap_or(0);
            positions.insert(id, Position { amount: U256::from(amount), next });
        }
        Queue {
            head: ids.first().copied().unwrap_or(0),
            count: U256::from(ids.len()),
            depth: amounts
                .iter()
                .map(|a| U256::from(*a))
                .sum(),
        }
    }

    impl StateCases for DollarStoreState {
        type Tokens = [Token; 2];

        /// Reserves and the spoke's DLRS reserve anywhere in u64 units, the minimum DLRS reserve
        /// below, at or above it, and queues of any positions in both directions.
        fn cases() -> impl Domain<Value = Case<Self, Self::Tokens>> {
            let gates = OneOf(vec![
                Gate::None,
                Gate::StorePaused,
                Gate::Token0DepositPaused,
                Gate::Token1FeedStale,
                Gate::SpokeWindingDown,
            ]);
            // Swept: every layout and gate, an 18-decimal token on either side, each reserve
            // empty or full, and a spoke whose DLRS reserve is half or none above its minimum.
            let decimals = Corners(OneOf(DECIMALS.to_vec()), vec![DECIMALS[1], DECIMALS[2]]);
            let reserve = || Corners(AnyUint::<64, 1>, vec![U64::ZERO, U64::MAX]);
            let dlrs = Corners(
                (AnyUint::<64, 1>, OneOf(vec![0u8, 1, 2])),
                vec![(U64::MAX, 0), (U64::MAX, 2)],
            );
            (
                (OneOf(LAYOUTS.to_vec()), decimals, gates),
                (reserve(), reserve()),
                dlrs,
                (SetOf(AnyUint::<64, 1>), SetOf(AnyUint::<64, 1>)),
            )
                .map(
                    |((layout, decimals, gate), reserves, (dlrs, min_kind), queues)| {
                        let tokens = [token(0, decimals.0), token(1, decimals.1)];
                        let dlrs = dlrs.to::<u64>();
                        // Below, at, or above the DLRS reserve.
                        let min_dlrs = match min_kind {
                            0 => dlrs / 2,
                            1 => dlrs,
                            _ => dlrs.saturating_add(1),
                        };
                        let mut positions = BTreeMap::new();
                        let mut next_id = 1;
                        let amounts = |set: &Vec<_>| {
                            set.iter()
                                .map(|a: &U64| a.to::<u64>())
                                .collect::<Vec<_>>()
                        };
                        // At most one side holds positions, as on chain.
                        let q0 = queue(&amounts(&queues.0), &mut next_id, &mut positions);
                        let q1 = if q0.head == 0 {
                            queue(&amounts(&queues.1), &mut next_id, &mut positions)
                        } else {
                            Queue::default()
                        };
                        let mut state = DollarStoreState {
                            component_id: "pair".to_string(),
                            tokens: [
                                asset(&tokens[0], layout.0, reserves.0.to::<u64>()),
                                asset(&tokens[1], layout.1, reserves.1.to::<u64>()),
                            ],
                            store_paused: false,
                            paused: false,
                            hub_paused: false,
                            spoke: (layout != (0, 0)).then(|| Spoke {
                                paused: false,
                                status: 0,
                                dlrs_reserve: U256::from(dlrs),
                                min_dlrs_reserve: U256::from(min_dlrs),
                            }),
                            peg_tolerance: U256::from(50u8),
                            max_staleness: U256::from(90_000u32),
                            impl_reviewed: true,
                            queues: [q0, q1],
                            positions,
                            timestamp: NOW,
                        };
                        match gate {
                            Gate::None => {}
                            Gate::StorePaused => state.store_paused = true,
                            Gate::Token0DepositPaused => state.tokens[0].deposit_paused = true,
                            Gate::Token1FeedStale => {
                                if let Some(feed) = state.tokens[1].feed.as_mut() {
                                    feed.updated_at = U256::from(NOW - 90_001);
                                }
                            }
                            Gate::SpokeWindingDown => {
                                if let Some(spoke) = state.spoke.as_mut() {
                                    spoke.status = 1;
                                }
                            }
                        }
                        Case { state, tokens }
                    },
                )
        }
    }

    type U64 = alloy::primitives::Uint<64, 1>;
}
