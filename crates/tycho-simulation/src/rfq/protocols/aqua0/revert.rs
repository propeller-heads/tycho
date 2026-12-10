//! Names the cause of a failed Aqua0 fill from the transaction's revert data.

use alloy::{
    primitives::{Address, Bytes, FixedBytes},
    sol,
    sol_types::{sol_data, Revert, SolError, SolInterface, SolType},
};

sol! {
    /// Uniswap V4 wraps a hook's revert in this.
    #[derive(Debug, PartialEq, Eq)]
    error WrappedError(address target, bytes4 selector, bytes reason, bytes details);

    /// Every error a fill through Aqua0's hook can end with: the hook's own, those of the asset
    /// vaults it settles through in `afterSwap`, and those of the libraries both use.
    #[derive(Debug, PartialEq, Eq)]
    interface Aqua0Hook {
        error EnforcedPause();
        error UnsignedSwap();
        error InvalidSignature();
        error JitPositionPaused();
        error JitSwapMismatch();
        error JitExecutorMismatch(address sender, address executor);
        error ClassNotPool(bytes32 poolId, uint256 classId);
        error ExpiredDeadline(uint256 deadline, uint256 timestamp);
        error ECDSAInvalidSignature();
        error ECDSAInvalidSignatureLength(uint256 length);
        error ECDSAInvalidSignatureS(bytes32 s);
        error NonceUsed(uint256 nonce);
        error NoRanges();
        error TooManyRanges(uint256 provided, uint256 max);
        error DrawsNotSorted(address lp, uint8 position);
        error TokenHasNoVault(address token);
        error RangeNotCommitted(uint256 strategyId, address lp, uint8 position);
        error RangeNotSingleSided(address lp, uint8 position);
        error PositionNotOnOutputSide(address lp, uint8 position);
        error PositionOverdrawn(address lp, uint8 position);
        error FillOutsideItsPositions(uint160 sqrtPriceX96);
        error RanOutOfBacking(uint256 strategyId, uint256 shortfall);
        error InsufficientSharedIdle(uint256 requested, uint256 available);
        error TooManyDraws(uint256 count, uint256 max);
        error ClassNotRegistered(uint256 classId);
        error ClassIsPaused(uint256 classId);
        error StrategyVenueBound(uint256 strategyId, address venue);
        error AccessControlUnauthorizedAccount(address account, bytes32 role);
        error ReentrancyGuardReentrantCall();
        error NotPoolManager();
        error ZeroAmount();
        error ZeroAddress();
        error SafeERC20FailedOperation(address token);
        error InvalidTick(int24 tick);
    }
}

pub use Aqua0Hook::Aqua0HookErrors;

/// The hook's `beforeSwap` selector, as `WrappedError` names it.
pub const BEFORE_SWAP: [u8; 4] = [0x57, 0x5e, 0x24, 0xb4];
/// The hook's `afterSwap` selector, as `WrappedError` names it.
pub const AFTER_SWAP: [u8; 4] = [0xb4, 0x7b, 0x2f, 0xb1];

/// The most layers of `Error(string)` and `WrappedError` looked through.
const MAX_LAYERS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Aqua0Revert {
    /// The hook or a vault it settles through refused the fill. `callback` is `BEFORE_SWAP` or
    /// `AFTER_SWAP`, or zero when the data was the bare error.
    Hook { callback: FixedBytes<4>, error: Aqua0HookErrors },
    /// An `Error(string)` with a text reason, such as a token's revert inside the fill. `callback`
    /// is set as for `Hook` when the reason came from inside the hook, and is zero otherwise.
    Reason { callback: FixedBytes<4>, reason: String },
    /// Anything else, unwrapped as far as it goes.
    Other { data: Bytes },
}

