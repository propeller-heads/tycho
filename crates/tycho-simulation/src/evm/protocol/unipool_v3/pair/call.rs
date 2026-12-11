// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
use super::{
    state::{Side, State, Token},
    Result, U256,
};

/// A call in progress: the receiver of every function that reads or writes the pair's storage.
///
/// `IUniPoolPairCore.Storage storage s` is [`Call::s`] (its transient storage in `s.tx`), a
/// `TokenStorage storage` parameter a [`Side`], `block.timestamp` is [`Call::now`].
#[derive(Debug)]
pub(in crate::evm::protocol::unipool_v3) struct Call<'a> {
    pub(super) s: &'a mut State,
    pub(super) now: u64,
}

impl Call<'_> {
    pub(in crate::evm::protocol::unipool_v3) fn token(&self, side: Side) -> &Token {
        self.s.token(side)
    }
}

impl State {
    /// Runs `f` as one call at `now`: its value and the state it leaves, or its revert.
    pub(in crate::evm::protocol::unipool_v3) fn call<T>(
        &self,
        now: u64,
        f: impl FnOnce(&mut Call<'_>) -> Result<T>,
    ) -> Result<(T, Self)> {
        let mut post = self.clone();
        let value = f(&mut Call { s: &mut post, now })?;
        Ok((value, post))
    }
}

/// A storage integer narrower than 256 bits, widened to the `uint256` Solidity computes it in.
pub(super) fn word(v: impl Into<u64>) -> U256 {
    U256::from(v.into())
}
