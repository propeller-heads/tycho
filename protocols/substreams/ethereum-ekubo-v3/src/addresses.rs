use alloy_primitives::{address, Address};

pub const CORE_ADDRESS: Address = address!("0x00000000000014aA86C5d3c41765bb24e11bd701");
pub const TWAMM_ADDRESS_V1: Address = address!("0xd4F1060cB9c1A13e1d2d20379b8aa2cF7541eD9b");
pub const TWAMM_ADDRESS_V2: Address = address!("0xd47f1B1eDCfEaBb08F6eBd8FC337c27E636C75BA");
pub const BOOSTED_FEES_CONCENTRATED_ADDRESS: Address =
    address!("0xd4b54d0ca6979da05f25895e6e269e678ba00f9e");
// The final zero-seed launch extension is deployed with the deterministic
// CREATE2 deployer at this address on every chain that has Core, so launch
// pools are recognised by address alone.
pub const ZERO_SEED_LAUNCH_ADDRESS: Address =
    address!("0x517621Ea1bf51F31826819b118fa4dfEb4D198D2");
