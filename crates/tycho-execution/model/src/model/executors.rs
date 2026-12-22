//! Executors are modeled as variants of an [Executor] enum.
//! Functions like [Executor::swap] implement each [Executor]'s functionality
//! via pattern matching.
//!
//! While having an executor trait that is implemented by individual executor types
//! would keep each executor's code closer together,
//! it would require passing executors around as trait objects.
//! Trait objects require dynamic dispatch at runtime,
//! which is more costly than a pattern match,
//! prevents compiler optimizations like inlining,
//! and prevents CPU optimizations like branch prediction.
//! Since we want to execute millions of simulations per second,
//! pattern matching over enum variants was chosen.
//! If performance mattered less, trait objects would likely be chosen.
//!
//! <https://github.com/propeller-heads/tycho-indexer/tree/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors>
use serde::Serialize;

use crate::{
    address::Address,
    error::Error,
    log::Log,
    model::{
        dispatcher::_call_handle_callback_on_executor, transfer_manager::TransferType, vault::Vault,
    },
    params::{ParamKey, Params},
    state::State,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, PartialOrd, Ord)]
pub enum Executor {
    // Only executors that give the caller control over the called pool contract were modeled.
    // When a new executor that fulfills these criteria is added, it needs to be modelled here
    // too.
    Curve,
    ERC4626,
    FluidV1,
    MaverickV2,
    Slipstreams,
    UniswapV2,
    UniswapV3,
    NativeWrap,
    /// Also models `AeroBasicExecutor`, which inherits `AerodromeV1Executor` and only changes how
    /// the requested output amount is priced.
    AerodromeV1,
    LiquidityParty,
    LunarBase,
    PropAMM,
    /// The caller names the proxy orderbook and the tokens, which the orderbook's config must
    /// match.
    Hanji,
    /// The caller names the pair, which the executor's factory must have created.
    UniPoolV3,
    TychoSubsidizing,
    /// The caller names the pair, the tokens and the fee; the executor checks the pair is the
    /// factory's CREATE2 address for them.
    DodoAmmV2,
}

/// Return value of [Executor::get_transfer_data]
#[derive(Serialize, Clone)]
pub struct TransferData {
    pub transfer_type: TransferType,
    pub receiver: Address,
    pub token_in: Address,
    pub token_out: Address,
    pub output_to_router: bool,
}

/// Return value of [Executor::get_callback_transfer_data]
pub struct CallbackTransferData {
    pub transfer_type: TransferType,
    pub receiver: Address,
}

impl Executor {
    /// Array containing all [Executor]s.
    pub const VARIANTS: [Executor; 16] = [
        Executor::Curve,
        Executor::ERC4626,
        Executor::FluidV1,
        Executor::MaverickV2,
        Executor::Slipstreams,
        Executor::UniswapV2,
        Executor::UniswapV3,
        Executor::NativeWrap,
        Executor::AerodromeV1,
        Executor::LiquidityParty,
        Executor::LunarBase,
        Executor::PropAMM,
        Executor::Hanji,
        Executor::UniPoolV3,
        Executor::TychoSubsidizing,
        Executor::DodoAmmV2,
    ];