/// Looks through `Error(string)` and `WrappedError`, in any order and up to four layers, and names
/// the Aqua0 error inside. `hook` is the Aqua0 hook of the market that was filled, its component's
/// `hooks` attribute.
///
/// A `WrappedError` from any other target is not Aqua0's and comes back as `Other`. So do errors
/// that the router or other contracts can raise themselves (the OpenZeppelin and Uniswap V4
/// library errors, and `InvalidSignature`, which Permit2 also defines), unless they come from
/// inside a `WrappedError` from `hook`.
pub fn decode_revert(data: &[u8], hook: Address) -> Aqua0Revert {
    let mut current = Bytes::copy_from_slice(data);
    let mut callback = FixedBytes::ZERO;
    let mut from_hook = false;
    let mut last_was_string = false;
    for _ in 0..MAX_LAYERS {
        if current.starts_with(&Revert::SELECTOR) {
            // The V4 executor puts the pool manager's raw revert bytes in an `Error(string)`, so
            // read the string as `bytes`, which is encoded the same way.
            let Ok((inner,)) = <(sol_data::Bytes,)>::abi_decode_params(&current[4..]) else {
                break;
            };
            current = inner;
            last_was_string = true;
        } else if let Ok(wrapped) = WrappedError::abi_decode(&current) {
            if wrapped.target != hook {
                return Aqua0Revert::Other { data: current };
            }
            callback = wrapped.selector;
            from_hook = true;
            current = wrapped.reason;
            last_was_string = false;
        } else {
            break;
        }
    }
    if let Ok(error) = Aqua0HookErrors::abi_decode(&current) {
        if from_hook || !shared(&error) {
            return Aqua0Revert::Hook { callback, error };
        }
        return Aqua0Revert::Other { data: current };
    }
    if last_was_string {
        if let Some(reason) = text(&current) {
            return Aqua0Revert::Reason { callback, reason };
        }
    }
    Aqua0Revert::Other { data: current }
}

/// Errors that contracts other than Aqua0's also raise, so a bare one is not Aqua0's.
fn shared(error: &Aqua0HookErrors) -> bool {
    use Aqua0HookErrors as E;
    matches!(
        error,
        E::EnforcedPause(_) |
            E::ReentrancyGuardReentrantCall(_) |
            E::SafeERC20FailedOperation(_) |
            E::AccessControlUnauthorizedAccount(_) |
            E::ECDSAInvalidSignature(_) |
            E::ECDSAInvalidSignatureLength(_) |
            E::ECDSAInvalidSignatureS(_) |
            E::InvalidSignature(_) |
            E::NotPoolManager(_) |
            E::InvalidTick(_) |
            E::ZeroAmount(_) |
            E::ZeroAddress(_)
    )
}

/// `data` as a reason string, if it is printable UTF-8.
fn text(data: &[u8]) -> Option<String> {
    let reason = std::str::from_utf8(data).ok()?;
    (!reason.is_empty() && !reason.chars().any(char::is_control)).then(|| reason.to_string())
}

