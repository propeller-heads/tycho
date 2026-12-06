use revm::primitives::{address, Address};
use tycho_common::models::Chain;

pub const ORACLE_ADDRESS: Address = address!("0x517E506700271AEa091b02f42756F5E174Af5230");
pub const TWAMM_ADDRESS_V1: Address = address!("0xd4F1060cB9c1A13e1d2d20379b8aa2cF7541eD9b");
pub const TWAMM_ADDRESS_V2: Address = address!("0xd47f1B1eDCfEaBb08F6eBd8FC337c27E636C75BA");
pub const MEV_CAPTURE_ADDRESS: Address = address!("0x5555fF9Ff2757500BF4EE020DcfD0210CFfa41Be");
// MEVCapture v2.1, deployed on Ethereum only. Its swaps go through `Core.forward`.
pub const MEV_CAPTURE_V21_ETHEREUM_ADDRESS: Address =
    address!("0x51f831c23fa4051862881Ef8EfC0c3C37905Ce49");
pub const BOOSTED_FEES_CONCENTRATED_ADDRESS: Address =
    address!("0xd4b54d0ca6979da05f25895e6e269e678ba00f9e");
// SignedExclusiveSwap v3.3.0.
pub const SIGNED_EXCLUSIVE_SWAP_ADDRESS: Address =
    address!("0x550CFe1292d0D9c0d28f232b3F42Edb4439B1D09");
pub const SIGNED_EXCLUSIVE_SWAP_DEPLOYMENTS: [(Chain, Address); 4] = [
    (Chain::Ethereum, SIGNED_EXCLUSIVE_SWAP_ADDRESS),
    (Chain::Robinhood, SIGNED_EXCLUSIVE_SWAP_ADDRESS),
    (Chain::Bsc, SIGNED_EXCLUSIVE_SWAP_ADDRESS),
    (Chain::Base, SIGNED_EXCLUSIVE_SWAP_ADDRESS),
];
// The Ve33 extension is deployment-specific (see the v3.2.0 release notes of
// EkuboProtocol/evm-contracts); this is the Robinhood deployment.
pub const VE33_ROBINHOOD_ADDRESS: Address = address!("0xD18685a514E59b06d59824e16Db07e73345d9953");
// The final zero-seed launch extension (packed metadata, Q32.32 tick-rate
// schedule), deployed with the deterministic CREATE2 deployer at this address on
// every chain with Core. Launch pools are recognised by this address alone.
pub const ZERO_SEED_LAUNCH_ADDRESS: Address =
    address!("0x517621Ea1bf51F31826819b118fa4dfEb4D198D2");