    /// <https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/interfaces/IExecutor.sol#L41>
    pub fn get_transfer_data(
        &self,
        params: &Params,
        _state: &mut State,
        swap_index: u8,
    ) -> Result<TransferData, Error> {
        match self {
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/CurveExecutor.sol#L143
            Self::Curve => {
                let token_in = params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?;
                let token_out = params.request(
                    ParamKey::ProtocolData { swap_index, start: 20, end: 40 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?;

                let transfer_type = if token_in == Address::NativeETH {
                    TransferType::TransferNativeInExecutor
                } else {
                    TransferType::ProtocolWillDebit
                };

                Ok(TransferData {
                    transfer_type,
                    receiver: params.request(
                        ParamKey::ProtocolData { swap_index, start: 40, end: 60 },
                        // trying more variants might find some very obscure bugs
                        // in the future but slows down simulation a lot
                        // and currently is ignored anyway
                        Address::SENDER_CONTROLLED,
                    )?,
                    token_in,
                    token_out,
                    output_to_router: true,
                })
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/ERC4626Executor.sol#L67
            Self::ERC4626 => {
                let token_in = params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?;
                let receiver = params.request(
                    ParamKey::ProtocolData { swap_index, start: 20, end: 40 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?;

                let is_redeem = token_in == receiver;

                let token_out = if is_redeem {
                    params.request(
                        ParamKey::SwapIndexed { prefix: "IERC4626.asset()", swap_index },
                        Address::POSSIBLY_ERC20_AND_NATIVE,
                    )?
                } else {
                    receiver
                };

                Ok(TransferData {
                    transfer_type: TransferType::ProtocolWillDebit,
                    receiver,
                    token_in,
                    token_out,
                    output_to_router: false,
                })
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/FluidV1Executor.sol#L134
            Self::FluidV1 => {
                let is_native_sell = params.request(
                    ParamKey::ProtocolData { swap_index, start: 61, end: 62 },
                    [true, false],
                )?;
                Ok(TransferData {
                    transfer_type: if is_native_sell {
                        TransferType::TransferNativeInExecutor
                    } else {
                        TransferType::None
                    },
                    receiver: Address::Zero,
                    token_in: if is_native_sell {
                        Address::NativeETH
                    } else {
                        params.request(
                            ParamKey::ProtocolData { swap_index, start: 21, end: 41 },
                            Address::POSSIBLY_ERC20_AND_NATIVE,
                        )?
                    },
                    token_out: params.request(
                        ParamKey::ProtocolData { swap_index, start: 41, end: 61 },
                        Address::POSSIBLY_ERC20_AND_NATIVE,
                    )?,
                    output_to_router: false,
                })
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/MaverickV2Executor.sol#L64
            Self::MaverickV2 => Ok(TransferData {
                transfer_type: TransferType::Transfer,
                receiver: params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?,
                token_in: params.request(
                    ParamKey::ProtocolData { swap_index, start: 20, end: 40 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                token_out: params.request(
                    ParamKey::ProtocolData { swap_index, start: 40, end: 60 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                output_to_router: false,
            }),
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/SlipstreamsExecutor.sol#L83
            Self::Slipstreams => Ok(TransferData {
                transfer_type: TransferType::None,
                receiver: Address::Zero,
                token_in: params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                token_out: params.request(
                    ParamKey::ProtocolData { swap_index, start: 20, end: 40 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                output_to_router: false,
            }),
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/UniswapV2Executor.sol#L102
            Self::UniswapV2 => Ok(TransferData {
                transfer_type: TransferType::Transfer,
                receiver: params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?,
                token_in: params.request(
                    ParamKey::ProtocolData { swap_index, start: 20, end: 40 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                token_out: params.request(
                    ParamKey::ProtocolData { swap_index, start: 40, end: 60 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                output_to_router: false,
            }),
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/UniswapV3Executor.sol#L81
            Self::UniswapV3 => Ok(TransferData {
                transfer_type: TransferType::None,
                receiver: Address::Zero,
                token_in: params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                token_out: params.request(
                    ParamKey::ProtocolData { swap_index, start: 20, end: 40 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                output_to_router: false,
            }),
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/NativeWrapExecutor.sol#L77
            Self::NativeWrap => {
                let is_wrapping = params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 1 },
                    [true, false],
                )?;
                Ok(TransferData {
                    transfer_type: if is_wrapping {
                        TransferType::TransferNativeInExecutor
                    } else {
                        TransferType::ProtocolWillDebit
                    },
                    receiver: Address::Router,
                    token_in: if is_wrapping { Address::NativeETH } else { Address::WETH },
                    token_out: if is_wrapping { Address::WETH } else { Address::NativeETH },
                    output_to_router: true,
                })
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/AerodromeV1Executor.sol#L80
            Self::AerodromeV1 => Ok(TransferData {
                transfer_type: TransferType::Transfer,
                receiver: params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?,
                token_in: params.request(
                    ParamKey::ProtocolData { swap_index, start: 20, end: 40 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                token_out: params.request(
                    ParamKey::ProtocolData { swap_index, start: 40, end: 60 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                output_to_router: false,
            }),
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/LiquidityPartyExecutor.sol#L34
            Self::LiquidityParty => Ok(TransferData {
                transfer_type: TransferType::Transfer,
                receiver: params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?,
                token_in: params.request(
                    ParamKey::ProtocolData { swap_index, start: 20, end: 40 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                token_out: params.request(
                    ParamKey::ProtocolData { swap_index, start: 40, end: 60 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                output_to_router: false,
            }),
            // https://github.com/propeller-heads/tycho-indexer/blob/ae386ce3a9decbf8d73dab474e80a3d3785f02ef/crates/tycho-execution/contracts/src/executors/LunarBaseExecutor.sol#L76
            Self::LunarBase => {
                let token_in = params.request(
                    ParamKey::ProtocolData { swap_index, start: 20, end: 40 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?;
                let is_native_sell = token_in == Address::NativeETH;
                Ok(TransferData {
                    transfer_type: if is_native_sell {
                        TransferType::TransferNativeInExecutor
                    } else {
                        TransferType::ProtocolWillDebit
                    },
                    receiver: if is_native_sell {
                        Address::Zero
                    } else {
                        params.request(
                            ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                            // trying more variants might find some very obscure bugs
                            // in the future but slows down simulation a lot
                            // and currently is ignored anyway
                            Address::SENDER_CONTROLLED,
                        )?
                    },
                    token_in,
                    token_out: params.request(
                        ParamKey::ProtocolData { swap_index, start: 40, end: 60 },
                        Address::POSSIBLY_ERC20_AND_NATIVE,
                    )?,
                    output_to_router: false,
                })
            }
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/PropAMMExecutor.sol
            Self::PropAMM => Ok(TransferData {
                transfer_type: TransferType::Transfer,
                receiver: params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?,
                token_in: params.request(
                    ParamKey::ProtocolData { swap_index, start: 20, end: 40 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                token_out: params.request(
                    ParamKey::ProtocolData { swap_index, start: 40, end: 60 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                output_to_router: false,
            }),
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/HanjiExecutor.sol
            Self::Hanji => {
                let (orderbook, token_in, token_out) = hanji_market(params, swap_index)?;
                Ok(TransferData {
                    transfer_type: if token_in == Address::NativeETH {
                        TransferType::TransferNativeInExecutor
                    } else {
                        TransferType::ProtocolWillDebit
                    },
                    receiver: orderbook,
                    token_in,
                    token_out,
                    output_to_router: true,
                })
            }
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/UniPoolV3Executor.sol
            Self::UniPoolV3 => {
                if unipool_v3_pair(params, swap_index)?.is_sender_controlled() {
                    return Err(Error::revert("UniPoolV3.get_transfer_data: !factory.isPair(pair)"));
                }
                Err(Error::Ignore {
                    reason: "unipool v3 pair created by the factory. not low hanging fruit. would require simulating real pair".into(),
                })
            }
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/TychoSubsidizingExecutor.sol
            Self::TychoSubsidizing => {
                subsidizing_inner(params, swap_index)?.get_transfer_data(params, _state, swap_index)
            }
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/DodoAmmV2Executor.sol
            // Pure, like UniswapV2Executor's: the pair is checked in swap(), after the transfer.
            Self::DodoAmmV2 => Ok(TransferData {
                transfer_type: TransferType::Transfer,
                receiver: dodo_amm_v2_pair(params, swap_index)?,
                token_in: params.request(
                    ParamKey::ProtocolData { swap_index, start: 20, end: 40 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                token_out: params.request(
                    ParamKey::ProtocolData { swap_index, start: 40, end: 60 },
                    Address::POSSIBLY_ERC20_AND_NATIVE,
                )?,
                output_to_router: false,
            }),
        }
    }

    /// <https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/interfaces/IExecutor.sol#L23>
    #[expect(clippy::too_many_arguments, reason = "mirrors the parameters of IExecutor.swap")]
    pub fn swap(
        &self,
        params: &Params,
        state: &mut State,
        vault: &mut Vault,
        log: &mut impl Log,
        amount: i64,
        _receiver: Address,
        swap_index: u8,
    ) -> Result<(), Error> {
        match self {
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/CurveExecutor.sol#L71
            Self::Curve => {
                let pool = params.request(
                    ParamKey::ProtocolData { swap_index, start: 40, end: 60 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?;

                if !pool.is_sender_controlled() {
                    return Err(Error::Ignore {
                        reason: "curve pool not sender controlled. not low hanging fruit. would require simulating real pool".into(),
                    });
                }

                let token_in = params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    Address::VARIANTS,
                )?;

                // this simulates the transfer of eth to the pool
                if token_in == Address::NativeETH {
                    state.eth_send_value(Address::Router, pool, amount)?;
                }

                // if the sender controls the pool,
                // the actual swap logic doesn't matter

                let transfer_allowances_during_swap = params.request(
                    ParamKey::SwapIndexed { prefix: "transfer_allowances_during_swap", swap_index },
                    [true, false],
                )?;
                if transfer_allowances_during_swap {
                    for token in Address::VARIANTS {
                        for spender in Address::SENDER_CONTROLLED {
                            let allowance =
                                state.erc20_allowance(token, Address::Router, spender)?;
                            if allowance > 0 {
                                state.erc20_safe_transfer_from(
                                    token,
                                    spender,
                                    Address::Router,
                                    spender,
                                    allowance,
                                )?;
                            }
                        }
                    }
                }
                Ok(())
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/ERC4626Executor.sol#L32
            Self::ERC4626 => {
                let target = params.request(
                    ParamKey::ProtocolData { swap_index, start: 20, end: 40 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?;
                if target.is_sender_controlled() {
                    // if the sender controls the pool,
                    // the actual swap logic doesn't matter
                    Ok(())
                } else {
                    Err(Error::Ignore {
                        reason: "erc4626 target not sender controlled. not low hanging fruit. would require simulating real pool".into(),
                    })
                }
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/FluidV1Executor.sol#L61
            Self::FluidV1 => {
                let dex = params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?;
                if !dex.is_sender_controlled() {
                    return Err(Error::Ignore {
                        reason: "fluidv1 dex not sender controlled. not low hanging fruit. would require simulating real pool".into(),
                    });
                }
                let is_native_sell = params.request(
                    ParamKey::ProtocolData { swap_index, start: 61, end: 62 },
                    [true, false],
                )?;
                if !is_native_sell {
                    state.tstore("fluid_v1_current_dex", dex);
                    state.enter_callback(dex);
                    _call_handle_callback_on_executor(params, state, vault, log, swap_index)?;
                    state.leave_callback();
                } else {
                    state.eth_send_value(Address::Router, dex, amount)?;
                }
                Ok(())
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/MaverickV2Executor.sol#L28
            Self::MaverickV2 => {
                let pool = params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?;
                if pool.is_sender_controlled() {
                    // if the sender controls the pool,
                    // the actual swap logic doesn't matter
                    Ok(())
                } else {
                    Err(Error::Ignore {
                        reason: "maverickv2 pool not sender controlled. not low hanging fruit. would require simulating real pool".into(),
                    })
                }
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/SlipstreamsExecutor.sol#L37
            Self::Slipstreams => {
                let pool = params.request(
                    ParamKey::ProtocolData { swap_index, start: 43, end: 63 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?;
                if pool.is_sender_controlled() {
                    state.enter_callback(pool);
                    _call_handle_callback_on_executor(params, state, vault, log, swap_index)?;
                    state.leave_callback();
                    Ok(())
                } else {
                    Err(Error::Ignore {
                        reason: "slipstreams pool not sender controlled. not low hanging fruit. would require simulating real pool".into(),
                    })
                }
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/UniswapV2Executor.sol#L39
            Self::UniswapV2 => {
                let pool = params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?;
                if pool.is_sender_controlled() {
                    // if the sender controls the pool,
                    // the actual swap logic doesn't matter
                    Ok(())
                } else {
                    Err(Error::Ignore {
                        reason: "uniswapv2 pool not sender controlled. not low hanging fruit. would require simulating real pool".into(),
                    })
                }
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/UniswapV3Executor.sol#L37
            Self::UniswapV3 => {
                let target = params.request(
                    ParamKey::ProtocolData { swap_index, start: 43, end: 63 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?;
                if target.is_sender_controlled() {
                    // if the sender controls the pool,
                    // the actual swap logic doesn't matter
                    // TODO theoretically it doesn't have to be the target that does the callback
                    state.enter_callback(target);
                    _call_handle_callback_on_executor(params, state, vault, log, swap_index)?;
                    state.leave_callback();
                    Ok(())
                } else {
                    Err(Error::Ignore {
                        reason: "uniswapv3 target not sender controlled. not low hanging fruit. would require simulating real pool".into(),
                    })
                }
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/NativeWrapExecutor.sol#L45
            Self::NativeWrap => {
                let is_wrapping = params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 1 },
                    [true, false],
                )?;
                if is_wrapping {
                    state.eth_send_value(Address::Router, Address::WETH, amount)?;
                    state.erc20_safe_transfer(
                        Address::WETH,
                        Address::WETH,
                        Address::Router,
                        amount,
                    )?;
                } else {
                    state.erc20_safe_transfer(
                        Address::WETH,
                        Address::Router,
                        Address::WETH,
                        amount,
                    )?;
                    state.eth_send_value(Address::WETH, Address::Router, amount)?;
                }
                Ok(())
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/AerodromeV1Executor.sol#L32
            Self::AerodromeV1 => {
                let pool = params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?;
                if pool.is_sender_controlled() {
                    // if the sender controls the pool,
                    // the actual swap logic doesn't matter
                    Ok(())
                } else {
                    Err(Error::Ignore {
                        reason: "aerodrome v1 pool not sender controlled. not low hanging fruit. would require simulating real pool".into(),
                    })
                }
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/LiquidityPartyExecutor.sol#L11
            Self::LiquidityParty => {
                let pool = params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?;
                if pool.is_sender_controlled() {
                    // if the sender controls the pool,
                    // the actual swap logic doesn't matter
                    Ok(())
                } else {
                    Err(Error::Ignore {
                        reason: "liquidity party pool not sender controlled. not low hanging fruit. would require simulating real pool".into(),
                    })
                }
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/ae386ce3a9decbf8d73dab474e80a3d3785f02ef/crates/tycho-execution/contracts/src/executors/LunarBaseExecutor.sol#L48
            Self::LunarBase => {
                let pool = params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?;
                if !pool.is_sender_controlled() {
                    return Err(Error::Ignore {
                        reason: "lunarbase pool not sender controlled. not low hanging fruit. would require simulating real pool".into(),
                    });
                }

                let token_in = params.request(
                    ParamKey::ProtocolData { swap_index, start: 20, end: 40 },
                    Address::VARIANTS,
                )?;

                // this simulates the transfer of eth to the pool
                if token_in == Address::NativeETH {
                    state.eth_send_value(Address::Router, pool, amount)?;
                }

                // if the sender controls the pool,
                // the actual swap logic doesn't matter
                Ok(())
            }
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/PropAMMExecutor.sol
            Self::PropAMM => {
                let pamm = params.request(
                    ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                    // trying more variants might find some very obscure bugs
                    // in the future but slows down simulation a lot
                    // and currently is ignored anyway
                    Address::SENDER_CONTROLLED,
                )?;
                if pamm.is_sender_controlled() {
                    // if the sender controls the pAMM,
                    // the actual swap logic doesn't matter
                    Ok(())
                } else {
                    Err(Error::Ignore {
                        reason: "price level stream pAMM not sender controlled. not low hanging fruit. would require simulating real pAMM".into(),
                    })
                }
            }
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/HanjiExecutor.sol
            Self::Hanji => {
                let (orderbook, token_in, _) = hanji_market(params, swap_index)?;
                // this simulates the native input sent to the orderbook as msg.value: the input
                // rounded down to whole units of the scaling the orderbook reports, which the
                // sender controls, leaving any remainder at the router
                if token_in == Address::NativeETH {
                    let rounded_down = params.request(
                        ParamKey::SwapIndexed {
                            prefix: "IHanjiOrderbook.getConfig() scaling rounds the input down",
                            swap_index,
                        },
                        [false, true],
                    )?;
                    let sent = if rounded_down && amount > 0 { amount - 1 } else { amount };
                    state.eth_send_value(Address::Router, orderbook, sent)?;
                }
                // the orderbook is sender controlled, so the actual swap logic doesn't matter
                Ok(())
            }
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/UniPoolV3Executor.sol
            // The executor's swap does not ask the factory again; get_transfer_data, which the
            // dispatcher calls first, does.
            Self::UniPoolV3 => {
                if unipool_v3_pair(params, swap_index)?.is_sender_controlled() {
                    // if the sender controls the pair,
                    // the actual swap logic doesn't matter
                    Ok(())
                } else {
                    Err(Error::Ignore {
                        reason: "unipool v3 pair created by the factory. not low hanging fruit. would require simulating real pair".into(),
                    })
                }
            }
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/TychoSubsidizingExecutor.sol
            // The subsidy payer is not modeled: it pays from its own balance.
            Self::TychoSubsidizing => {
                let inner = subsidizing_inner(params, swap_index)?;
                state.tstore("currently_swapping_executor", inner);
                inner.swap(params, state, vault, log, amount, _receiver, swap_index)?;
                state.tdelete("currently_swapping_executor");
                Ok(())
            }
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/DodoAmmV2Executor.sol
            Self::DodoAmmV2 => {
                let pair = dodo_amm_v2_pair(params, swap_index)?;
                // A pair passes only if it is CREATE2(factory, keccak(token0, token1, feeBps),
                // initCodeHash): code the factory deployed, which no sender controls. Anyone may
                // create a pair, but its code is the factory's.
                if pair.is_sender_controlled() {
                    return Err(Error::revert("DodoAmmV2Executor__InvalidTarget"));
                }
                Err(Error::Ignore {
                    reason: "dodo amm v2 pair not sender controlled. not low hanging fruit. would require simulating real pair".into(),
                })
            }
        }
    }

    pub fn get_callback_transfer_data(
        &self,
        _params: &Params,
        state: &State,
        _swap_index: u8,
    ) -> Result<CallbackTransferData, Error> {
        match self {
            Self::Curve => Err(Error::warning("Curve.get_callback_transfer_data is not modeled")),
            Self::ERC4626 => {
                Err(Error::warning("ERC4626.get_callback_transfer_data is not modeled"))
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/FluidV1Executor.sol#L159
            Self::FluidV1 => Ok(CallbackTransferData {
                transfer_type: TransferType::Transfer,
                receiver: Address::Named("fluid-v1-liquidity"),
            }),
            Self::MaverickV2 => {
                Err(Error::warning("MaverickV2.get_callback_transfer_data is not modeled"))
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/SlipstreamsExecutor.sol#L107
            Self::Slipstreams => Ok(CallbackTransferData {
                transfer_type: TransferType::Transfer,
                // called via delegatecall. therefore not the router
                receiver: state.msg_sender(),
            }),
            Self::UniswapV2 => {
                Err(Error::warning("UniswapV2.get_callback_transfer_data is not modeled"))
            }
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/UniswapV3Executor.sol#L105
            Self::UniswapV3 => Ok(CallbackTransferData {
                transfer_type: TransferType::Transfer,
                // called via delegatecall. therefore not the router
                receiver: state.msg_sender(),
            }),
            Self::NativeWrap => {
                Err(Error::warning("NativeWrap.get_callback_transfer_data is not modeled"))
            }
            Self::AerodromeV1 => {
                Err(Error::warning("AerodromeV1.get_callback_transfer_data is not modeled"))
            }
            Self::LiquidityParty => {
                Err(Error::warning("LiquidityParty.get_callback_transfer_data is not modeled"))
            }
            Self::LunarBase => {
                Err(Error::warning("LunarBase.get_callback_transfer_data is not modeled"))
            }
            Self::PropAMM => {
                Err(Error::warning("PropAMM.get_callback_transfer_data is not modeled"))
            }
            Self::Hanji => Err(Error::warning("Hanji.get_callback_transfer_data is not modeled")),
            Self::UniPoolV3 => {
                Err(Error::warning("UniPoolV3.get_callback_transfer_data is not modeled"))
            }
            Self::TychoSubsidizing => Err(Error::warning(
                "TychoSubsidizing points the callback slot at its inner executor",
            )),
            Self::DodoAmmV2 => {
                Err(Error::warning("DodoAmmV2.get_callback_transfer_data is not modeled"))
            }
        }
    }

    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "public API; changing the signature is a breaking change"
    )]
    pub fn handle_callback(&self, _params: &Params, state: &mut State) -> Result<(), Error> {
        match self {
            Self::Curve => Err(Error::warning("Curve doesn't use callbacks")),
            Self::ERC4626 => Err(Error::warning("ERC4626 doesn't use callbacks")),
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/FluidV1Executor.sol#L117
            Self::FluidV1 => {
                let dex: Address = state.tload("fluid_v1_current_dex")?;
                if state.msg_sender() != dex {
                    return Err(Error::revert("FluidV1.handle_callback: msg.sender != dex"));
                }
                Ok(())
            }
            Self::MaverickV2 => Err(Error::warning("MaverickV2 doesn't use callbacks")),
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/SlipstreamsExecutor.sol#L60
            // not worth modeling as it has no reverts or side effects
            Self::Slipstreams => Ok(()),
            Self::UniswapV2 => Err(Error::warning("UniswapV2 doesn't use callbacks")),
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/UniswapV3Executor.sol#L58
            // not worth modeling as it has no reverts or side effects
            Self::UniswapV3 => Ok(()),
            Self::NativeWrap => Err(Error::warning("Wrap doesn't use callbacks")),
            Self::AerodromeV1 => Err(Error::warning("AerodromeV1 doesn't use callbacks")),
            Self::LiquidityParty => Err(Error::warning("LiquidityParty doesn't use callbacks")),
            Self::LunarBase => Err(Error::warning("LunarBase doesn't use callbacks")),
            Self::PropAMM => Err(Error::warning("PropAMM doesn't use callbacks")),
            Self::Hanji => Err(Error::warning("Hanji doesn't use callbacks")),
            Self::UniPoolV3 => Err(Error::warning("UniPoolV3 doesn't use callbacks")),
            Self::TychoSubsidizing => Err(Error::warning(
                "TychoSubsidizing points the callback slot at its inner executor",
            )),
            Self::DodoAmmV2 => Err(Error::warning("DodoAmmV2 doesn't use callbacks")),
        }
    }

    /// <https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/interfaces/IExecutor.sol#L63>
    ///
    /// Most executors return `msg.sender` which translates to the router
    /// because the function is called via staticcall.
    pub fn funds_expected_address(
        &self,
        params: &Params,
        _state: &mut State,
        swap_index: u8,
    ) -> Result<Address, Error> {
        Ok(match self {
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/CurveExecutor.sol#L60
            Self::Curve => Address::Router,
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/ERC4626Executor.sol#L21
            Self::ERC4626 => Address::Router,
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/FluidV1Executor.sol#L50
            Self::FluidV1 => Address::Router,
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/MaverickV2Executor.sol#L18
            Self::MaverickV2 => params.request(
                ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                // trying more variants might find some very obscure bugs
                // in the future but slows down simulation a lot
                // and currently is ignored anyway
                Address::SENDER_CONTROLLED,
            )?,
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/SlipstreamsExecutor.sol#L26
            Self::Slipstreams => Address::Router,
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/UniswapV2Executor.sol#L29
            Self::UniswapV2 => params.request(
                ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                // trying more variants might find some very obscure bugs
                // in the future but slows down simulation a lot
                // and currently is ignored anyway
                Address::SENDER_CONTROLLED,
            )?,
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/UniswapV3Executor.sol#L26
            Self::UniswapV3 => Address::Router,
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/NativeWrapExecutor.sol#L34
            Self::NativeWrap => Address::Router,
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/AerodromeV1Executor.sol#L23
            Self::AerodromeV1 => params.request(
                ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                // trying more variants might find some very obscure bugs
                // in the future but slows down simulation a lot
                // and currently is ignored anyway
                Address::SENDER_CONTROLLED,
            )?,
            // https://github.com/propeller-heads/tycho-indexer/blob/d0a5db4ab55baf9ff87fb54cdfb59e015866b409/crates/tycho-execution/contracts/src/executors/LiquidityPartyExecutor.sol#L54
            Self::LiquidityParty => params.request(
                ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                // trying more variants might find some very obscure bugs
                // in the future but slows down simulation a lot
                // and currently is ignored anyway
                Address::SENDER_CONTROLLED,
            )?,
            // https://github.com/propeller-heads/tycho-indexer/blob/ae386ce3a9decbf8d73dab474e80a3d3785f02ef/crates/tycho-execution/contracts/src/executors/LunarBaseExecutor.sol#L37
            Self::LunarBase => Address::Router,
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/PropAMMExecutor.sol
            Self::PropAMM => params.request(
                ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
                // trying more variants might find some very obscure bugs
                // in the future but slows down simulation a lot
                // and currently is ignored anyway
                Address::SENDER_CONTROLLED,
            )?,
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/HanjiExecutor.sol
            Self::Hanji => Address::Router,
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/UniPoolV3Executor.sol
            Self::UniPoolV3 => Address::Router,
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/TychoSubsidizingExecutor.sol
            Self::TychoSubsidizing => subsidizing_inner(params, swap_index)?
                .funds_expected_address(params, _state, swap_index)?,
            // https://github.com/propeller-heads/tycho/blob/main/crates/tycho-execution/contracts/src/executors/DodoAmmV2Executor.sol
            Self::DodoAmmV2 => dodo_amm_v2_pair(params, swap_index)?,
        })
    }
}

/// The orderbook and the tokens the caller names in a [Executor::Hanji] swap's data. The executor
/// takes the tokens, and whether the input is native, from the data alone, and reverts unless the
/// orderbook's `getConfig()` names the same pair; a sender-controlled orderbook's config agrees
/// with whatever the data says, so the data decides here too. Only a sender-controlled orderbook
/// is modeled: its swap logic does not matter.
fn hanji_market(params: &Params, swap_index: u8) -> Result<(Address, Address, Address), Error> {
    let orderbook = params.request(
        ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
        // trying more variants might find some very obscure bugs
        // in the future but slows down simulation a lot
        // and currently is ignored anyway
        Address::SENDER_CONTROLLED,
    )?;
    if !orderbook.is_sender_controlled() {
        return Err(Error::Ignore {
            reason: "hanji orderbook not sender controlled. not low hanging fruit. would require simulating real orderbook".into(),
        });
    }
    let token_in = params.request(
        ParamKey::ProtocolData { swap_index, start: 20, end: 40 },
        Address::POSSIBLY_ERC20_AND_NATIVE,
    )?;
    let token_out = params.request(
        ParamKey::ProtocolData { swap_index, start: 40, end: 60 },
        Address::POSSIBLY_ERC20_AND_NATIVE,
    )?;
    Ok((orderbook, token_in, token_out))
}

/// The pair the caller names in a [Executor::UniPoolV3] swap's data. `getTransferData` reverts
/// unless the executor's factory answers `isPair(pair)`, which holds only for pairs the factory
/// created in `createPairWithConfig`, and only its `PAIR_CREATOR_ROLE` may call that, as the
/// factory's interface documents it (`IUniPoolFactory.sol`, in the pair implementation's verified
/// source). So no sender-controlled pair passes `getTransferData`, which the dispatcher calls
/// before it approves, transfers to or calls the pair. A pair the factory created is not sender
/// controlled and is not modeled: its swap logic would need simulating the real pair.
fn unipool_v3_pair(params: &Params, swap_index: u8) -> Result<Address, Error> {
    Ok(params.request(
        ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
        // trying more variants might find some very obscure bugs
        // in the future but slows down simulation a lot
        // and currently is ignored anyway
        Address::SENDER_CONTROLLED,
    )?)
}

/// A pair the DODO AMM V2 factory created, which the caller may name but whose code it does not
/// control.
const DODO_AMM_V2_FACTORY_PAIR: Address = Address::Named("dodo-amm-v2-factory-pair");

/// The pair the caller names in a [Executor::DodoAmmV2] swap's data: an address it controls, or a
/// pair the factory created.
fn dodo_amm_v2_pair(params: &Params, swap_index: u8) -> Result<Address, Error> {
    Ok(params.request(
        ParamKey::ProtocolData { swap_index, start: 0, end: 20 },
        [Address::Sender, Address::SenderControlled, DODO_AMM_V2_FACTORY_PAIR],
    )?)
}

/// The inner executor the caller names in a [Executor::TychoSubsidizing] swap's data. The
/// executor rejects itself as its inner executor, and the model only has approved executors.
///
/// The contract maps its own address back to the router. The model needs no mapping: its inner
/// executors already report the router.
fn subsidizing_inner(params: &Params, swap_index: u8) -> Result<Executor, Error> {
    Ok(params.request(
        ParamKey::SwapIndexed { prefix: "subsidizing_inner_executor", swap_index },
        Executor::VARIANTS
            .into_iter()
            .filter(|executor| *executor != Executor::TychoSubsidizing),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{log::NopLog, params::ParamsInner};

    const ROUNDS_DOWN: ParamKey = ParamKey::SwapIndexed {
        prefix: "IHanjiOrderbook.getConfig() scaling rounds the input down",
        swap_index: 0,
    };

    /// The params of one Hanji swap on `orderbook` from `token_in` to `token_out`.
    fn hanji_params(orderbook: Address, token_in: Address, token_out: Address) -> ParamsInner {
        let mut params = ParamsInner::default();
        params
            .insert(ParamKey::ProtocolData { swap_index: 0, start: 0, end: 20 }, orderbook.into());
        params
            .insert(ParamKey::ProtocolData { swap_index: 0, start: 20, end: 40 }, token_in.into());
        params
            .insert(ParamKey::ProtocolData { swap_index: 0, start: 40, end: 60 }, token_out.into());
        params
    }

    fn swap(params: ParamsInner, amount: i64) -> Result<State, Error> {
        let mut state = State::default();
        Executor::Hanji.swap(
            &Params::from(params),
            &mut state,
            &mut Vault::default(),
            &mut NopLog,
            amount,
            Address::Router,
            0,
        )?;
        Ok(state)
    }

    #[test]
    fn test_hanji_transfer_data_native_input() {
        let params = hanji_params(Address::SenderControlled, Address::NativeETH, Address::WETH);

        let data = Executor::Hanji
            .get_transfer_data(&Params::from(params), &mut State::default(), 0)
            .unwrap();

        assert_eq!(data.transfer_type, TransferType::TransferNativeInExecutor);
        assert_eq!(data.receiver, Address::SenderControlled);
        assert_eq!((data.token_in, data.token_out), (Address::NativeETH, Address::WETH));
        assert!(data.output_to_router);
    }

    #[test]
    fn test_hanji_transfer_data_erc20_input() {
        let params = hanji_params(Address::SenderControlled, Address::WETH, Address::NativeETH);

        let data = Executor::Hanji
            .get_transfer_data(&Params::from(params), &mut State::default(), 0)
            .unwrap();

        assert_eq!(data.transfer_type, TransferType::ProtocolWillDebit);
        assert_eq!(data.receiver, Address::SenderControlled);
        assert!(data.output_to_router);
    }

    /// A native input is sent to the orderbook whole, or rounded down to whole units, which
    /// leaves the remainder at the router.
    #[test]
    fn test_hanji_swap_native_input() {
        for (rounded_down, sent) in [(false, 1000), (true, 999)] {
            let mut params =
                hanji_params(Address::SenderControlled, Address::NativeETH, Address::WETH);
            params.insert(ROUNDS_DOWN, rounded_down.into());

            let state = swap(params, 1000).unwrap();

            assert_eq!(
                state
                    .eth_balances()
                    .get(&Address::Router),
                Some(&-sent),
                "{rounded_down}"
            );
            assert_eq!(
                state
                    .eth_balances()
                    .get(&Address::SenderControlled),
                Some(&sent),
                "{rounded_down}"
            );
        }
    }

    /// An ERC20 input is pulled by the orderbook through the transfer data, so the swap itself
    /// moves nothing and asks nothing about rounding.
    #[test]
    fn test_hanji_swap_erc20_input() {
        let params = hanji_params(Address::SenderControlled, Address::WETH, Address::NativeETH);

        let state = swap(params, 1000).unwrap();

        assert!(state.eth_balances().is_empty());
    }

    /// The params of one DODO AMM V2 swap on `pair` from `token_in` to `token_out`. The swap
    /// data's trailing feeBps is left out: the model reads no fee.
    fn dodo_amm_v2_params(pair: Address, token_in: Address, token_out: Address) -> ParamsInner {
        let mut params = ParamsInner::default();
        params.insert(ParamKey::ProtocolData { swap_index: 0, start: 0, end: 20 }, pair.into());
        params
            .insert(ParamKey::ProtocolData { swap_index: 0, start: 20, end: 40 }, token_in.into());
        params
            .insert(ParamKey::ProtocolData { swap_index: 0, start: 40, end: 60 }, token_out.into());
        params
    }

    fn dodo_amm_v2_swap(pair: Address) -> Result<State, Error> {
        let params = dodo_amm_v2_params(pair, Address::WETH, Address::SenderControlled);
        let mut state = State::default();
        Executor::DodoAmmV2.swap(
            &Params::from(params),
            &mut state,
            &mut Vault::default(),
            &mut NopLog,
            1000,
            Address::Router,
            0,
        )?;
        Ok(state)
    }

    /// The router transfers the input to the named pair, whichever it is: the pair check runs in
    /// swap(), not here.
    #[test]
    fn test_dodo_amm_v2_transfer_data() {
        for pair in [Address::SenderControlled, DODO_AMM_V2_FACTORY_PAIR] {
            let params = dodo_amm_v2_params(pair, Address::WETH, Address::SenderControlled);
            let params = Params::from(params);

            let data = Executor::DodoAmmV2
                .get_transfer_data(&params, &mut State::default(), 0)
                .unwrap();
            let funds_at = Executor::DodoAmmV2
                .funds_expected_address(&params, &mut State::default(), 0)
                .unwrap();

            assert_eq!(data.transfer_type, TransferType::Transfer);
            assert_eq!(data.receiver, pair);
            assert_eq!((data.token_in, data.token_out), (Address::WETH, Address::SenderControlled));
            assert!(!data.output_to_router);
            assert_eq!(funds_at, pair);
        }
    }

    /// A pair the sender controls is not the factory's CREATE2 address, so swap() reverts.
    #[test]
    fn test_dodo_amm_v2_sender_controlled_pair_reverts() {
        for pair in [Address::Sender, Address::SenderControlled] {
            let result = dodo_amm_v2_swap(pair);

            assert!(
                matches!(
                    &result,
                    Err(Error::Revert { reason }) if reason == "DodoAmmV2Executor__InvalidTarget"
                ),
                "{pair:?}: {result:?}"
            );
        }
    }

    #[test]
    fn test_dodo_amm_v2_factory_pair_not_modeled() {
        let result = dodo_amm_v2_swap(DODO_AMM_V2_FACTORY_PAIR);

        assert!(matches!(result, Err(Error::Ignore { .. })), "{result:?}");
    }

    #[test]
    fn test_hanji_orderbook_not_sender_controlled() {
        let params = hanji_params(Address::Router, Address::NativeETH, Address::WETH);

        let result = swap(params, 1000);

        assert!(matches!(result, Err(Error::Ignore { .. })), "{result:?}");
    }

    /// The params of one UniPool V3 swap on `pair`.
    fn unipool_v3_params(pair: Address) -> Params {
        let mut params = ParamsInner::default();
        params.insert(ParamKey::ProtocolData { swap_index: 0, start: 0, end: 20 }, pair.into());
        Params::from(params)
    }

    fn unipool_v3_swap(params: &Params, state: &mut State) -> Result<(), Error> {
        Executor::UniPoolV3.swap(
            params,
            state,
            &mut Vault::default(),
            &mut NopLog,
            1000,
            Address::Router,
            0,
        )
    }

    /// The router model draws every swap's executor from `VARIANTS`.
    #[test]
    fn test_unipool_v3_is_a_variant() {
        assert!(Executor::VARIANTS.contains(&Executor::UniPoolV3));
    }

    #[test]
    fn test_unipool_v3_funds_expected_at_router() {
        let params = unipool_v3_params(Address::SenderControlled);

        let receiver =
            Executor::UniPoolV3.funds_expected_address(&params, &mut State::default(), 0);

        assert_eq!(receiver.ok(), Some(Address::Router));
    }

    /// The factory's `isPair` is false for a pair the sender controls: the transfer data reverts
    /// before the router approves or calls it, and the swap itself moves nothing.
    #[test]
    fn test_unipool_v3_sender_controlled_pair_reverts() {
        let params = unipool_v3_params(Address::SenderControlled);
        let mut state = State::default();

        let transfer = Executor::UniPoolV3.get_transfer_data(&params, &mut state, 0);
        let swap = unipool_v3_swap(&params, &mut state);

        assert!(matches!(transfer, Err(Error::Revert { .. })), "{:?}", transfer.err());
        assert!(swap.is_ok(), "{swap:?}");
        assert!(state.eth_balances().is_empty());
    }

    #[test]
    fn test_unipool_v3_factory_pair_is_not_modeled() {
        let params = unipool_v3_params(Address::Named("unipool-v3-factory-pair"));
        let mut state = State::default();

        let transfer = Executor::UniPoolV3.get_transfer_data(&params, &mut state, 0);
        let swap = unipool_v3_swap(&params, &mut state);

        assert!(matches!(transfer, Err(Error::Ignore { .. })), "{:?}", transfer.err());
        assert!(matches!(swap, Err(Error::Ignore { .. })), "{swap:?}");
    }
}