impl Aqua0Revert {
    /// A plain cause a solver can act on.
    pub fn cause(&self) -> &'static str {
        use Aqua0HookErrors as E;
        match self {
            Self::Hook { error, .. } => match error {
                E::ExpiredDeadline(_) => "quote expired",
                E::NonceUsed(_) => "quote already used",
                E::JitExecutorMismatch(_) => "swap sent through a router the quote does not name",
                E::JitSwapMismatch(_) => {
                    "swap differs from the quote (input amount, direction or price limit)"
                }
                E::PositionNotOnOutputSide(_) | E::RangeNotSingleSided(_) => {
                    "pool moved since the quote: a fill it was not priced past landed first"
                }
                E::PositionOverdrawn(_) => "backing used, or the pool moved, since the quote",
                E::RanOutOfBacking(_) | E::InsufficientSharedIdle(_) => {
                    "backing used since the quote"
                }
                E::RangeNotCommitted(_) => "LP changed its range since the quote",
                E::EnforcedPause(_) | E::JitPositionPaused(_) | E::ClassIsPaused(_) => "paused",
                E::UnsignedSwap(_) => "no Aqua0 quote in the hook data",
                E::InvalidSignature(_) |
                E::ECDSAInvalidSignature(_) |
                E::ECDSAInvalidSignatureLength(_) |
                E::ECDSAInvalidSignatureS(_) |
                E::ClassNotPool(_) |
                E::NoRanges(_) |
                E::TooManyRanges(_) |
                E::DrawsNotSorted(_) |
                E::InvalidTick(_) => "quote is malformed or not signed by Aqua0",
                E::TokenHasNoVault(_) |
                E::TooManyDraws(_) |
                E::ClassNotRegistered(_) |
                E::StrategyVenueBound(_) |
                E::AccessControlUnauthorizedAccount(_) => "Aqua0 market misconfigured",
                E::FillOutsideItsPositions(_) |
                E::ReentrancyGuardReentrantCall(_) |
                E::NotPoolManager(_) |
                E::ZeroAmount(_) |
                E::ZeroAddress(_) |
                E::SafeERC20FailedOperation(_) => "fill refused by the hook",
            },
            Self::Reason { .. } => "reverted with a reason string",
            Self::Other { .. } => "not an Aqua0 hook error",
        }
    }

    /// The error's name, for example `PositionNotOnOutputSide`, or `None` when it is not one of
    /// Aqua0's.
    pub fn name(&self) -> Option<&'static str> {
        match self {
            Self::Hook { error, .. } => Aqua0HookErrors::name_by_selector(error.selector()),
            Self::Reason { .. } | Self::Other { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use alloy::{
        hex,
        primitives::{address, b256, Address, U160, U256},
    };
    use rstest::rstest;

    use super::{Aqua0Hook as H, *};

    const HOOK: Address = address!("90a99a9c0B2Fe748e6600dc4A9A8b814292428C0");
    const LP: Address = address!("9b080ef51af94d120ce7b23b9a375bc7b0f8a044");

    /// `PositionNotOnOutputSide` from the hook's `beforeSwap`, on an Arbitrum fork at block
    /// 527056494.
    const POSITION_NOT_ON_OUTPUT_SIDE: [u8; 68] = hex!(
        "fbeb6447"
        "0000000000000000000000009b080ef51af94d120ce7b23b9a375bc7b0f8a044"
        "0000000000000000000000000000000000000000000000000000000000000000"
    );

    /// The same error inside `WrappedError` inside `Error(string)`, rebuilt from v4-core's
    /// `CustomRevert` and Tycho's `UniswapV4Executor` and checked with `cast`.
    const ROUTER_POSITION_NOT_ON_OUTPUT_SIDE: &str = "0x08c379a00000000000000000000000000000000000000000000000000000000000000020000000000000000000000000000000000000000000000000000000000000014490bfb86500000000000000000000000090a99a9c0b2fe748e6600dc4a9a8b814292428c0575e24b400000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000008000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000000044fbeb64470000000000000000000000009b080ef51af94d120ce7b23b9a375bc7b0f8a0440000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000004a9e35b2f0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000";

    /// Router revert data captured through Tycho Router V3, the V4 executor and Aqua0's live hook
    /// on an Arbitrum fork at block 527174560, from binding quotes Aqua0 signed for that router
    /// (never sent on chain): a same-direction quote that lands after a fill it was not priced
    /// past.
    const ROUTER_RANGE_NOT_SINGLE_SIDED: &[u8] = &hex!(
        "08c379a0"
        "0000000000000000000000000000000000000000000000000000000000000020"
        "0000000000000000000000000000000000000000000000000000000000000144"
        "90bfb86500000000000000000000000090a99a9c0b2fe748e6600dc4a9a8b814"
        "292428c0575e24b4000000000000000000000000000000000000000000000000"
        "0000000000000000000000000000000000000000000000000000000000000000"
        "0000008000000000000000000000000000000000000000000000000000000000"
        "0000010000000000000000000000000000000000000000000000000000000000"
        "000000441a0fc9ca0000000000000000000000009b080ef51af94d120ce7b23b"
        "9a375bc7b0f8a044000000000000000000000000000000000000000000000000"
        "0000000000000000000000000000000000000000000000000000000000000000"
        "0000000000000000000000000000000000000000000000000000000000000000"
        "00000004a9e35b2f000000000000000000000000000000000000000000000000"
        "0000000000000000000000000000000000000000000000000000000000000000"
    );

    /// As above: an opposite-direction quote that lands after a fill it was signed before.
    const ROUTER_POSITION_OVERDRAWN: &[u8] = &hex!(
        "08c379a0"
        "0000000000000000000000000000000000000000000000000000000000000020"
        "0000000000000000000000000000000000000000000000000000000000000144"
        "90bfb86500000000000000000000000090a99a9c0b2fe748e6600dc4a9a8b814"
        "292428c0575e24b4000000000000000000000000000000000000000000000000"
        "0000000000000000000000000000000000000000000000000000000000000000"
        "0000008000000000000000000000000000000000000000000000000000000000"
        "0000010000000000000000000000000000000000000000000000000000000000"
        "000000449da847190000000000000000000000009b080ef51af94d120ce7b23b"
        "9a375bc7b0f8a044000000000000000000000000000000000000000000000000"
        "0000000000000000000000000000000000000000000000000000000000000000"
        "0000000000000000000000000000000000000000000000000000000000000000"
        "00000004a9e35b2f000000000000000000000000000000000000000000000000"
        "0000000000000000000000000000000000000000000000000000000000000000"
    );

    /// As above: the first quote's calldata sent a second time.
    const ROUTER_NONCE_USED: &[u8] = &hex!(
        "08c379a0"
        "0000000000000000000000000000000000000000000000000000000000000020"
        "0000000000000000000000000000000000000000000000000000000000000124"
        "90bfb86500000000000000000000000090a99a9c0b2fe748e6600dc4a9a8b814"
        "292428c0575e24b4000000000000000000000000000000000000000000000000"
        "0000000000000000000000000000000000000000000000000000000000000000"
        "0000008000000000000000000000000000000000000000000000000000000000"
        "000000e000000000000000000000000000000000000000000000000000000000"
        "000000241be5cb2ffce4fd4e4aae79729e35ac069c00b8c5b0f8dc9a7a286b42"
        "6ff59708c49ea855000000000000000000000000000000000000000000000000"
        "0000000000000000000000000000000000000000000000000000000000000000"
        "00000004a9e35b2f000000000000000000000000000000000000000000000000"
        "0000000000000000000000000000000000000000000000000000000000000000"
    );

    /// Captured the same way on a fork of a later block, from a test run whose hook data was a
    /// placeholder rather than an Aqua0 quote.
    const ROUTER_UNSIGNED_SWAP: &[u8] = &hex!(
        "08c379a0"
        "0000000000000000000000000000000000000000000000000000000000000020"
        "0000000000000000000000000000000000000000000000000000000000000104"
        "90bfb86500000000000000000000000090a99a9c0b2fe748e6600dc4a9a8b814"
        "292428c0575e24b4000000000000000000000000000000000000000000000000"
        "0000000000000000000000000000000000000000000000000000000000000000"
        "0000008000000000000000000000000000000000000000000000000000000000"
        "000000c000000000000000000000000000000000000000000000000000000000"
        "00000004fbdd5f9b000000000000000000000000000000000000000000000000"
        "0000000000000000000000000000000000000000000000000000000000000000"
        "00000004a9e35b2f000000000000000000000000000000000000000000000000"
        "0000000000000000000000000000000000000000000000000000000000000000"
    );

    fn expected() -> Aqua0HookErrors {
        Aqua0HookErrors::PositionNotOnOutputSide(H::PositionNotOnOutputSide { lp: LP, position: 0 })
    }

    /// `inner` the way the router returns it: in the pool manager's `WrappedError`, inside the
    /// executor's `Error(string)`.
    fn wrap(callback: [u8; 4], inner: &[u8]) -> Vec<u8> {
        let wrapped = WrappedError {
            target: HOOK,
            selector: callback.into(),
            reason: inner.to_vec().into(),
            details: hex!("a9e35b2f").to_vec().into(),
        }
        .abi_encode();
        let mut outer = Revert::SELECTOR.to_vec();
        outer.extend(<(sol_data::Bytes,)>::abi_encode_params(&(Bytes::from(wrapped),)));
        outer
    }

    #[test]
    fn the_wrapped_error_selector_is_uniswaps() {
        assert_eq!(WrappedError::SELECTOR, hex!("90bfb865"));
    }

    /// The nonce in the captured `NonceUsed` router revert.
    fn captured_nonce() -> U256 {
        U256::from_be_slice(&hex!(
            "fce4fd4e4aae79729e35ac069c00b8c5b0f8dc9a7a286b426ff59708c49ea855"
        ))
    }

    /// The router revert captured for an error, where there is one; each comes from `beforeSwap`
    /// with the arguments `every_error` gives that error.
    fn router_revert(name: &str) -> Option<Vec<u8>> {
        match name {
            "PositionNotOnOutputSide" => {
                Some(hex::decode(ROUTER_POSITION_NOT_ON_OUTPUT_SIDE).unwrap())
            }
            "RangeNotSingleSided" => Some(ROUTER_RANGE_NOT_SINGLE_SIDED.to_vec()),
            "PositionOverdrawn" => Some(ROUTER_POSITION_OVERDRAWN.to_vec()),
            "NonceUsed" => Some(ROUTER_NONCE_USED.to_vec()),
            "UnsignedSwap" => Some(ROUTER_UNSIGNED_SWAP.to_vec()),
            _ => None,
        }
    }

    /// Bare, other contracts also raise the error, so it is not Aqua0's.
    const SHARED: bool = true;
    /// Bare, only Aqua0 raises the error.
    const OWN: bool = false;

    /// One value per error, with the selector the README lists for it and whether it is shared.
    fn every_error() -> Vec<(&'static str, [u8; 4], bool, Aqua0HookErrors)> {
        use Aqua0HookErrors as E;
        let n = U256::from(7u64);
        let b = b256!("1111111111111111111111111111111111111111111111111111111111111111");
        let other = address!("1b82e8c16ce8e17535c9b6b8ad107f61b0b192b5");
        vec![
            ("EnforcedPause", hex!("d93c0665"), SHARED, E::EnforcedPause(H::EnforcedPause {})),
            ("UnsignedSwap", hex!("fbdd5f9b"), OWN, E::UnsignedSwap(H::UnsignedSwap {})),
            (
                "InvalidSignature",
                hex!("8baa579f"),
                SHARED,
                E::InvalidSignature(H::InvalidSignature {}),
            ),
            (
                "JitPositionPaused",
                hex!("3c853ab7"),
                OWN,
                E::JitPositionPaused(H::JitPositionPaused {}),
            ),
            ("JitSwapMismatch", hex!("2ecbaf3f"), OWN, E::JitSwapMismatch(H::JitSwapMismatch {})),
            (
                "JitExecutorMismatch",
                hex!("a2f78b35"),
                OWN,
                E::JitExecutorMismatch(H::JitExecutorMismatch { sender: other, executor: HOOK }),
            ),
            (
                "ClassNotPool",
                hex!("a1380257"),
                OWN,
                E::ClassNotPool(H::ClassNotPool { poolId: b, classId: n }),
            ),
            (
                "ExpiredDeadline",
                hex!("c1f738dc"),
                OWN,
                E::ExpiredDeadline(H::ExpiredDeadline { deadline: n, timestamp: n + U256::ONE }),
            ),
            (
                "ECDSAInvalidSignature",
                hex!("f645eedf"),
                SHARED,
                E::ECDSAInvalidSignature(H::ECDSAInvalidSignature {}),
            ),
            (
                "ECDSAInvalidSignatureLength",
                hex!("fce698f7"),
                SHARED,
                E::ECDSAInvalidSignatureLength(H::ECDSAInvalidSignatureLength { length: n }),
            ),
            (
                "ECDSAInvalidSignatureS",
                hex!("d78bce0c"),
                SHARED,
                E::ECDSAInvalidSignatureS(H::ECDSAInvalidSignatureS { s: b }),
            ),
            (
                "NonceUsed",
                hex!("1be5cb2f"),
                OWN,
                E::NonceUsed(H::NonceUsed { nonce: captured_nonce() }),
            ),
            ("NoRanges", hex!("6a05e465"), OWN, E::NoRanges(H::NoRanges {})),
            (
                "TooManyRanges",
                hex!("34f94fea"),
                OWN,
                E::TooManyRanges(H::TooManyRanges { provided: n, max: U256::from(4u64) }),
            ),
            (
                "DrawsNotSorted",
                hex!("a2e9ebdb"),
                OWN,
                E::DrawsNotSorted(H::DrawsNotSorted { lp: LP, position: 1 }),
            ),
            (
                "TokenHasNoVault",
                hex!("0a057e82"),
                OWN,
                E::TokenHasNoVault(H::TokenHasNoVault { token: other }),
            ),
            (
                "RangeNotCommitted",
                hex!("8f9dff3c"),
                OWN,
                E::RangeNotCommitted(H::RangeNotCommitted { strategyId: n, lp: LP, position: 2 }),
            ),
            (
                "RangeNotSingleSided",
                hex!("1a0fc9ca"),
                OWN,
                E::RangeNotSingleSided(H::RangeNotSingleSided { lp: LP, position: 0 }),
            ),
            ("PositionNotOnOutputSide", hex!("fbeb6447"), OWN, expected()),
            (
                "PositionOverdrawn",
                hex!("9da84719"),
                OWN,
                E::PositionOverdrawn(H::PositionOverdrawn { lp: LP, position: 0 }),
            ),
            (
                "FillOutsideItsPositions",
                hex!("8bf35716"),
                OWN,
                E::FillOutsideItsPositions(H::FillOutsideItsPositions {
                    sqrtPriceX96: U160::from(1u64) << 96,
                }),
            ),
            (
                "RanOutOfBacking",
                hex!("dc7c66a9"),
                OWN,
                E::RanOutOfBacking(H::RanOutOfBacking { strategyId: n, shortfall: n }),
            ),
            (
                "InsufficientSharedIdle",
                hex!("0135bcdc"),
                OWN,
                E::InsufficientSharedIdle(H::InsufficientSharedIdle {
                    requested: n,
                    available: U256::ZERO,
                }),
            ),
            (
                "TooManyDraws",
                hex!("92fde8f4"),
                OWN,
                E::TooManyDraws(H::TooManyDraws { count: n, max: U256::from(4u64) }),
            ),
            (
                "ClassNotRegistered",
                hex!("f1f99109"),
                OWN,
                E::ClassNotRegistered(H::ClassNotRegistered { classId: n }),
            ),
            (
                "ClassIsPaused",
                hex!("919a8006"),
                OWN,
                E::ClassIsPaused(H::ClassIsPaused { classId: n }),
            ),
            (
                "StrategyVenueBound",
                hex!("7dd3ea88"),
                OWN,
                E::StrategyVenueBound(H::StrategyVenueBound { strategyId: n, venue: other }),
            ),
            (
                "AccessControlUnauthorizedAccount",
                hex!("e2517d3f"),
                SHARED,
                E::AccessControlUnauthorizedAccount(H::AccessControlUnauthorizedAccount {
                    account: HOOK,
                    role: b,
                }),
            ),
            (
                "ReentrancyGuardReentrantCall",
                hex!("3ee5aeb5"),
                SHARED,
                E::ReentrancyGuardReentrantCall(H::ReentrancyGuardReentrantCall {}),
            ),
            ("NotPoolManager", hex!("ae18210a"), SHARED, E::NotPoolManager(H::NotPoolManager {})),
            ("ZeroAmount", hex!("1f2a2005"), SHARED, E::ZeroAmount(H::ZeroAmount {})),
            ("ZeroAddress", hex!("d92e233d"), SHARED, E::ZeroAddress(H::ZeroAddress {})),
            (
                "SafeERC20FailedOperation",
                hex!("5274afe7"),
                SHARED,
                E::SafeERC20FailedOperation(H::SafeERC20FailedOperation { token: other }),
            ),
            (
                "InvalidTick",
                hex!("8b86327a"),
                SHARED,
                E::InvalidTick(H::InvalidTick { tick: alloy::primitives::aliases::I24::MAX }),
            ),
        ]
    }

    /// Every error the decoder knows: its selector and README row, its decoding from inside the
    /// router's wrappers for both callbacks and bare, and the captured router revert where there
    /// is one. The README lists nothing else. Bare, a shared error is not Aqua0's: the router's own
    /// pause, reentrancy guard and token transfers raise the same OpenZeppelin errors, and other
    /// protocols in a route raise the signature, pool manager, tick and zero-value ones.
    #[test]
    fn every_error_decodes_and_is_in_the_readme() {
        assert_eq!(
            hex::decode(ROUTER_POSITION_NOT_ON_OUTPUT_SIDE).unwrap(),
            wrap(BEFORE_SWAP, &POSITION_NOT_ON_OUTPUT_SIDE),
            "wrap builds what the router returns"
        );
        let rows: Vec<&str> = include_str!("README.md")
            .lines()
            .filter(|line| line.starts_with("| `"))
            .collect();
        assert_eq!(rows.len(), Aqua0HookErrors::SIGNATURES.len(), "README lists other errors");
        let errors = every_error();
        assert_eq!(errors.len(), Aqua0HookErrors::SELECTORS.len(), "one test value per error");
        let mut captured = 0;
        for (name, selector, shared, error) in errors {
            assert_eq!(error.selector(), selector, "{name} selector");
            let signature = Aqua0HookErrors::SELECTORS
                .iter()
                .zip(Aqua0HookErrors::SIGNATURES)
                .find(|(known, _)| **known == selector)
                .map(|(_, signature)| *signature)
                .unwrap();
            let row = format!("| `{signature}` | `0x{}` |", hex::encode(selector));
            assert!(
                rows.iter()
                    .any(|line| line.starts_with(&row)),
                "README misses {row}"
            );

            let inner = error.abi_encode();
            for callback in [BEFORE_SWAP, AFTER_SWAP] {
                let decoded = decode_revert(&wrap(callback, &inner), HOOK);
                assert_eq!(decoded.name(), Some(name));
                assert_eq!(
                    decoded,
                    Aqua0Revert::Hook { callback: callback.into(), error: error.clone() },
                    "{name}"
                );
            }
            if let Some(data) = router_revert(name) {
                captured += 1;
                assert_eq!(
                    decode_revert(&data, HOOK),
                    Aqua0Revert::Hook { callback: BEFORE_SWAP.into(), error: error.clone() },
                    "{name} router revert"
                );
            }
            let bare = decode_revert(&inner, HOOK);
            if shared {
                assert_eq!(bare, Aqua0Revert::Other { data: inner.into() }, "{name} bare");
                assert_eq!(bare.name(), None, "{name} bare");
            } else {
                assert_eq!(
                    bare,
                    Aqua0Revert::Hook { callback: FixedBytes::ZERO, error },
                    "{name} bare"
                );
            }
        }
        assert_eq!(captured, 5, "every captured router revert is checked");
    }

    #[rstest]
    #[case::unknown_selector(hex!("deadbeef").to_vec())]
    #[case::empty(Vec::new())]
    #[case::panic(hex!("4e487b710000000000000000000000000000000000000000000000000000000000000011").to_vec())]
    #[case::truncated_error_string(hex!("08c379a000").to_vec())]
    fn anything_else_comes_back_as_raw_bytes(#[case] data: Vec<u8>) {
        let decoded = decode_revert(&data, HOOK);
        assert_eq!(decoded, Aqua0Revert::Other { data: data.into() });
        assert_eq!(decoded.name(), None);
        assert_eq!(decoded.cause(), "not an Aqua0 hook error");
    }

    #[test]
    fn an_unknown_error_inside_the_wrappers_is_unwrapped() {
        let inner = hex!("deadbeef");
        assert_eq!(
            decode_revert(&wrap(AFTER_SWAP, &inner), HOOK),
            Aqua0Revert::Other { data: inner.to_vec().into() }
        );
    }

    /// Uniswap V4 wraps every hook's revert, so a `WrappedError` from another pool's hook in the
    /// route is not Aqua0's, even when the error inside is one Aqua0 also raises.
    #[test]
    fn a_wrapped_error_from_another_hook_is_not_aqua0s() {
        let other_hook = LP;
        for inner in [POSITION_NOT_ON_OUTPUT_SIDE.to_vec(), H::EnforcedPause {}.abi_encode()] {
            let Aqua0Revert::Other { data } = decode_revert(&wrap(AFTER_SWAP, &inner), other_hook)
            else {
                panic!("another hook's error decoded as Aqua0's");
            };
            assert!(data.starts_with(&WrappedError::SELECTOR));
        }
    }

    /// A token's `Error(string)` from inside the fill comes back as text, with the callback.
    #[test]
    fn a_reason_string_comes_back_as_text() {
        let reason = "ERC20: transfer amount exceeds balance";
        let token_revert = [
            Revert::SELECTOR.as_slice(),
            &<(sol_data::String,)>::abi_encode_params(&(reason.to_string(),)),
        ]
        .concat();
        let decoded = decode_revert(&wrap(AFTER_SWAP, &token_revert), HOOK);
        assert_eq!(
            decoded,
            Aqua0Revert::Reason { callback: AFTER_SWAP.into(), reason: reason.to_string() }
        );
        assert_eq!(decoded.cause(), "reverted with a reason string");
        assert_eq!(
            decode_revert(&token_revert, HOOK),
            Aqua0Revert::Reason { callback: FixedBytes::ZERO, reason: reason.to_string() }
        );
    }
}
