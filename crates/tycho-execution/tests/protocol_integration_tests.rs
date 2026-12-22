mod common;
use std::{collections::HashMap, default::Default, str::FromStr, sync::Arc};

use alloy::{hex, hex::encode};
use num_bigint::{BigInt, BigUint};
use tycho_common::{
    models::{protocol::ProtocolComponent, token::Token, Chain},
    Bytes,
};
use tycho_execution::encoding::{
    evm::{
        encoder_builders::TychoRouterEncoderBuilder,
        swap_encoder::swap_encoder_registry::SwapEncoderRegistry,
        testing_utils::MockRFQState,
        utils::{biguint_to_u256, write_calldata_to_file},
        ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM, ELFOMOFI_PROTOCOL_SYSTEM,
        HANJI_FALLBACK_PROTOCOL_SYSTEM, HANJI_ORDERBOOK_ATTRIBUTE, HANJI_PROTOCOL_SYSTEM,
        LIQUIDFI_PROTOCOL_SYSTEM,
    },
    models::{default_token, Solution, Swap, UserTransferType},
};

use crate::common::{
    alice_address, bob_address, dai,
    encoding::{encode_tycho_router_call, write_solution_calldata, ONE_PERCENT_IN_FEE_UNITS},
    eth, eth_chain, get_signer, get_tycho_router_encoder, ondo, pepe, usdc, usdg, usds, usdt, wbtc,
    weth,
};

#[test]
fn test_single_encoding_strategy_ekubo() {
    //   ETH ──(EKUBO)──> USDC

    let token_in = eth();
    let token_out = usdc(); // USDC

    let static_attributes = HashMap::from([
        ("fee".to_string(), Bytes::from(0_u64)),
        ("tick_spacing".to_string(), Bytes::from(0_u32)),
        ("extension".to_string(), Bytes::from("0x51d02a5948496a67827242eabc5725531342527c")), /* Oracle */
    ]);

    let component = ProtocolComponent {
        // All Ekubo swaps go through the core contract - not necessary to specify pool
        // id for test
        protocol_system: "ekubo_v2".to_string(),
        static_attributes,
        ..Default::default()
    };

    let swap = Swap::new(
        component,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_ekubo", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_ekubo_erc20() {
    //   USDC_ADDR ──(EKUBO)──> ETH

    let token_in = usdc();
    let token_out = eth();

    let static_attributes = HashMap::from([
        ("fee".to_string(), Bytes::from(0_u64)),
        ("tick_spacing".to_string(), Bytes::from(0_u32)),
        ("extension".to_string(), Bytes::from("0x51d02a5948496a67827242eabc5725531342527c")), /* Oracle */
    ]);

    let component = ProtocolComponent {
        // All Ekubo swaps go through the core contract - not necessary to specify pool
        // id for test
        protocol_system: "ekubo_v2".to_string(),
        static_attributes,
        ..Default::default()
    };

    let swap = Swap::new(
        component,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from_str("1_000_000_000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_ekubo_erc20", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_ekubo_mev_resist() {
    //   USDC_ADDR ──(EKUBO)──> ETH

    let token_in = usdc();
    let token_out = eth();

    let static_attributes = HashMap::from([
        ("fee".to_string(), Bytes::from(0x00068db8bac710cb_u64)),
        ("tick_spacing".to_string(), Bytes::from(200_u32)),
        ("extension".to_string(), Bytes::from("0x553a2EFc570c9e104942cEC6aC1c18118e54C091")), /* mev resist pool */
    ]);

    let component = ProtocolComponent {
        // All Ekubo swaps go through the core contract - not necessary to specify pool
        // id for test
        protocol_system: "ekubo_v2".to_string(),
        static_attributes,
        ..Default::default()
    };

    let swap = Swap::new(
        component,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from_str("1_000_000_000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_ekubo_mev_resist", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_maverick() {
    // GHO -> (maverick) -> USDC
    let maverick_pool = ProtocolComponent {
        id: String::from("0x14Cf6D2Fe3E1B326114b07d22A6F6bb59e346c67"),
        protocol_system: String::from("vm:maverick_v2"),
        ..Default::default()
    };
    let token_in = Bytes::from("0x40D16FC0246aD3160Ccc09B8D0D3A2cD28aE6C2f");
    let token_out = usdc();
    let swap = Swap::new(
        maverick_pool,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_maverick", hex_calldata.as_str());
}

#[test]
fn test_evm_single_encoding_strategy_usv4_eth_in() {
    // Performs a single swap from ETH to PEPE using a USV4 pool
    // Note: This test does not assert anything. It is only used to obtain integration
    // test data for our router solidity test.
    //
    //   ETH ───(USV4)──> PEPE
    //
    let eth = eth();
    let pepe = pepe();

    let pool_fee_eth_pepe = Bytes::from(BigInt::from(25000).to_signed_bytes_be());
    let tick_spacing_eth_pepe = Bytes::from(BigInt::from(500).to_signed_bytes_be());
    let mut static_attributes_eth_pepe: HashMap<String, Bytes> = HashMap::new();
    static_attributes_eth_pepe.insert("key_lp_fee".into(), pool_fee_eth_pepe);
    static_attributes_eth_pepe.insert("tick_spacing".into(), tick_spacing_eth_pepe);

    let swap_eth_pepe = Swap::new(
        ProtocolComponent {
            id: "0xecd73ecbf77219f21f129c8836d5d686bbc27d264742ddad620500e3e548e2c9".to_string(),
            protocol_system: "uniswap_v4".to_string(),
            static_attributes: static_attributes_eth_pepe,
            ..Default::default()
        },
        default_token(eth.clone()),
        default_token(pepe.clone()),
        BigUint::ZERO,
    );
    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        eth.clone(),
        pepe,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("152373460199848577067005852").unwrap(),
        BigUint::from_str("149325990995851605525665734").unwrap(),
        vec![swap_eth_pepe],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth,
        Some(get_signer()),
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);

    write_calldata_to_file("test_single_encoding_strategy_usv4_eth_in", hex_calldata.as_str());
}

#[test]
fn test_evm_single_encoding_strategy_usv4_eth_out() {
    // Performs a single swap from USDC to ETH using a USV4 pool
    // Note: This test does not assert anything. It is only used to obtain integration
    // test data for our router solidity test.
    //
    //   USDC ───(USV4)──> ETH
    //
    let eth = eth();
    let usdc = usdc();

    // Fee and tick spacing information for this test is obtained by querying the
    // USV4 Position Manager contract: 0xbd216513d74c8cf14cf4747e6aaa6420ff64ee9e
    // Using the poolKeys function with the first 25 bytes of the pool id
    let pool_fee_usdc_eth = Bytes::from(BigInt::from(3000).to_signed_bytes_be());
    let tick_spacing_usdc_eth = Bytes::from(BigInt::from(60).to_signed_bytes_be());
    let mut static_attributes_usdc_eth: HashMap<String, Bytes> = HashMap::new();
    static_attributes_usdc_eth.insert("key_lp_fee".into(), pool_fee_usdc_eth);
    static_attributes_usdc_eth.insert("tick_spacing".into(), tick_spacing_usdc_eth);

    let swap_usdc_eth = Swap::new(
        ProtocolComponent {
            id: "0xdce6394339af00981949f5f3baf27e3610c76326a700af57e4b3e3ae4977f78d".to_string(),
            protocol_system: "uniswap_v4".to_string(),
            static_attributes: static_attributes_usdc_eth,
            ..Default::default()
        },
        default_token(usdc.clone()),
        default_token(eth.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        usdc,
        eth.clone(),
        BigUint::from_str("3000_000000").unwrap(),
        BigUint::from_str("1117254495486192350").unwrap(),
        BigUint::from_str("1094909405576468503").unwrap(),
        vec![swap_usdc_eth],
    )
    .with_user_transfer_type(UserTransferType::TransferFromPermit2);

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth,
        Some(get_signer()),
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_usv4_eth_out", hex_calldata.as_str());
}

#[test]
fn test_evm_single_encoding_strategy_usv4_grouped_swap() {
    // Performs a sequential swap from USDC to PEPE though ETH using two consecutive
    // USV4 pools
    //
    //   USDC ──(USV4)──> ETH ───(USV4)──> PEPE
    //

    let eth = eth();
    let usdc = usdc();
    let pepe = pepe();

    // Fee and tick spacing information for this test is obtained by querying the
    // USV4 Position Manager contract: 0xbd216513d74c8cf14cf4747e6aaa6420ff64ee9e
    // Using the poolKeys function with the first 25 bytes of the pool id
    let pool_fee_usdc_eth = Bytes::from(BigInt::from(3000).to_signed_bytes_be());
    let tick_spacing_usdc_eth = Bytes::from(BigInt::from(60).to_signed_bytes_be());
    let mut static_attributes_usdc_eth: HashMap<String, Bytes> = HashMap::new();
    static_attributes_usdc_eth.insert("key_lp_fee".into(), pool_fee_usdc_eth);
    static_attributes_usdc_eth.insert("tick_spacing".into(), tick_spacing_usdc_eth);

    let pool_fee_eth_pepe = Bytes::from(BigInt::from(25000).to_signed_bytes_be());
    let tick_spacing_eth_pepe = Bytes::from(BigInt::from(500).to_signed_bytes_be());
    let mut static_attributes_eth_pepe: HashMap<String, Bytes> = HashMap::new();
    static_attributes_eth_pepe.insert("key_lp_fee".into(), pool_fee_eth_pepe);
    static_attributes_eth_pepe.insert("tick_spacing".into(), tick_spacing_eth_pepe);

    let swap_usdc_eth = Swap::new(
        ProtocolComponent {
            id: "0xdce6394339af00981949f5f3baf27e3610c76326a700af57e4b3e3ae4977f78d".to_string(),
            protocol_system: "uniswap_v4".to_string(),
            static_attributes: static_attributes_usdc_eth,
            ..Default::default()
        },
        default_token(usdc.clone()),
        default_token(eth.clone()),
        BigUint::ZERO,
    );

    let swap_eth_pepe = Swap::new(
        ProtocolComponent {
            id: "0xecd73ecbf77219f21f129c8836d5d686bbc27d264742ddad620500e3e548e2c9".to_string(),
            protocol_system: "uniswap_v4".to_string(),
            static_attributes: static_attributes_eth_pepe,
            ..Default::default()
        },
        default_token(eth.clone()),
        default_token(pepe.clone()),
        BigUint::ZERO,
    );
    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        usdc,
        pepe,
        BigUint::from_str("1000_000000").unwrap(),
        BigUint::from_str("97191013220606467325121599").unwrap(),
        BigUint::from_str("95247192956194337978619167").unwrap(),
        vec![swap_usdc_eth, swap_eth_pepe],
    )
    .with_user_transfer_type(UserTransferType::TransferFromPermit2);

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth,
        Some(get_signer()),
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    let expected_input = [
        "ca931073", // selector (singleSwapPermit2)
        "000000000000000000000000000000000000000000000000000000003b9aca00", // amount in
        "000000000000000000000000a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48", // token in
        "0000000000000000000000006982508145454ce325ddbe47a25d4ec3d2311933", // token out
        "0000000000000000000000000000000000000000005064ff624d54346285543f", // expectedAmountOut
        "0000000000000000000000000000000000000000004ec960ad22d28541d4951f", // minAmountOut (2% below expected)
        "000000000000000000000000cd09f75e2bf2a4d11f3ab23f1389fcc1621c0cc2", // receiver
        // clientFeeParams offset = 480
        "00000000000000000000000000000000000000000000000000000000000001e0",
    ]
    .join("");

    // After this there is the permit and because of the deadlines (that depend on block
    // time) it's hard to assert back

    let expected_swaps = String::from(concat!(
        // length of ple encoded swaps without padding
        "00000000000000000000000000000000000000000000000000000000000000a0",
        // Swap data header
        "e79aba453c638458a49af2c18bee8a0ea684df10", // executor address
        // Protocol data
        "a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48", // group token in
        "6982508145454ce325ddbe47a25d4ec3d2311933", // group token out
        "00",                                       // zero2one
        "00",                                       // skip unlock
        // First pool params
        "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee", // intermediary token (ETH_ADDRESS)
        "000bb8",                                   // fee
        "00003c",                                   // tick spacing
        "0000000000000000000000000000000000000000", // hook address
        "0000",                                     // hook data length
        // ple encoding
        "0030",
        // Second pool params
        "6982508145454ce325ddbe47a25d4ec3d2311933", // intermediary token (PEPE)
        "0061a8",                                   // fee
        "0001f4",                                   // tick spacing
        "0000000000000000000000000000000000000000", // hook address
        "0000",                                     // hook data length
    ));

    let hex_calldata = encode(&calldata);

    assert_eq!(hex_calldata[..456], expected_input);
    assert_eq!(hex_calldata[1608..], expected_swaps);
    write_calldata_to_file(
        "test_single_encoding_strategy_usv4_grouped_swap",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_evm_single_encoding_strategy_usv4_and_hooks_grouped_swap() {
    // Performs a sequential swap from WETH to USDC through ETH using
    // a USV4 pool with Euler hooks followed by a USV4 pool with no hooks
    //
    //   WETH  ───(USV4 Euler Hook)──> USDC ──(USV4)──> ETH

    let usdc = usdc();
    let eth = eth();
    let weth = Bytes::from_str("0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2").unwrap();

    // First pool: WETH -> USDC (USV4 with Euler)
    let pool_fee_weth_usdt = Bytes::from(BigInt::from(500).to_signed_bytes_be());
    let tick_spacing_weth_usdt = Bytes::from(BigInt::from(1).to_signed_bytes_be());
    let euler_hook = Bytes::from_str("0x69058613588536167BA0AA94F0CC1Fe420eF28a8").unwrap();
    let mut static_attributes_weth_usdt: HashMap<String, Bytes> = HashMap::new();
    static_attributes_weth_usdt.insert("key_lp_fee".into(), pool_fee_weth_usdt);
    static_attributes_weth_usdt.insert("tick_spacing".into(), tick_spacing_weth_usdt);
    static_attributes_weth_usdt.insert("hooks".into(), euler_hook);

    // Second pool: USDC -> ETH (USV4 no hooks)
    let pool_fee_usdc_eth = Bytes::from(BigInt::from(3000).to_signed_bytes_be());
    let tick_spacing_usdc_eth = Bytes::from(BigInt::from(60).to_signed_bytes_be());
    let mut static_attributes_usdc_eth: HashMap<String, Bytes> = HashMap::new();
    static_attributes_usdc_eth.insert("key_lp_fee".into(), pool_fee_usdc_eth);
    static_attributes_usdc_eth.insert("tick_spacing".into(), tick_spacing_usdc_eth);

    let swap_weth_usdc = Swap::new(
        ProtocolComponent {
            protocol_system: "uniswap_v4_hooks".to_string(),
            static_attributes: static_attributes_weth_usdt,
            ..Default::default()
        },
        default_token(weth.clone()),
        default_token(usdc.clone()),
        BigUint::ZERO,
    );

    let swap_usdc_eth = Swap::new(
        ProtocolComponent {
            id: "0xdce6394339af00981949f5f3baf27e3610c76326a700af57e4b3e3ae4977f78d".to_string(),
            protocol_system: "uniswap_v4".to_string(),
            static_attributes: static_attributes_usdc_eth,
            ..Default::default()
        },
        default_token(usdc),
        default_token(eth.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        weth,
        eth.clone(),
        BigUint::from_str("1000000000000000000").unwrap(), // 1 WETH
        BigUint::from_str("900000000000000000").unwrap(),  // 0.9 ETH
        BigUint::from_str("882000000000000000").unwrap(),
        vec![swap_weth_usdc, swap_usdc_eth],
    )
    .with_user_transfer_type(UserTransferType::TransferFromPermit2);

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth,
        Some(get_signer()),
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_single_encoding_strategy_usv4_and_hooks_grouped_swap",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_single_encoding_strategy_ekubo_grouped_swap() {
    // Test multi-hop Ekubo swap (grouped swaps)
    //
    //   USDE ──(EKUBO)──> USDC ──(EKUBO)──> USDT

    let usde = Bytes::from_str("0x4c9edd5852cd905f086c759e8383e09bff1e68b3").unwrap();
    let usdc = Bytes::from_str("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48").unwrap();
    let usdt = Bytes::from_str("0xdac17f958d2ee523a2206206994597c13d831ec7").unwrap();

    // First swap: USDE -> USDC
    let swap1 = Swap::new(
        ProtocolComponent {
            id: "a419f0ebb019eb85fdccd0200843752dd9cc31d0cb3127f3adb4ba37a092788f".to_string(),
            protocol_system: "ekubo_v2".to_string(),
            static_attributes: HashMap::from([
                ("fee".to_string(), Bytes::from(922337203685478_u64)),
                ("tick_spacing".to_string(), Bytes::from(100_u32)),
                (
                    "extension".to_string(),
                    Bytes::from_str("0x0000000000000000000000000000000000000000").unwrap(),
                ),
            ]),
            ..Default::default()
        },
        default_token(usde.clone()),
        default_token(usdc.clone()),
        BigUint::ZERO,
    );

    // Second swap: USDC -> USDT
    let swap2 = Swap::new(
        ProtocolComponent {
            id: "ca5b3ef9770bb95940bd4e0bff5ead70a5973d904a8b370b52147820e61a2ff6".to_string(),
            protocol_system: "ekubo_v2".to_string(),
            static_attributes: HashMap::from([
                ("fee".to_string(), Bytes::from(92233720368547_u64)),
                ("tick_spacing".to_string(), Bytes::from(50_u32)),
                (
                    "extension".to_string(),
                    Bytes::from_str("0x0000000000000000000000000000000000000000").unwrap(),
                ),
            ]),
            ..Default::default()
        },
        default_token(usdc),
        default_token(usdt.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        usde,
        usdt,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap1, swap2],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_ekubo_grouped_swap", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_curve() {
    //   UWU ──(curve 2 crypto pool)──> WETH

    let token_in = Bytes::from("0x55C08ca52497e2f1534B59E2917BF524D4765257"); // UWU
    let token_out = weth();

    let static_attributes = HashMap::from([(
        "factory".to_string(),
        Bytes::from(
            "0x98ee851a00abee0d95d08cf4ca2bdce32aeaaf7f"
                .as_bytes()
                .to_vec(),
        )),
        ("coins".to_string(), Bytes::from_str("0x5b22307863303261616133396232323366653864306130653563346632376561643930383363373536636332222c22307835356330386361353234393765326631353334623539653239313762663532346434373635323537225d").unwrap()),
    ]);

    let component = ProtocolComponent {
        id: String::from("0x77146B0a1d08B6844376dF6d9da99bA7F1b19e71"),
        protocol_system: String::from("vm:curve"),
        static_attributes,
        ..Default::default()
    };

    let swap = Swap::new(
        component,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1").unwrap(),
        // Dummy 1-wei quote with a matching minAmountOut, so any output is accepted
        BigUint::from_str("1").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_curve", hex_calldata.as_str());
}

alloy::sol! {
    struct Grant {
        address taker;
        uint8 coin_in;
        uint256 min_amount_in;
        uint256 max_amount_in;
        uint256 fee;
        uint64 nonce;
        uint32 deadline;
    }
}

#[test]
fn test_single_encoding_strategy_curve_fynd_grant() {
    //   USDC ──(curve twocrypto pool with FyndPolicy, granted fee)──> WETH
    use alloy::{
        primitives::{Address, U256},
        signers::{local::PrivateKeySigner, SignerSync as _},
        sol_types::{eip712_domain, SolStruct as _},
    };

    // The pool and policy that CurveFyndGrant.t.sol deploys at fork block 26408000, and its
    // controller key.
    let pool = "0x7258667ECB50273151d04C8932181F7c5fa2e31c";
    let policy = Address::from_str("0xF1Fd000000000000000000000000000000C0FFEE").unwrap();
    let controller = PrivateKeySigner::from_str(
        "0x1b6f2b1f4a8f0c1e5d3a7b9c2e4f6a8b0c1d3e5f7a9b2c4d6e8f0a1b3c5d7e9f",
    )
    .unwrap();
    let amount_in = U256::from(3_000_000_000_u64);
    // Timestamp of fork block 26408000, plus 60 s.
    let deadline = 1_794_596_519_u32;

    let grant = Grant {
        taker: Address::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        coin_in: 0,
        min_amount_in: amount_in,
        max_amount_in: amount_in,
        fee: U256::from(100_000_u64),
        nonce: 1,
        deadline,
    };
    let domain = eip712_domain! {
        name: "FyndPolicy",
        version: "1",
        chain_id: 1,
        verifying_contract: policy,
    };
    let signature = controller
        .sign_hash_sync(&grant.eip712_signing_hash(&domain))
        .unwrap();

    let mut user_data = Vec::with_capacity(193);
    user_data.extend_from_slice(grant.taker.as_slice());
    user_data.extend_from_slice(&grant.min_amount_in.to_be_bytes::<32>());
    user_data.extend_from_slice(&grant.max_amount_in.to_be_bytes::<32>());
    user_data.extend_from_slice(&grant.fee.to_be_bytes::<32>());
    user_data.extend_from_slice(&grant.nonce.to_be_bytes());
    user_data.extend_from_slice(&grant.deadline.to_be_bytes());
    user_data.extend_from_slice(&signature.as_bytes());

    let token_in = usdc();
    let token_out = weth();
    let coins = r#"["0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48","0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"]"#;
    let static_attributes = HashMap::from([
        (
            "factory".to_string(),
            Bytes::from(
                "0x98ee851a00abee0d95d08cf4ca2bdce32aeaaf7f"
                    .as_bytes()
                    .to_vec(),
            ),
        ),
        ("coins".to_string(), Bytes::from(coins.as_bytes().to_vec())),
    ]);
    let component = ProtocolComponent {
        id: String::from(pool),
        protocol_system: String::from("vm:curve"),
        static_attributes,
        ..Default::default()
    };
    let swap = Swap::new(
        component,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    )
    .with_user_data(Bytes::from(user_data));

    let encoder = get_tycho_router_encoder(Chain::Ethereum);
    let solution = Solution::new(
        alice_address(),
        alice_address(),
        token_in,
        token_out,
        BigUint::from(3_000_000_000_u64),
        BigUint::from_str("1").unwrap(),
        // Dummy 1-wei quote with a matching minAmountOut, so any output is accepted
        BigUint::from_str("1").unwrap(),
        vec![swap],
    );
    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();
    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    write_calldata_to_file("test_single_encoding_strategy_curve_fynd_grant", &encode(&calldata));
}

#[test]
fn test_single_encoding_strategy_curve_st_eth() {
    //   ETH ──(curve stETH pool)──> STETH

    let token_in = eth();
    let token_out = Bytes::from("0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84"); // STETH

    let static_attributes = HashMap::from([(
        "factory".to_string(),
        Bytes::from(
            "0x0000000000000000000000000000000000000000"
                .as_bytes()
                .to_vec(),
        ),
    ),
        ("coins".to_string(), Bytes::from_str("0x5b22307865656565656565656565656565656565656565656565656565656565656565656565656565656565222c22307861653761623936353230646533613138653565313131623565616162303935333132643766653834225d").unwrap()),]);

    let component = ProtocolComponent {
        id: String::from("0xDC24316b9AE028F1497c275EB9192a3Ea0f67022"),
        protocol_system: String::from("vm:curve"),
        static_attributes,
        ..Default::default()
    };

    let swap = Swap::new(
        component,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1").unwrap(),
        // Dummy 1-wei quote with a matching minAmountOut, so any output is accepted
        BigUint::from_str("1").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_curve_st_eth", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_curve_protocol_will_debit_from_vault() {
    // Test ProtocolWillDebit with Curve where funds are taken from user's vault
    // First swap: DAI from vault -> (Curve TriPool) -> USDC
    //
    // This tests the case where:
    // 1. User has DAI in their vault
    // 2. First swap uses the vault (via singleSwapUsingVault)
    // 3. Curve uses ProtocolWillDebit to pull funds from router
    // 4. Funds are successfully taken from the vault balance

    let dai = Bytes::from_str("0x6B175474E89094C44Da98b954EedeAC495271d0F").unwrap();
    let usdc = Bytes::from_str("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").unwrap();

    let static_attributes = HashMap::from([
        (
            "factory".to_string(),
            Bytes::from(
                "0x0000000000000000000000000000000000000000"
                    .as_bytes()
                    .to_vec(),
            ),
        ),
        ("coins".to_string(), Bytes::from_str("0x5b22307836623137353437346538393039346334346461393862393534656564656163343935323731643066222c22307861306238363939316336323138623336633164313964346132653965623063653336303665623438222c22307864616331376639353864326565353233613232303632303639393435393763313364383331656337225d").unwrap()),
    ]);

    let curve_tripool = ProtocolComponent {
        id: String::from("0xbEbc44782C7dB0a1A60Cb6fe97d0b483032FF1C7"),
        protocol_system: String::from("vm:curve"),
        static_attributes,
        ..Default::default()
    };

    let swap = Swap::new(
        curve_tripool,
        default_token(dai.clone()),
        default_token(usdc.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        alice_address(),
        alice_address(),
        dai,
        usdc,
        BigUint::from_str("1000_000000000000000000").unwrap(), // 1000 DAI
        BigUint::from_str("1").unwrap(),
        // Dummy 1-wei quote with a matching minAmountOut, so any output is accepted
        BigUint::from_str("1").unwrap(),
        vec![swap],
    )
    .with_user_transfer_type(UserTransferType::UseVaultsFunds);

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_single_encoding_strategy_curve_protocol_will_debit_from_vault",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_single_encoding_strategy_balancer_v3() {
    // steakUSDTlite -> (balancer v3) -> steakUSDR
    let balancer_pool = ProtocolComponent {
        id: String::from("0xf028ac624074d6793c36dc8a06ecec0f5a39a718"),
        protocol_system: String::from("vm:balancer_v3"),
        ..Default::default()
    };
    let token_in = Bytes::from("0x097ffedb80d4b2ca6105a07a4d90eb739c45a666");
    let token_out = Bytes::from("0x30881baa943777f92dc934d53d3bfdf33382cab3");
    let swap = Swap::new(
        balancer_pool,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_balancer_v3", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_bebop() {
    // The quote was done separately where the sender is the router and the receiver is a random
    // user
    let _router = Bytes::from_str("0x6bc529DC7B81A031828dDCE2BC419d01FF268C66").unwrap();
    let user = Bytes::from_str("0xd2068e04cf586f76eece7ba5beb779d7bb1474a1").unwrap();

    let token_in = usdc();
    let token_out = ondo();
    let amount_in = BigUint::from_str("200000000").unwrap(); // 200 USDC
    let amount_out = BigUint::from_str("582464275842264783022").unwrap();

    let partial_fill_offset = 12u64;
    let bebop_calldata = Bytes::from_str("0x4dcebcba00000000000000000000000000000000000000000000000000000000697215240000000000000000000000006bc529dc7b81a031828ddce2bc419d01ff268c6600000000000000000000000051c72848c68a965f66fa7a88855f9f7784502a7f00000000000000000000000000000000000000000000000027d0330b6f18fece000000000000000000000000a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48000000000000000000000000faba6f8e4a5e8ab82f62fe7c39859fa577269be3000000000000000000000000000000000000000000000000000000000bebc20000000000000000000000000000000000000000000000001f9350ccd9bd54d8ae0000000000000000000000006bc529dc7b81a031828ddce2bc419d01ff268c66000000000000000000000000000000000000000000000000000000000000000020dd178be2d265ea34d555878d0a826c0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001a00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000004000000000000000000000000000000000000000000000000000000000000000010000000000000000000000000000000000000000000000000000000000000041df80ac607bd068150dd110509b97a01177035f4d9d27c00cbcbc184d2bfad9e6410fe402152a7a7298fac95b8c3338055e23905034a09b91cff87ef4b88249101c00000000000000000000000000000000000000000000000000000000000000").unwrap();
    let bebop_state = MockRFQState {
        quote_amount_in: None,
        quote_amount_out: amount_out.clone(),
        quote_data: HashMap::from([
            ("calldata".to_string(), bebop_calldata),
            (
                "partial_fill_offset".to_string(),
                Bytes::from(
                    partial_fill_offset
                        .to_be_bytes()
                        .to_vec(),
                ),
            ),
            (
                "tx_to".to_string(),
                Bytes::from_str("0xbbbbbBB520d69a9775E85b458C58c648259FAD5F").unwrap(),
            ),
        ]),
        ..Default::default()
    };

    let bebop_component = ProtocolComponent {
        id: String::from("bebop-rfq"),
        protocol_system: String::from("rfq:bebop"),
        static_attributes: HashMap::new(), // No static attributes needed
        ..Default::default()
    };

    let swap = Swap::new(
        bebop_component,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    )
    .with_estimated_amount_in(BigUint::from_str("200000000").unwrap())
    .with_protocol_state(Arc::new(bebop_state));

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        user.clone(),
        user,
        token_in,
        token_out,
        amount_in,
        amount_out.clone(), // Expected output amount
        // 2% below the quote
        &amount_out * BigUint::from(9800u64) / BigUint::from(10_000u64),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = hex::encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_bebop", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_bebop_aggregate() {
    // The quote was done separately where the sender is the router and the receiver is a random
    // user
    let _router = Bytes::from_str("0x6bc529DC7B81A031828dDCE2BC419d01FF268C66").unwrap();
    let user = Bytes::from_str("0xd2068e04cf586f76eece7ba5beb779d7bb1474a1").unwrap();

    let token_in = usdc();
    let token_out = ondo();
    let amount_in = BigUint::from_str("20000000000").unwrap(); // 20k USDC
    let amount_out = BigUint::from_str("58302581300158475047842").unwrap();
    let partial_fill_offset = 2u64;

    let bebop_calldata = Bytes::from_str("0xa2f7489300000000000000000000000000000000000000000000000000000000000000600000000000000000000000000000000000000000000000000000000000000640000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000697215cf0000000000000000000000006bc529dc7b81a031828ddce2bc419d01ff268c66000000000000000000000000000000000000000000000000000000000000016000000000000000000000000000000000000000000000000000000000000001c00000000000000000000000000000000000000000000000000000000000000220000000000000000000000000000000000000000000000000000000000000030000000000000000000000000000000000000000000000000000000000000003e000000000000000000000000000000000000000000000000000000000000004c00000000000000000000000006bc529dc7b81a031828ddce2bc419d01ff268c6600000000000000000000000000000000000000000000000000000000000005a08dd0c54e8e2d4918ad2ae17adcad316c00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000200000000000000000000000067336cec42645f55059eff241cb02ea5cc52ff8600000000000000000000000051c72848c68a965f66fa7a88855f9f7784502a7f000000000000000000000000000000000000000000000000000000000000000200000000000000000000000000000000000000000000000027d0330b6f19040400000000000000000000000000000000000000000000000027d0330b6f1904050000000000000000000000000000000000000000000000000000000000000002000000000000000000000000000000000000000000000000000000000000004000000000000000000000000000000000000000000000000000000000000000800000000000000000000000000000000000000000000000000000000000000001000000000000000000000000a0b86991c6218b36c1d19d4a2e9eb0ce3606eb480000000000000000000000000000000000000000000000000000000000000001000000000000000000000000a0b86991c6218b36c1d19d4a2e9eb0ce3606eb480000000000000000000000000000000000000000000000000000000000000002000000000000000000000000000000000000000000000000000000000000004000000000000000000000000000000000000000000000000000000000000000800000000000000000000000000000000000000000000000000000000000000001000000000000000000000000faba6f8e4a5e8ab82f62fe7c39859fa577269be30000000000000000000000000000000000000000000000000000000000000001000000000000000000000000faba6f8e4a5e8ab82f62fe7c39859fa577269be300000000000000000000000000000000000000000000000000000000000000020000000000000000000000000000000000000000000000000000000000000040000000000000000000000000000000000000000000000000000000000000008000000000000000000000000000000000000000000000000000000000000000010000000000000000000000000000000000000000000000000000000224cce24e000000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000002834ae5b200000000000000000000000000000000000000000000000000000000000000020000000000000000000000000000000000000000000000000000000000000040000000000000000000000000000000000000000000000000000000000000008000000000000000000000000000000000000000000000000000000000000000010000000000000000000000000000000000000000000005af1d63497a5be7d1b500000000000000000000000000000000000000000000000000000000000000010000000000000000000000000000000000000000000006a97976ceb39a18c1ed00000000000000000000000000000000000000000000000000000000000000040000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000200000000000000000000000000000000000000000000000000000000000000400000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000000004000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000041c41d5149290fc301bf2d936e80adc1a857ae230351b28d4c6d905d5cd4fcce5a333bff59c2130df099e8886b1101ed761adcc3510531aab3b40b40e17fd917991b000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000040000000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000000418df1f9cbfea2aea60a7e34a361e2521b2fd607373197784d8131f857a5888b48380a33803e87e32a7cb1f1ac3845d4a3229d61f74663c2547341e04f08759ce31b00000000000000000000000000000000000000000000000000000000000000").unwrap();
    let bebop_state = MockRFQState {
        quote_amount_in: None,
        quote_amount_out: amount_out.clone(),
        quote_data: HashMap::from([
            ("calldata".to_string(), bebop_calldata),
            (
                "partial_fill_offset".to_string(),
                Bytes::from(
                    partial_fill_offset
                        .to_be_bytes()
                        .to_vec(),
                ),
            ),
            (
                "tx_to".to_string(),
                Bytes::from_str("0xbbbbbBB520d69a9775E85b458C58c648259FAD5F").unwrap(),
            ),
        ]),
        ..Default::default()
    };

    let bebop_component = ProtocolComponent {
        id: String::from("bebop-rfq"),
        protocol_system: String::from("rfq:bebop"),
        static_attributes: HashMap::new(),
        ..Default::default()
    };

    let swap = Swap::new(
        bebop_component,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    )
    .with_estimated_amount_in(BigUint::from_str("20000000000").unwrap())
    .with_protocol_state(Arc::new(bebop_state));

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        user.clone(),
        user,
        token_in,
        token_out,
        amount_in,
        amount_out.clone(),
        // 2% below the quote
        &amount_out * BigUint::from(9800u64) / BigUint::from(10_000u64),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = hex::encode(&calldata);

    write_calldata_to_file("test_single_encoding_strategy_bebop_aggregate", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_bebop_partial_fill() {
    let user = Bytes::from_str("0xd2068e04cf586f76eece7ba5beb779d7bb1474a1").unwrap();
    let token_in = weth();
    let token_out = usdc();
    let runtime_amount_in = BigUint::from_str("10000000000000000000").unwrap();
    let estimated_amount_in = BigUint::from_str("19000000000000000000").unwrap();
    let signed_amount_in = BigUint::from_str("20000000000000000000").unwrap();
    // WETH uses 18 decimals and USDC uses 6, so amount_out cannot double as an input cap.
    let signed_amount_out = BigUint::from(20_000_000u64);
    let runtime_amount_out = BigUint::from(10_000_000u64);
    let partial_fill_offset = 2u64;

    let mut bebop_calldata = hex::decode("a2f74893").unwrap();
    bebop_calldata.extend_from_slice(&[0u8; 64]);
    bebop_calldata.extend_from_slice(&biguint_to_u256(&signed_amount_in).to_be_bytes::<32>());

    let bebop_state = MockRFQState {
        quote_amount_in: Some(signed_amount_in),
        quote_amount_out: signed_amount_out,
        quote_data: HashMap::from([
            ("calldata".to_string(), Bytes::from(bebop_calldata)),
            (
                "partial_fill_offset".to_string(),
                Bytes::from(
                    partial_fill_offset
                        .to_be_bytes()
                        .to_vec(),
                ),
            ),
            (
                "tx_to".to_string(),
                Bytes::from_str("0xbbbbbBB520d69a9775E85b458C58c648259FAD5F").unwrap(),
            ),
        ]),
        ..Default::default()
    };
    let bebop_component = ProtocolComponent {
        id: String::from("bebop-rfq"),
        protocol_system: String::from("rfq:bebop"),
        ..Default::default()
    };
    let swap = Swap::new(
        bebop_component,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    )
    .with_estimated_amount_in(estimated_amount_in)
    .with_protocol_state(Arc::new(bebop_state));
    let solution = Solution::new(
        user.clone(),
        user,
        token_in,
        token_out,
        runtime_amount_in,
        runtime_amount_out.clone(),
        &runtime_amount_out * BigUint::from(9800u64) / BigUint::from(10_000u64),
        vec![swap],
    );

    let encoded_solution = get_tycho_router_encoder(Chain::Ethereum)
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();
    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    write_calldata_to_file(
        "test_single_encoding_strategy_bebop_partial_fill",
        hex::encode(calldata).as_str(),
    );
}

#[test]
fn test_single_encoding_strategy_aqua0() {
    // Note: This test does not assert anything. It is only used to obtain integration test data
    // for the Solidity test that replays it at a pinned Arbitrum block.
    //
    // 10 USDG -> USDC through Aqua0's live V4 hook, with a binding quote Aqua0 signed for the
    // live Arbitrum Tycho Router at block 524997010 (deadline 1794908038). Never executed on chain.
    //
    //   USDG ───(rfq:aqua0)──> USDC

    let usdg = Bytes::from_str("0x004B506865409877C9fA29bfb1ebA929984B9bbC").unwrap();
    let usdc = Bytes::from_str("0xaf88d065e77c8cC2239327C5EDb3A432268e5831").unwrap();
    let router = Bytes::from_str("0x1B82e8C16Ce8E17535C9B6b8AD107f61b0b192B5").unwrap();
    let amount_in = BigUint::from(10_000_000u64);
    let amount_out = BigUint::from(9_863_840u64);
    let hook_data = Bytes::from_str(
        "0x02dfe74a2cb04a2c6a71d638e9f410dd0f3b846e3cf9c99f3239274c7fb4345b000000000000000000000000000000000000000000000000000000000000008000000000000000000000000000000000000000000000000000000000000002c00000000000000000000000000000000000000000000000000000000000000380000000000000000000000000000000000000000000000000000000000000022000000000000000000000000000000000000000000000000000000000000000204fc120e5bd771623ba0ce613570e4e0de177061c8a24057965f12ada5099235bd0c66cc0582655963e82a87d65ceb484e6125a90aec30c92bddf839ae129fa05d0c66cc0582655963e82a87d65ceb484e6125a90aec30c92bddf839ae129fa050000000000000000000000000000000000000000000000000000000000000001ffffffffffffffffffffffffffffffffffffffffffffffffffffffffff67698000000000000000000000000000000000000000000000000000000001000276a40000000000000000000000000000000000000000fff9bf71c1939e265a7315d7fdab7d29c6bb0d9b83bb6c3d1b2925fb5a5cc28d87b74737dd4a52bc8d3493ce000000000000000000000000000000000000000000000000000000006afc1f860000000000000000000000001b82e8c16ce8e17535c9b6b8ad107f61b0b192b5000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001800000000000000000000000000000000000000000000000000000000000000041637612da7d28faccb88582f16f005b3bd6fb0f6e7e2469104b2c2cb89aacc982300c6a015fa72fde3485485947b510d00325305380aa5971f4f9f5b881e60ea41b0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000010000000000000000000000009b080ef51af94d120ce7b23b9a375bc7b0f8a0440000000000000000000000000000000000000000000000000000000000000000fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffef0fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffe000000000000000000000000000000000000000000000000000000002c24d2620000000000000000000000000000000000000000000000000000000000000000",
    )
    .unwrap();

    let component = ProtocolComponent {
        id: "0xbf028d2f0703dfdca04c3acfa262018f07aeb37bf21470c64c4d7fec55b8d525".into(),
        protocol_system: "rfq:aqua0".into(),
        static_attributes: HashMap::from([
            ("key_lp_fee".into(), Bytes::from(100u32.to_be_bytes().to_vec())),
            ("tick_spacing".into(), Bytes::from(1i32.to_be_bytes().to_vec())),
            (
                "hooks".into(),
                Bytes::from_str("0x90a99a9c0B2Fe748e6600dc4A9A8b814292428C0").unwrap(),
            ),
        ]),
        ..Default::default()
    };
    let state = MockRFQState {
        quote_amount_in: Some(amount_in.clone()),
        quote_amount_out: amount_out.clone(),
        // The hook enforces the signed deadline inside the hook data when the calldata replays;
        // the client's copy of it only has to be unexpired to encode.
        quote_data: HashMap::from([
            ("hook_data".to_string(), hook_data),
            ("deadline_timestamp".to_string(), Bytes::from(u64::MAX.to_be_bytes().to_vec())),
        ]),
        level_amount_out: Some(amount_out.clone()),
        ..Default::default()
    };
    let swap = Swap::new(
        component,
        default_token(usdg.clone()),
        default_token(usdc.clone()),
        BigUint::ZERO,
    )
    .with_estimated_amount_in(amount_in.clone())
    .with_protocol_state(Arc::new(state));

    let registry = SwapEncoderRegistry::new_with_defaults(Chain::Arbitrum).unwrap();
    let encoder = TychoRouterEncoderBuilder::new()
        .chain(Chain::Arbitrum)
        .swap_encoder_registry(registry)
        .router_address(router)
        .build()
        .unwrap();
    let solution = Solution::new(
        alice_address(),
        alice_address(),
        usdg,
        usdc,
        amount_in,
        amount_out.clone(),
        amount_out,
        vec![swap],
    );
    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();
    let calldata = encode_tycho_router_call(
        Chain::Arbitrum.id(),
        &encoded_solution,
        &solution,
        &Bytes::zero(20),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    write_calldata_to_file("test_single_encoding_strategy_aqua0", encode(&calldata).as_str());
}

#[test]
fn test_single_encoding_strategy_hashflow() {
    // Note: This test does not assert anything. It is only used to obtain
    // integration test data for our router solidity test.
    //
    // Performs a swap from USDC to WBTC using Hashflow RFQ
    //
    //   USDC ───(Hashflow RFQ)──> WBTC

    let usdc = usdc();
    let wbtc = wbtc();

    // USDC -> WBTC via Hashflow RFQ using real order data
    let quote_amount_out = BigUint::from_str("5542168").unwrap();

    let hashflow_state = MockRFQState {
        quote_amount_in: None,
        quote_amount_out,
        quote_data: HashMap::from([
            (
                "pool".to_string(),
                Bytes::from_str("0x478eca1b93865dca0b9f325935eb123c8a4af011").unwrap(),
            ),
            (
                "external_account".to_string(),
                Bytes::from_str("0xbee3211ab312a8d065c4fef0247448e17a8da000").unwrap(),
            ),
            (
                "trader".to_string(),
                Bytes::from_str("0x6bc529dc7b81a031828ddce2bc419d01ff268c66").unwrap(),
            ),
            (
                // The market maker signed this quote with a random effective trader — the
                // shape the encoder produces.
                "effective_trader".to_string(),
                Bytes::from_str("0x00000000000000000000000000000000deadbeef").unwrap(),
            ),
            (
                "base_token".to_string(),
                Bytes::from_str("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48").unwrap(),
            ),
            (
                "quote_token".to_string(),
                Bytes::from_str("0x2260fac5e5542a773aa44fbcfedf7c193bc2c599").unwrap(),
            ),
            (
                "base_token_amount".to_string(),
                Bytes::from(biguint_to_u256(&BigUint::from(4308094737_u64)).to_be_bytes::<32>().to_vec()),
            ),
            (
                "quote_token_amount".to_string(),
                Bytes::from(biguint_to_u256(&BigUint::from(5542168_u64)).to_be_bytes::<32>().to_vec()),
            ),
            ("quote_expiry".to_string(), Bytes::from(biguint_to_u256(&BigUint::from(1789390875_u64)).to_be_bytes::<32>().to_vec())),
            ("nonce".to_string(), Bytes::from(biguint_to_u256(&BigUint::from(1789390830060_u64)).to_be_bytes::<32>().to_vec())),
            (
                "tx_id".to_string(),
                Bytes::from_str(
                    "0x125000064000640000001746eec160ffffffffffffff0031419a51f2fb6d0000",
                )
                    .unwrap(),
            ),
            ("signature".to_string(), Bytes::from_str("0xd2735a6a4143235222ee5ba1dad96a5a207e33cf00939ba142c4076f6b68e8887bfedd78fa9683f3ea2ba5377d97c7621f84ed4dfdcd2824ee9ad42d3bf7742c1b").unwrap()),
        ]),
        ..Default::default()
    };

    let hashflow_component = ProtocolComponent {
        id: String::from("hashflow-rfq"),
        protocol_system: String::from("rfq:hashflow"),
        ..Default::default()
    };

    let swap_usdc_wbtc = Swap::new(
        hashflow_component,
        default_token(usdc.clone()),
        default_token(wbtc.clone()),
        BigUint::ZERO,
    )
    .with_estimated_amount_in(BigUint::from_str("4308094737").unwrap())
    .with_protocol_state(Arc::new(hashflow_state));
    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        alice_address(),
        alice_address(),
        usdc,
        wbtc,
        BigUint::from_str("4308094737").unwrap(),
        BigUint::from_str("5542168").unwrap(),
        BigUint::from_str("5431325").unwrap(),
        vec![swap_usdc_wbtc],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_hashflow", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_fluid() {
    let fluid_dex = ProtocolComponent {
        id: String::from("0x1DD125C32e4B5086c63CC13B3cA02C4A2a61Fa9b"),
        protocol_system: String::from("fluid_v1"),
        ..Default::default()
    };
    let token_in = Bytes::from("0x9d39a5de30e57443bff2a8307a4256c8797a3497");
    let token_out = Bytes::from("0xdac17f958d2ee523a2206206994597c13d831ec7");
    let alice = Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap();
    let swap = Swap::new(
        fluid_dex,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        alice.clone(),
        alice,
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_fluid_v1", hex_calldata.as_str());
}

#[test]
fn test_sequential_encoding_strategy_fluid() {
    let fluid_dex_1 = ProtocolComponent {
        id: String::from("0x1DD125C32e4B5086c63CC13B3cA02C4A2a61Fa9b"),
        protocol_system: String::from("fluid_v1"),
        ..Default::default()
    };
    let fluid_dex_2 = ProtocolComponent {
        id: String::from("0xea734B615888c669667038D11950f44b177F15C0"),
        protocol_system: String::from("fluid_v1"),
        ..Default::default()
    };
    let token_in = Bytes::from("0x9d39a5de30e57443bff2a8307a4256c8797a3497");
    let usdt = Bytes::from("0xdac17f958d2ee523a2206206994597c13d831ec7");
    let token_out = Bytes::from("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48");
    let alice = Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap();
    let swap_1 = Swap::new(
        fluid_dex_1,
        default_token(token_in.clone()),
        default_token(usdt.clone()),
        BigUint::ZERO,
    );
    let swap_2 = Swap::new(
        fluid_dex_2,
        default_token(usdt),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        alice.clone(),
        alice,
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap_1, swap_2],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_sequential_encoding_strategy_fluid_v1", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_rocketpool_deposit() {
    // ETH -> (rocketpool) -> rETH
    // Based on real tx 0xe0f1db165b621cb1e50b629af9d47e064be464fbcc7f2bcba3df1d27dbb916be
    // at block 24480105 where 85 ETH was deposited for 73382345660413064855 rETH
    let rocketpool_pool = ProtocolComponent {
        id: String::from("0xae78736Cd615f374D3085123A210448E74Fc6393"),
        protocol_system: String::from("rocketpool"),
        ..Default::default()
    };
    let token_in = eth();
    let token_out = Bytes::from("0xae78736Cd615f374D3085123A210448E74Fc6393");
    let swap = Swap::new(
        rocketpool_pool,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from(85_000_000_000_000_000_000_u128),
        BigUint::from(73_382_345_660_413_064_855_u128),
        BigUint::from(71914698747204803557u128),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_single_encoding_strategy_rocketpool_deposit",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_single_encoding_strategy_rocketpool_burn() {
    // rETH -> (rocketpool) -> ETH
    // Block 24481338: user burned 2515686112138065226 rETH and received 2912504376202664754 ETH
    // We use `bob*` address as sender/receiver as Alice's address has a drainer deployed that
    // would interfere with the test when we send ETH back to her.
    let rocketpool_pool = ProtocolComponent {
        id: String::from("0xae78736Cd615f374D3085123A210448E74Fc6393"),
        protocol_system: String::from("rocketpool"),
        ..Default::default()
    };
    let token_in = Bytes::from("0xae78736Cd615f374D3085123A210448E74Fc6393");
    let token_out = eth();
    let swap = Swap::new(
        rocketpool_pool,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0x9964bff29baa37b47604f3f3f51f3b3c5149d6de").unwrap(),
        Bytes::from_str("0x9964bff29baa37b47604f3f3f51f3b3c5149d6de").unwrap(),
        token_in,
        token_out,
        BigUint::from(2_515_686_112_138_065_226_u128),
        BigUint::from(2_912_504_376_202_664_754_u128),
        BigUint::from(2854254288678611458u128),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_rocketpool_burn", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_bopamm_weth_usdc() {
    // WETH -> (BopAMM) -> USDC
    // Amount stays below the committed lane size at the test fork block
    // (~0.646 WETH for book 0 at block 25266710).
    let token_in = weth();
    let token_out = usdc();

    let swap = Swap::new(
        ProtocolComponent {
            id: String::from("0xdb13ad0fcd134e9c48f2fdaea8f6751a0f5349ca000000000000000000000000"),
            protocol_system: String::from("vm:bopamm"),
            ..Default::default()
        },
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);
    let solution = Solution::new(
        alice_address(),
        alice_address(),
        token_in,
        token_out,
        BigUint::from_str("100000000000000000").unwrap(),
        BigUint::from(160_000_000_u64),
        BigUint::from(156800000u64),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_bopamm_weth_usdc", hex_calldata.as_str());
}

fn dollarstore_component(id: &str) -> ProtocolComponent {
    ProtocolComponent {
        id: String::from(id),
        protocol_system: String::from("dollarstore"),
        ..Default::default()
    }
}

/// keccak256(store, USDC, USDG): the USDC/USDG pair on the DollarStore spoke.
const DOLLARSTORE_USDC_USDG: &str =
    "0x097cc630397efe83d759e75de6f9f996bb350abdd015a099f837a2a69c42d5e4";
/// keccak256(store, USDC, USDS): the USDC/USDS pair on the DollarStore hub.
const DOLLARSTORE_USDC_USDS: &str =
    "0x48883064a1a16978e8857f235d726998fd83be81c77ef5303f7b5d151b7e0b1a";

/// Writes the router calldata of `solution` on Ethereum. A `client_fee_units` fee has its terms
/// signed by `get_signer()`; `None` takes no fee and signs nothing.
fn write_ethereum_calldata(name: &str, solution: &Solution, client_fee_units: Option<u32>) {
    let signer = client_fee_units.map(|_| get_signer());
    write_solution_calldata(name, eth_chain(), solution, signer, client_fee_units.unwrap_or(0));
}

/// Writes, with `write_ethereum_calldata`, a route from Alice to Alice through `hops`: a
/// DollarStore pair and the tokens in and out of each hop. The expected output is the route's
/// output before any client fee; DollarStore swaps whole units 1:1.
fn write_dollarstore_calldata(
    name: &str,
    hops: Vec<(&str, Bytes, Bytes)>,
    amount_in: BigUint,
    expected_amount_out: BigUint,
    min_amount_out: BigUint,
    client_fee_units: Option<u32>,
) {
    let token_in = hops[0].1.clone();
    let token_out = hops[hops.len() - 1].2.clone();
    let swaps = hops
        .into_iter()
        .map(|(pair, hop_in, hop_out)| {
            Swap::new(
                dollarstore_component(pair),
                default_token(hop_in),
                default_token(hop_out),
                BigUint::ZERO,
            )
        })
        .collect();
    let solution = Solution::new(
        alice_address(),
        alice_address(),
        token_in,
        token_out,
        amount_in,
        expected_amount_out,
        min_amount_out,
        swaps,
    );
    write_ethereum_calldata(name, &solution, client_fee_units);
}

/// DollarStore routes without a client fee. Each pays 10,000 out 1:1, so the minimum is the whole
/// output.
#[rstest::rstest]
// USDC -> (DollarStore spoke) -> USDG.
#[case::usdc_usdg(
    "test_single_encoding_strategy_dollarstore_usdc_usdg",
    vec![(DOLLARSTORE_USDC_USDG, usdc(), usdg())],
    "10000000000"
)]
// USDS -> (DollarStore hub) -> USDC with 123 wei past whole units: the store takes the whole units
// and the remainder stays at the router.
#[case::usds_usdc_sub_unit(
    "test_single_encoding_strategy_dollarstore_usds_usdc_sub_unit",
    vec![(DOLLARSTORE_USDC_USDS, usds(), usdc())],
    "10000000000000000000123"
)]
// USDS -> (DollarStore hub) -> USDC -> (DollarStore spoke) -> USDG.
#[case::usds_usdc_usdg(
    "test_sequential_encoding_strategy_dollarstore_usds_usdc_usdg",
    vec![(DOLLARSTORE_USDC_USDS, usds(), usdc()), (DOLLARSTORE_USDC_USDG, usdc(), usdg())],
    "10000000000000000000000"
)]
fn test_encoding_strategy_dollarstore(
    #[case] name: &str,
    #[case] hops: Vec<(&str, Bytes, Bytes)>,
    #[case] amount_in: &str,
) {
    let out = BigUint::from(10_000_000_000_u64);
    write_dollarstore_calldata(
        name,
        hops,
        BigUint::from_str(amount_in).unwrap(),
        out.clone(),
        out,
        None,
    );
}

/// USDC -> (DollarStore) -> USDG, 10,000 USDC in and out, with the client taking 1% (100 USDG)
/// into the router's vault. The minimum output is exactly what Alice then receives, so the
/// slippage check binds: `binding_min` writes it, and `one_above` asks for one unit more, which the
/// router refuses.
#[rstest::rstest]
#[case::binding_min(
    "test_single_encoding_strategy_dollarstore_usdc_usdg_with_client_fee",
    9_900_000_000
)]
#[case::one_above(
    "test_single_encoding_strategy_dollarstore_usdc_usdg_min_out_one_above",
    9_900_000_001
)]
fn test_single_encoding_strategy_dollarstore_client_fee(
    #[case] name: &str,
    #[case] min_amount_out: u64,
) {
    write_dollarstore_calldata(
        name,
        vec![(DOLLARSTORE_USDC_USDG, usdc(), usdg())],
        BigUint::from(10_000_000_000_u64),
        BigUint::from(10_000_000_000_u64),
        BigUint::from(min_amount_out),
        Some(ONE_PERCENT_IN_FEE_UNITS),
    );
}

/// USDC -> USDS, 10,000 USDC split 60% through the DollarStore hub and the rest through Sky's
/// `UsdsPsmWrapper`; both pay 1:1, so the minimum is the whole 10,000 USDS.
#[test]
fn test_split_encoding_strategy_dollarstore_sky_usdc_usds() {
    let wrapper = sky_component(
        "0xa188eec8f81263234da3622a406892f3d630f98c",
        "psm_wrapper",
        "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
    );
    let swaps = vec![
        Swap::new(
            dollarstore_component(DOLLARSTORE_USDC_USDS),
            default_token(usdc()),
            default_token(usds()),
            BigUint::ZERO,
        )
        .with_split(0.6),
        Swap::new(wrapper, default_token(usdc()), default_token(usds()), BigUint::ZERO),
    ];
    let out = BigUint::from_str("10000000000000000000000").unwrap();
    let solution = Solution::new(
        alice_address(),
        alice_address(),
        usdc(),
        usds(),
        BigUint::from(10_000_000_000_u64),
        out.clone(),
        out,
        swaps,
    );
    write_ethereum_calldata(
        "test_split_encoding_strategy_dollarstore_sky_usdc_usds",
        &solution,
        None,
    );
}

fn ring_swap_v2_component() -> ProtocolComponent {
    let mut static_attributes = HashMap::new();
    static_attributes.insert(
        "fw_token0".to_string(),
        Bytes::from_str("0x8A6fe57C08C84e0f4eE97aAe68a62e820a37d259").unwrap(),
    );
    static_attributes.insert(
        "fw_token1".to_string(),
        Bytes::from_str("0xa250CC729Bb3323e7933022a67B52200fE354767").unwrap(),
    );
    static_attributes.insert(
        "underlying_token0".to_string(),
        Bytes::from_str("0x6B175474E89094C44Da98b954EedeAC495271d0F").unwrap(),
    );
    static_attributes.insert(
        "underlying_token1".to_string(),
        Bytes::from_str("0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2").unwrap(),
    );

    ProtocolComponent {
        id: String::from("0x68C498Df05982d635914ee0Ae6501C749A78B473"),
        protocol_system: "ring_swap_v2".to_string(),
        static_attributes,
        ..Default::default()
    }
}

#[test]
fn test_single_encoding_strategy_ring_swap_v2() {
    let token_in = dai();
    let token_out = weth();
    let swap = Swap::new(
        ring_swap_v2_component(),
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);
    let solution = Solution::new(
        alice_address(),
        alice_address(),
        token_in,
        token_out,
        BigUint::from_str("100000000000000000000").unwrap(),
        BigUint::from(1_u64),
        BigUint::from(1_u64),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_ring_swap_v2", hex_calldata.as_str());
}

#[test]
fn test_sequential_encoding_strategy_uniswap_v2_ring_swap_v2() {
    let token_in = usdc();
    let intermediate = dai();
    let token_out = weth();

    let uniswap_v2_swap = Swap::new(
        ProtocolComponent {
            id: String::from("0xAE461cA67B15dc8dc81CE7615e0320dA1A9aB8D5"),
            protocol_system: "uniswap_v2".to_string(),
            ..Default::default()
        },
        default_token(token_in.clone()),
        default_token(intermediate.clone()),
        BigUint::ZERO,
    );
    let ring_swap = Swap::new(
        ring_swap_v2_component(),
        default_token(intermediate),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);
    let solution = Solution::new(
        alice_address(),
        alice_address(),
        token_in,
        token_out,
        BigUint::from_str("100000000").unwrap(),
        BigUint::from(1_u64),
        BigUint::from(1_u64),
        vec![uniswap_v2_swap, ring_swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_sequential_encoding_strategy_uniswap_v2_ring_swap_v2",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_single_encoding_strategy_fermiswap_usdt_usdc() {
    // USDT -> (FermiSwap) -> USDC
    let token_in = usdt();
    let token_out = usdc();

    let swap = Swap::new(
        ProtocolComponent {
            id: String::from("0x7c85004568584fbf3665f41ebe85146ee0483587d65d9ea5a56c79816bb720d0"),
            protocol_system: String::from("vm:fermiswap"),
            ..Default::default()
        },
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);
    let solution = Solution::new(
        alice_address(),
        alice_address(),
        token_in,
        token_out,
        BigUint::from_str("168_143_666_903").unwrap(),
        BigUint::from(167_996_000_000_u64),
        BigUint::from(167_000_000_000_u64),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_single_encoding_strategy_fermiswap_usdt_usdc",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_single_encoding_strategy_propamm_weth_usdc() {
    // WETH -> (generic IPropAMM pAMM fed by the price level stream) -> USDC
    let token_in = weth();
    let token_out = usdc();

    // The mock pAMM address used by the PropAMMRouterTest Foundry test.
    let pamm = "1111111111111111111111111111111111111111";
    let swap = Swap::new(
        ProtocolComponent {
            // The id the price level stream produces: pamm ++ token0 ++ token1.
            id: format!(
                "0x{pamm}a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"
            ),
            protocol_system: String::from("pricelevelstream:kipseli"),
            static_attributes: HashMap::from([(
                "pamm_address".to_string(),
                Bytes::from_str(pamm).unwrap(),
            )]),
            ..Default::default()
        },
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);
    let solution = Solution::new(
        alice_address(),
        alice_address(),
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        // The mock pAMM pays a fixed 2000 USDC per WETH.
        BigUint::from(1_000_000_000_u64),
        BigUint::from(1_000_000_000_u64),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_single_encoding_strategy_propamm_weth_usdc",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_single_encoding_strategy_biconomy_weth_usdc() {
    // WETH -> (Biconomy PropAMM venue, push-payment IPropAMM) -> USDC
    let token_in = weth_on_base();
    let token_out = usdc_on_base();

    // The mock venue address used by the BiconomyRouterTest Foundry test.
    let venue = "2222222222222222222222222222222222222222";
    let swap = Swap::new(
        ProtocolComponent {
            id: format!("0x{venue}"),
            protocol_system: String::from("biconomy"),
            static_attributes: HashMap::from([(
                "pamm_address".to_string(),
                Bytes::from_str(venue).unwrap(),
            )]),
            ..Default::default()
        },
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Base);
    let solution = Solution::new(
        alice_address(),
        alice_address(),
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        // The mock venue pays a fixed 2000 USDC per WETH.
        BigUint::from(1_000_000_000_u64),
        BigUint::from(1_000_000_000_u64),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        Chain::Base.id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_single_encoding_strategy_biconomy_weth_usdc",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_single_encoding_strategy_fallback_usdc_weth() {
    let token_in = usdc();
    let token_out = weth();
    let pamm = "1111111111111111111111111111111111111111";
    let pool = "88e6a0c2ddd26feeb64f039a2c41296fcb3f5640";
    let swap = Swap::new(
        ProtocolComponent {
            id: format!(
                "0x{pamm}a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"
            ),
            protocol_system: String::from("fallback:kipseli"),
            static_attributes: HashMap::from([(
                "pamm_address".to_string(),
                Bytes::from_str(pamm).unwrap(),
            )]),
            ..Default::default()
        },
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    )
    .with_user_data(Bytes::from(
        format!(r#"{{"fallback_protocol":"uniswap_v3","pool":"0x{pool}"}}"#).as_bytes(),
    ));

    let encoder = get_tycho_router_encoder(Chain::Ethereum);
    let solution = Solution::new(
        alice_address(),
        alice_address(),
        token_in,
        token_out,
        BigUint::from(10_000_000_000_u64),
        BigUint::from(1_000_000_000_000_000_000_u64),
        BigUint::from(1_000_000_000_000_000_000_u64),
        vec![swap],
    );
    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();
    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    write_calldata_to_file(
        "test_single_encoding_strategy_fallback_usdc_weth",
        encode(&calldata).as_str(),
    );
}

/// The `sushiswap_v2` fork name resolves to the Uniswap V2 fallback path. Encodes a real
/// SushiSwap USDC/WETH pair so the Solidity side proves the alias fills end-to-end.
#[test]
fn test_single_encoding_strategy_fallback_sushiswap_v2_alias() {
    let token_in = usdc();
    let token_out = weth();
    let pamm = "1111111111111111111111111111111111111111";
    // SushiSwap USDC/WETH V2 pair on Ethereum mainnet.
    let pair = "397ff1542f962076d0bfe58ea045ffa2d347aca0";
    let swap = Swap::new(
        ProtocolComponent {
            id: format!(
                "0x{pamm}a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"
            ),
            protocol_system: String::from("fallback:kipseli"),
            static_attributes: HashMap::from([(
                "pamm_address".to_string(),
                Bytes::from_str(pamm).unwrap(),
            )]),
            ..Default::default()
        },
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    )
    .with_user_data(Bytes::from(
        format!(r#"{{"fallback_protocol":"sushiswap_v2","pair":"0x{pair}","fee_bps":30}}"#).as_bytes(),
    ));

    let encoder = get_tycho_router_encoder(Chain::Ethereum);
    let solution = Solution::new(
        alice_address(),
        alice_address(),
        token_in,
        token_out,
        BigUint::from(10_000_000_000_u64),
        BigUint::from(1_000_000_000_000_000_000_u64),
        BigUint::from(1_000_000_000_000_000_000_u64),
        vec![swap],
    );
    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();
    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    write_calldata_to_file(
        "test_single_encoding_strategy_fallback_sushiswap_v2_alias",
        encode(&calldata).as_str(),
    );
}

#[test]
fn test_single_encoding_strategy_slipstreams() {
    // WETH -> (Slipstreams) -> USDC
    let static_attributes = HashMap::from([(
        "tick_spacing".to_string(),
        Bytes::from(BigInt::from(100).to_signed_bytes_be()),
    )]);

    let slipstreams_pool = ProtocolComponent {
        id: String::from("0xb2cc224c1c9feE385f8ad6a55b4d94E92359DC59"),
        protocol_system: String::from("aerodrome_slipstreams"),
        static_attributes,
        ..Default::default()
    };
    let token_in = weth_on_base();
    let token_out = usdc_on_base();
    let swap = Swap::new(
        slipstreams_pool,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Base);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_slipstreams", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_aero_cl() {
    // WETH -> (AERO CL) -> cbBTC
    let pool = ProtocolComponent {
        id: String::from("0xbb5507daae822ba89c4da61bbfdf4b49a1666bac"),
        protocol_system: String::from("aero_cl"),
        static_attributes: HashMap::from([(
            "tick_spacing".to_string(),
            Bytes::from(BigInt::from(10).to_signed_bytes_be()),
        )]),
        ..Default::default()
    };
    let weth = weth_on_base();
    let cbbtc = cbbtc_on_base();
    let swap =
        Swap::new(pool, default_token(weth.clone()), default_token(cbbtc.clone()), BigUint::ZERO);

    let encoder = get_tycho_router_encoder(Chain::Base);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        weth,
        cbbtc,
        BigUint::from_str("10000000000000000").unwrap(),
        BigUint::from_str("1").unwrap(),
        BigUint::from_str("1").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_aero_cl", hex_calldata.as_str());
}

#[test]
fn test_sequential_encoding_strategy_aero_cl() {
    // WETH -> (AERO CL) -> USDC -> (AERO CL) -> cbBTC
    let weth_usdc_pool = ProtocolComponent {
        id: String::from("0x4a7af46bc8abc00048c6c7920a1488daf568366c"),
        protocol_system: String::from("aero_cl"),
        static_attributes: HashMap::from([(
            "tick_spacing".to_string(),
            Bytes::from(BigInt::from(50).to_signed_bytes_be()),
        )]),
        ..Default::default()
    };
    let usdc_cbbtc_pool = ProtocolComponent {
        id: String::from("0x784e539f15ca2d19449a6311c5dab6cf37d8f1ba"),
        protocol_system: String::from("aero_cl"),
        static_attributes: HashMap::from([(
            "tick_spacing".to_string(),
            Bytes::from(BigInt::from(100).to_signed_bytes_be()),
        )]),
        ..Default::default()
    };
    let weth = weth_on_base();
    let usdc = usdc_on_base();
    let cbbtc = cbbtc_on_base();
    let swap1 = Swap::new(
        weth_usdc_pool,
        default_token(weth.clone()),
        default_token(usdc.clone()),
        BigUint::ZERO,
    );
    let swap2 = Swap::new(
        usdc_cbbtc_pool,
        default_token(usdc),
        default_token(cbbtc.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Base);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        weth,
        cbbtc,
        BigUint::from_str("10000000000000000").unwrap(),
        BigUint::from_str("1").unwrap(),
        BigUint::from_str("1").unwrap(),
        vec![swap1, swap2],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_sequential_encoding_strategy_aero_cl", hex_calldata.as_str());
}

#[test]
fn test_sequential_encoding_strategy_slipstreams() {
    // WETH -> (Slipstreams) -> USDC -> (Slipstreams) -> cbBTC
    let slipstreams_weth_usdc_pool = ProtocolComponent {
        id: String::from("0xb2cc224c1c9feE385f8ad6a55b4d94E92359DC59"),
        protocol_system: String::from("aerodrome_slipstreams"),
        static_attributes: HashMap::from([(
            "tick_spacing".to_string(),
            Bytes::from(BigInt::from(100).to_signed_bytes_be()),
        )]),
        ..Default::default()
    };
    let weth = weth_on_base();
    let usdc = usdc_on_base();
    let swap1 = Swap::new(
        slipstreams_weth_usdc_pool,
        default_token(weth.clone()),
        default_token(usdc.clone()),
        BigUint::ZERO,
    );
    let slipstreams_cbbtc_usdc_pool = ProtocolComponent {
        id: String::from("0x4e962BB3889Bf030368F56810A9c96B83CB3E778"),
        protocol_system: String::from("aerodrome_slipstreams"),
        static_attributes: HashMap::from([(
            "tick_spacing".to_string(),
            Bytes::from(BigInt::from(100).to_signed_bytes_be()),
        )]),
        ..Default::default()
    };
    let btc = cbbtc_on_base();
    let swap2 = Swap::new(
        slipstreams_cbbtc_usdc_pool,
        default_token(usdc),
        default_token(btc.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Base);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        weth,
        btc,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap1, swap2],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_sequential_encoding_strategy_slipstreams", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_aerodrome_v1() {
    // tBTC -> (Aerodrome V1) -> USDbC
    let aerodrome_v1_volatile_pool = ProtocolComponent {
        id: String::from("0x723aef6543aece026a15662be4d3fb3424d502a9"),
        protocol_system: String::from("aerodrome_v1"),
        ..Default::default()
    };
    let token_in = Bytes::from("0x236aa50979d5f3de3bd1eeb40e81137f22ab794b");
    let token_out = Bytes::from("0xd9aaec86b65d86f6a7b5b1b0c42ffa531710b6ca");
    let swap = Swap::new(
        aerodrome_v1_volatile_pool,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Base);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from_str("10000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_aerodrome_v1", hex_calldata.as_str());
}

#[test]
fn test_sequential_encoding_strategy_aerodrome_v1() {
    // DOLA -> (Aerodrome V1) -> USDbC -> (Aerodrome V1) -> tBTC
    let aerodrome_v1_stable_pool = ProtocolComponent {
        id: String::from("0x0b25c51637c43decd6cc1c1e3da4518d54ddb528"),
        protocol_system: String::from("aerodrome_v1"),
        ..Default::default()
    };
    let aerodrome_v1_volatile_pool = ProtocolComponent {
        id: String::from("0x723aef6543aece026a15662be4d3fb3424d502a9"),
        protocol_system: String::from("aerodrome_v1"),
        ..Default::default()
    };
    let dola = Bytes::from("0x4621b7a9c75199271f773ebd9a499dbd165c3191");
    let usdbc = Bytes::from("0xd9aaec86b65d86f6a7b5b1b0c42ffa531710b6ca");
    let tbtc = Bytes::from("0x236aa50979d5f3de3bd1eeb40e81137f22ab794b");
    let swap1 = Swap::new(
        aerodrome_v1_stable_pool,
        default_token(dola.clone()),
        default_token(usdbc.clone()),
        BigUint::ZERO,
    );
    let swap2 = Swap::new(
        aerodrome_v1_volatile_pool,
        default_token(usdbc),
        default_token(tbtc.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Base);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        dola,
        tbtc,
        BigUint::from_str("10000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap1, swap2],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_sequential_encoding_strategy_aerodrome_v1", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_aero_basic() {
    // WETH -> (AERO basic volatile) -> USDC
    let weth_usdc_pool = ProtocolComponent {
        id: String::from("0x800eb395b577b234c5065c8e0ccb0f3a1401b2c2"),
        protocol_system: String::from("aero_basic"),
        ..Default::default()
    };
    let weth = weth_on_base();
    let usdc = usdc_on_base();
    let swap = Swap::new(
        weth_usdc_pool,
        default_token(weth.clone()),
        default_token(usdc.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Base);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        weth,
        usdc,
        BigUint::from_str("10000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_aero_basic", hex_calldata.as_str());
}

#[test]
fn test_sequential_encoding_strategy_aero_basic() {
    // DOLA -> (AERO basic stable) -> USDC -> (AERO basic volatile) -> WETH
    let dola_usdc_pool = ProtocolComponent {
        id: String::from("0x9bfc7e23feefee8cf08ba544e7cd5c28c79f1679"),
        protocol_system: String::from("aero_basic"),
        ..Default::default()
    };
    let weth_usdc_pool = ProtocolComponent {
        id: String::from("0x800eb395b577b234c5065c8e0ccb0f3a1401b2c2"),
        protocol_system: String::from("aero_basic"),
        ..Default::default()
    };
    let dola = Bytes::from("0x4621b7a9c75199271f773ebd9a499dbd165c3191");
    let usdc = usdc_on_base();
    let weth = weth_on_base();
    let swap1 = Swap::new(
        dola_usdc_pool,
        default_token(dola.clone()),
        default_token(usdc.clone()),
        BigUint::ZERO,
    );
    let swap2 =
        Swap::new(weth_usdc_pool, default_token(usdc), default_token(weth.clone()), BigUint::ZERO);

    let encoder = get_tycho_router_encoder(Chain::Base);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        dola,
        weth,
        BigUint::from_str("100000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap1, swap2],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_sequential_encoding_strategy_aero_basic", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_erc4626() {
    // WETH -> (ERC4626) -> spETH
    let erc4626_pool = ProtocolComponent {
        id: String::from("0xfE6eb3b609a7C8352A241f7F3A21CEA4e9209B8f"),
        protocol_system: String::from("erc4626"),
        ..Default::default()
    };
    let token_in = Bytes::from("0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
    let token_out = Bytes::from("0xfE6eb3b609a7C8352A241f7F3A21CEA4e9209B8f");
    let swap = Swap::new(
        erc4626_pool,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_erc4626", hex_calldata.as_str());
}

#[test]
fn test_sequential_encoding_strategy_erc4626() {
    // spUSDC -> (ERC4626) -> USDC -> (ERC4626) -> sUSDC
    let spusdc_pool = ProtocolComponent {
        id: String::from("0x28b3a8fb53b741a8fd78c0fb9a6b2393d896a43d"),
        protocol_system: String::from("erc4626"),
        ..Default::default()
    };
    let sp_usdc = Bytes::from("0x28b3a8fb53b741a8fd78c0fb9a6b2393d896a43d");
    let usdc = Bytes::from("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48");
    let swap1 = Swap::new(
        spusdc_pool,
        default_token(sp_usdc.clone()),
        default_token(usdc.clone()),
        BigUint::ZERO,
    );
    let susdc_pool = ProtocolComponent {
        id: String::from("0xbc65ad17c5c0a2a4d159fa5a503f4992c7b545fe"),
        protocol_system: String::from("erc4626"),
        ..Default::default()
    };
    let susdc = Bytes::from("0xbc65ad17c5c0a2a4d159fa5a503f4992c7b545fe");
    let swap2 =
        Swap::new(susdc_pool, default_token(usdc), default_token(susdc.clone()), BigUint::ZERO);

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        sp_usdc,
        susdc,
        BigUint::from_str("100_000_000").unwrap(),
        BigUint::from_str("90_000000000000000000").unwrap(),
        BigUint::from_str("88200000000000000000").unwrap(),
        vec![swap1, swap2],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_sequential_encoding_strategy_erc4626", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_lido_v4_submit() {
    // ETH -> (lido_v4) -> stETH
    let steth = Bytes::from("0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84");
    let component = ProtocolComponent {
        id: String::from("0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84"),
        protocol_system: String::from("lido_v4"),
        ..Default::default()
    };
    let swap =
        Swap::new(component, default_token(eth()), default_token(steth.clone()), BigUint::ZERO);

    let encoder = get_tycho_router_encoder(Chain::Ethereum);
    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        eth(),
        steth,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000000000000000000").unwrap(),
        BigUint::from_str("900000000000000000").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_lido_v4_submit", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_lido_v4_submit_and_wrap() {
    // ETH -> (lido_v4) -> wstETH, through wstETH's receive() shortcut
    let wsteth = Bytes::from("0x7f39C581F595B53c5cb19bD0b3f8dA6c935E2Ca0");
    let component = ProtocolComponent {
        id: String::from("0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84"),
        protocol_system: String::from("lido_v4"),
        ..Default::default()
    };
    let swap =
        Swap::new(component, default_token(eth()), default_token(wsteth.clone()), BigUint::ZERO);

    let encoder = get_tycho_router_encoder(Chain::Ethereum);
    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        eth(),
        wsteth,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("800000000000000000").unwrap(),
        BigUint::from_str("700000000000000000").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_single_encoding_strategy_lido_v4_submit_and_wrap",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_single_encoding_strategy_lido_v4_wrap() {
    // stETH -> (lido_v4) -> wstETH
    let steth = Bytes::from("0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84");
    let wsteth = Bytes::from("0x7f39C581F595B53c5cb19bD0b3f8dA6c935E2Ca0");
    let component = ProtocolComponent {
        id: String::from("0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84"),
        protocol_system: String::from("lido_v4"),
        ..Default::default()
    };
    let swap = Swap::new(
        component,
        default_token(steth.clone()),
        default_token(wsteth.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);
    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        steth,
        wsteth,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("900000000000000000").unwrap(),
        BigUint::from_str("800000000000000000").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_lido_v4_wrap", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_lido_v4_unwrap() {
    // wstETH -> (lido_v4) -> stETH
    let steth = Bytes::from("0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84");
    let wsteth = Bytes::from("0x7f39C581F595B53c5cb19bD0b3f8dA6c935E2Ca0");
    let component = ProtocolComponent {
        id: String::from("0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84"),
        protocol_system: String::from("lido_v4"),
        ..Default::default()
    };
    let swap = Swap::new(
        component,
        default_token(wsteth.clone()),
        default_token(steth.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);
    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        wsteth,
        steth,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1100000000000000000").unwrap(),
        BigUint::from_str("1000000000000000000").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_lido_v4_unwrap", hex_calldata.as_str());
}

#[test]
fn test_sequential_encoding_strategy_lido_v4_submit_then_wrap() {
    // ETH -> (lido_v4) -> stETH -> (lido_v4) -> wstETH
    let steth = Bytes::from("0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84");
    let wsteth = Bytes::from("0x7f39C581F595B53c5cb19bD0b3f8dA6c935E2Ca0");
    let submit_pool = ProtocolComponent {
        id: String::from("0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84"),
        protocol_system: String::from("lido_v4"),
        ..Default::default()
    };
    let wrap_pool = ProtocolComponent {
        id: String::from("0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84"),
        protocol_system: String::from("lido_v4"),
        ..Default::default()
    };
    let swap1 =
        Swap::new(submit_pool, default_token(eth()), default_token(steth.clone()), BigUint::ZERO);
    let swap2 =
        Swap::new(wrap_pool, default_token(steth), default_token(wsteth.clone()), BigUint::ZERO);

    let encoder = get_tycho_router_encoder(Chain::Ethereum);
    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        eth(),
        wsteth,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("900000000000000000").unwrap(),
        BigUint::from_str("800000000000000000").unwrap(),
        vec![swap1, swap2],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_sequential_encoding_strategy_lido_v4_submit_then_wrap",
        hex_calldata.as_str(),
    );
}

#[test]
#[ignore = "requires ANGSTROM_API_KEY"]
fn test_single_swap_with_univ4_angstrom() {
    //  USDC ─── (USV4-angstrom) ──> WETH

    #[expect(
        clippy::let_underscore_must_use,
        reason = "a missing .env file is normal; the variables may come from the environment"
    )]
    let _ = dotenvy::dotenv();

    let weth = weth();
    let usdc = usdc();

    // USDC -> WETH (Uniswap v4 with Angstrom hook)
    let angstrom_hook = Bytes::from("0x0000000aa232009084Bd71A5797d089AA4Edfad4");
    let mut usdc_weth_attributes: HashMap<String, Bytes> = HashMap::new();
    usdc_weth_attributes.insert("key_lp_fee".into(), Bytes::from("0x800000")); // 8388608
    usdc_weth_attributes.insert("tick_spacing".into(), Bytes::from("0x0a")); // 10
    usdc_weth_attributes.insert("hooks".into(), angstrom_hook);
    let swap = Swap::new(
        ProtocolComponent {
            id: "0x000000000004444c5dc75cB358380D2e3dE08A90".to_string(),
            protocol_system: "uniswap_v4_hooks".to_string(),
            static_attributes: usdc_weth_attributes,
            ..Default::default()
        },
        default_token(usdc.clone()),
        default_token(weth.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        alice_address(),
        alice_address(),
        usdc,
        weth,
        BigUint::from_str("100000000").unwrap(), // 100 USDC (6 decimals)
        BigUint::from_str("99574171").unwrap(),
        BigUint::from_str("97582687").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        Some(get_signer()),
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    let hex_calldata = encode(&calldata);

    // The angstrom attestation adds calldata at the end. If they are not being encoded the
    // following assert would fail
    assert_eq!(hex_calldata[904..].len(), 1152);
}

#[test]
fn test_single_encoding_strategy_weth_wrap() {
    let wrap_executor =
        ProtocolComponent { protocol_system: String::from("native_wrapper"), ..Default::default() };
    let token_in = eth();
    let token_out = weth();
    let swap = Swap::new(
        wrap_executor,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        alice_address(),
        alice_address(),
        token_in,
        token_out,
        BigUint::from(1_000_000_000_000_000_000_u128),
        BigUint::from(1_000_000_000_000_000_000_u128),
        BigUint::from(980000000000000000u128),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_wrap_wrapping", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_weth_unwrap() {
    let wrap_executor =
        ProtocolComponent { protocol_system: String::from("native_wrapper"), ..Default::default() };
    let token_in = weth();
    let token_out = eth();
    let swap = Swap::new(
        wrap_executor,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0x9964bff29baa37b47604f3f3f51f3b3c5149d6de").unwrap(),
        Bytes::from_str("0x9964bff29baa37b47604f3f3f51f3b3c5149d6de").unwrap(),
        token_in,
        token_out,
        BigUint::from(1_000_000_000_000_000_000_u128),
        BigUint::from(1_000_000_000_000_000_000_u128),
        BigUint::from(980000000000000000u128),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_wrap_unwrapping", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_ekubo_v3() {
    //   ETH ──(EKUBO V3)──> USDC

    let token_in = eth();
    let token_out = usdc(); // USDC

    let static_attributes = HashMap::from([
        ("fee".to_string(), Bytes::from(0_u64)),
        ("pool_type_config".to_string(), Bytes::from(0_u32)),
        ("extension".to_string(), Bytes::from("0x517E506700271AEa091b02f42756F5E174Af5230")), /* Oracle */
    ]);

    let component = ProtocolComponent {
        // All Ekubo swaps go through the core contract - not necessary to specify pool
        // id for test
        protocol_system: "ekubo_v3".to_string(),
        static_attributes,
        ..Default::default()
    };

    let swap = Swap::new(
        component,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_ekubo_v3", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_ekubo_v3_mev_capture_v21() {
    //   USDC ──(EKUBO V3, MEVCapture v2.1)──> USDT
    //
    // The pool is created on the fork by the Solidity test; the checked amount is the
    // tycho-simulation quote of that pool's state, so any shortfall reverts.

    let token_in = usdc();
    let token_out = usdt();

    let static_attributes = HashMap::from([
        ("fee".to_string(), Bytes::from(0x0020_c49b_a5e3_53f7_u64)), /* 0.05% as a 0.64 fraction */
        ("pool_type_config".to_string(), Bytes::from_str("0x800003e8").unwrap()), /* tick spacing = 1000 */
        (
            "extension".to_string(),
            Bytes::from_str("0x51f831c23fa4051862881Ef8EfC0c3C37905Ce49").unwrap(), /* MEVCapture v2.1 */
        ),
    ]);

    let component = ProtocolComponent {
        protocol_system: "ekubo_v3".to_string(),
        static_attributes,
        ..Default::default()
    };

    let swap = Swap::new(
        component,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from(50_000_000_000_u64),
        BigUint::from(49_868_947_729_u64),
        BigUint::from(49_868_947_729_u64),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_single_encoding_strategy_ekubo_v3_mev_capture_v21",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_single_ekubo_v3_grouped_swap() {
    // Test multi-hop Ekubo V3 swap (grouped swaps)
    //
    //   USDT ──(EKUBO V3)──> USDC ──(EKUBO V3)──> ETH

    // First swap: USDT -> USDC
    let swap1 = Swap::new(
        ProtocolComponent {
            id: "4a619b24ff31bbeae86503d0321898c9cb3f07bc32097749ee0622d5e9b78d6f".to_string(),
            protocol_system: "ekubo_v3".to_string(),
            static_attributes: HashMap::from([
                (
                    "extension".to_string(),
                    Bytes::from_str("0x0000000000000000000000000000000000000000").unwrap(),
                ),
                ("fee".to_string(), Bytes::from(184467440737096_u64)),
                ("pool_type_config".to_string(), Bytes::from_str("0x80000032").unwrap()), /* tick spacing = 50 */
            ]),
            ..Default::default()
        },
        default_token(usdt()),
        default_token(usdc()),
        BigUint::ZERO,
    );

    // Second swap: USDC -> ETH
    let swap2 = Swap::new(
        ProtocolComponent {
            id: "40f28acb8adc041aa51c8db8f21a9ccac0ee359075b01e1b432c238bb4e6c7eb".to_string(),
            protocol_system: "ekubo_v3".to_string(),
            static_attributes: HashMap::from([
                (
                    "extension".to_string(),
                    Bytes::from_str("0x517e506700271aea091b02f42756f5e174af5230").unwrap(), /* Oracle */
                ),
                ("fee".to_string(), Bytes::from(0_u64)),
                ("pool_type_config".to_string(), Bytes::from(0_u32)),
            ]),
            ..Default::default()
        },
        default_token(usdc()),
        default_token(eth()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        usdt(),
        eth(),
        BigUint::from_str("10000_000000").unwrap(),
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("980000000000000000").unwrap(),
        vec![swap1, swap2],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_ekubo_v3_grouped_swap", hex_calldata.as_str());
}

/// The band of the ETH/USDC limit order book on Ethereum that holds the book's first order, an
/// ask of 0.0015 ETH at level -204355: the 256 levels of bitmap word 31969, -204544 to -204289.
/// Its id is keccak256(LimitOrders, ETH, USDC, word).
fn ekubo_v3_limit_orders_band() -> ProtocolComponent {
    ProtocolComponent {
        id: String::from("0xa66163bb054a0387d267bc86cce7e6f6c8f44157f4cc4438bc90cf669df5aa17"),
        protocol_system: String::from("ekubo_v3_limit_orders"),
        static_attributes: HashMap::from([
            (
                String::from("limit_orders"),
                Bytes::from("0x4595274Bb18Aaa81FEFCF9e4dbCB018dd0D4b05A"),
            ),
            (String::from("min_level"), Bytes::from((-204544_i32).to_be_bytes().to_vec())),
            (String::from("max_level"), Bytes::from((-204289_i32).to_be_bytes().to_vec())),
        ]),
        ..Default::default()
    }
}

/// A take from `ekubo_v3_limit_orders_band` that pays `token_in`.
fn ekubo_v3_limit_orders_take(token_in: Bytes, token_out: Bytes) -> Swap {
    Swap::new(
        ekubo_v3_limit_orders_band(),
        default_token(token_in),
        default_token(token_out),
        BigUint::ZERO,
    )
}

/// Writes, with `write_ethereum_calldata`, a route from Bob to Bob through `swaps`. Bob receives
/// the native token as a plain account; Alice's address carries a delegation on the fork.
fn write_ekubo_v3_limit_orders_calldata(
    name: &str,
    swaps: Vec<Swap>,
    amount_in: &str,
    expected_amount_out: &str,
    min_amount_out: &str,
    client_fee_units: Option<u32>,
) {
    let token_in = swaps[0].token_in().address.clone();
    let token_out = swaps[swaps.len() - 1]
        .token_out()
        .address
        .clone();
    let solution = Solution::new(
        bob_address(),
        bob_address(),
        token_in,
        token_out,
        BigUint::from_str(amount_in).unwrap(),
        BigUint::from_str(expected_amount_out).unwrap(),
        BigUint::from_str(min_amount_out).unwrap(),
        swaps,
    );
    write_ethereum_calldata(name, &solution, client_fee_units);
}

/// Routes that end in one take of the book, without a client fee. The Solidity tests run them at
/// block 26674532, where the band holds one ask of 1500000000000000 wei at level -204355; each
/// minimum is the whole output, so the slippage check binds.
#[rstest::rstest]
// USDC -> (limit orders) -> ETH with the input of the order's first fill on mainnet, in the next
// block (0x8068…9b3d): 1.538098 USDC buys 1153465089675384 wei.
#[case::usdc_eth(
    "test_single_encoding_strategy_ekubo_v3_limit_orders_usdc_eth",
    vec![ekubo_v3_limit_orders_take(usdc(), eth())],
    "1538098",
    "1153465089675384"
)]
// ETH -> (limit orders) -> USDC from the bid of 3 USDC the Solidity test places at level -204400:
// 0.001 ETH buys 1.327471 USDC.
#[case::eth_usdc(
    "test_single_encoding_strategy_ekubo_v3_limit_orders_eth_usdc",
    vec![ekubo_v3_limit_orders_take(eth(), usdc())],
    "1000000000000000",
    "1327471"
)]
// USDS -> (DollarStore hub) -> USDC -> (limit orders) -> ETH: the take is funded only by the
// 1.5 USDC the first hop pays out, which buys 1124894274950670 wei.
#[case::usds_usdc_eth(
    "test_sequential_encoding_strategy_ekubo_v3_limit_orders_usds_usdc_eth",
    vec![
        Swap::new(
            dollarstore_component(DOLLARSTORE_USDC_USDS),
            default_token(usds()),
            default_token(usdc()),
            BigUint::ZERO,
        ),
        ekubo_v3_limit_orders_take(usdc(), eth()),
    ],
    "1500000000000000000",
    "1124894274950670"
)]
fn test_encoding_strategy_ekubo_v3_limit_orders(
    #[case] name: &str,
    #[case] swaps: Vec<Swap>,
    #[case] amount_in: &str,
    #[case] amount_out: &str,
) {
    write_ekubo_v3_limit_orders_calldata(name, swaps, amount_in, amount_out, amount_out, None);
}

/// USDC -> (limit orders) -> ETH, the mainnet fill again, with the client taking 1%
/// (11534650896753 wei, rounded down) into the router's vault. The minimum output is exactly what
/// Bob then receives: `binding_min` writes it, and `one_above` asks for one wei more, which the
/// router refuses.
#[rstest::rstest]
#[case::binding_min(
    "test_single_encoding_strategy_ekubo_v3_limit_orders_usdc_eth_with_client_fee",
    "1141930438778631"
)]
#[case::one_above(
    "test_single_encoding_strategy_ekubo_v3_limit_orders_usdc_eth_min_out_one_above",
    "1141930438778632"
)]
fn test_single_encoding_strategy_ekubo_v3_limit_orders_client_fee(
    #[case] name: &str,
    #[case] min_amount_out: &str,
) {
    write_ekubo_v3_limit_orders_calldata(
        name,
        vec![ekubo_v3_limit_orders_take(usdc(), eth())],
        "1538098",
        "1153465089675384",
        min_amount_out,
        Some(ONE_PERCENT_IN_FEE_UNITS),
    );
}

/// USDC -> ETH, 2 USDC split 60% through the book and the rest through the Ekubo V3 ETH/USDC
/// oracle pool. The book's share, 1.2 USDC, buys 899915419960536 wei, which is the minimum: the
/// Solidity test checks what the pool adds.
#[test]
fn test_split_encoding_strategy_ekubo_v3_limit_orders_ekubo_v3_usdc_eth() {
    let pool = ProtocolComponent {
        id: String::from("40f28acb8adc041aa51c8db8f21a9ccac0ee359075b01e1b432c238bb4e6c7eb"),
        protocol_system: String::from("ekubo_v3"),
        static_attributes: HashMap::from([
            (
                String::from("extension"),
                Bytes::from_str("0x517e506700271aea091b02f42756f5e174af5230").unwrap(), /* Oracle */
            ),
            (String::from("fee"), Bytes::from(0_u64)),
            (String::from("pool_type_config"), Bytes::from(0_u32)),
        ]),
        ..Default::default()
    };
    write_ekubo_v3_limit_orders_calldata(
        "test_split_encoding_strategy_ekubo_v3_limit_orders_ekubo_v3_usdc_eth",
        vec![
            ekubo_v3_limit_orders_take(usdc(), eth()).with_split(0.6),
            Swap::new(pool, default_token(usdc()), default_token(eth()), BigUint::ZERO),
        ],
        "2000000",
        "899915419960536",
        "899915419960536",
        None,
    );
}

#[test]
fn test_sequential_encoding_strategy_etherfi_unwrap_weeth() {
    // weeth -> (unwrap) -> eeth -> (RedemptionManager) -> eth
    let weeth_pool = ProtocolComponent {
        id: String::from("0xCd5fE23C85820F7B72D0926FC9b05b43E359b7ee"),
        protocol_system: String::from("etherfi"),
        ..Default::default()
    };
    let weeth = Bytes::from("0xCd5fE23C85820F7B72D0926FC9b05b43E359b7ee");
    let eeth = Bytes::from("0x35fA164735182de50811E8e2E824cFb9B6118ac2");
    let swap1 = Swap::new(
        weeth_pool,
        default_token(weeth.clone()),
        default_token(eeth.clone()),
        BigUint::ZERO,
    );
    let eeth_pool = ProtocolComponent {
        id: String::from("0x35fA164735182de50811E8e2E824cFb9B6118ac2"),
        protocol_system: String::from("etherfi"),
        ..Default::default()
    };
    let swap2 = Swap::new(eeth_pool, default_token(eeth), default_token(eth()), BigUint::ZERO);

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        // Bob
        // Avoid ALICE (0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2):
        // it's an EIP-7702 address and RedemptionManager only forwards 10k gas for ETH sends.
        Bytes::from_str("0x9964bFf29BAa37B47604F3F3F51F3B3C5149d6DE").unwrap(),
        Bytes::from_str("0x9964bFf29BAa37B47604F3F3F51F3B3C5149d6DE").unwrap(),
        weeth,
        eth(),
        BigUint::from_str("1000000000000000000").unwrap(),
        BigUint::from_str("1000000000000000000").unwrap(),
        BigUint::from_str("980000000000000000").unwrap(),
        vec![swap1, swap2],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_sequential_encoding_strategy_etherfi_unwrap_weeth",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_sequential_encoding_strategy_etherfi_wrap_eeth() {
    // eth -> (deposit) -> eeth -> (wrap) -> weeth
    let eeth = Bytes::from("0x35fA164735182de50811E8e2E824cFb9B6118ac2");
    let eeth_pool = ProtocolComponent {
        id: String::from("0x35fA164735182de50811E8e2E824cFb9B6118ac2"),
        protocol_system: String::from("etherfi"),
        ..Default::default()
    };
    let swap1 =
        Swap::new(eeth_pool, default_token(eth()), default_token(eeth.clone()), BigUint::ZERO);

    let weeth_pool = ProtocolComponent {
        id: String::from("0xCd5fE23C85820F7B72D0926FC9b05b43E359b7ee"),
        protocol_system: String::from("etherfi"),
        ..Default::default()
    };
    let weeth = Bytes::from("0xCd5fE23C85820F7B72D0926FC9b05b43E359b7ee");
    let swap2 =
        Swap::new(weeth_pool, default_token(eeth), default_token(weeth.clone()), BigUint::ZERO);

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0x9964bFf29BAa37B47604F3F3F51F3B3C5149d6DE").unwrap(),
        Bytes::from_str("0x9964bFf29BAa37B47604F3F3F51F3B3C5149d6DE").unwrap(),
        eth(),
        weeth,
        BigUint::from_str("1000000000000000000").unwrap(),
        BigUint::from_str("900000000000000000").unwrap(),
        BigUint::from_str("882000000000000000").unwrap(),
        vec![swap1, swap2],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_sequential_encoding_strategy_etherfi_wrap_eeth",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_evm_single_encoding_strategy_usv4_twif_fee_token() {
    // Encodes a single swap of TWIF (a fee-on-transfer token that
    // actually charges 6% on every transfer) to USDC through a
    // real UniswapV4 pool on mainnet.
    //
    //   TWIF ───(USV4)──> USDC
    //
    // Pool key: fee=10000, tickSpacing=200, hooks=0x0
    let twif = Bytes::from_str("0x2dd636c514bb4705c756d161585ff9ec665f18a2").unwrap();
    let usdc = usdc();

    let pool_fee = Bytes::from(BigInt::from(10000).to_signed_bytes_be());
    let tick_spacing = Bytes::from(BigInt::from(200).to_signed_bytes_be());
    let mut static_attributes: HashMap<String, Bytes> = HashMap::new();
    static_attributes.insert("key_lp_fee".into(), pool_fee);
    static_attributes.insert("tick_spacing".into(), tick_spacing);

    let twif_token = Token::new(&twif, "TWIF", 18, 600, &[], Chain::Ethereum, 50);
    let usdc_token = Token::new(&usdc, "USDC", 6, 0, &[], Chain::Ethereum, 100);

    let swap = Swap::new(
        ProtocolComponent {
            id: "0x66315f75b2071302fa143f44ae0ec79c0c98f837693fa7150f8ac7ed1fa7576e".to_string(),
            protocol_system: "uniswap_v4".to_string(),
            static_attributes,
            ..Default::default()
        },
        twif_token,
        usdc_token,
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        alice_address(),
        alice_address(),
        twif,
        usdc,
        // TWIF is nearly worthless (~7.6e-10 USDC per TWIF).
        // Use a large amount so the swap produces >=1 USDC.
        BigUint::from_str("10000000000000000000000000000000000").unwrap(),
        BigUint::from(1u64),
        // Dummy 1-wei quote with a matching minAmountOut, so any output is accepted
        BigUint::from(1u64),
        vec![swap],
    )
    .with_user_transfer_type(UserTransferType::TransferFromPermit2);

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .expect("encoding failed for TWIF fee-on-transfer token")[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        Some(get_signer()),
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .expect("calldata generation failed for TWIF fee token")
    .data;

    let hex_calldata = encode(&calldata);
    assert!(!hex_calldata.is_empty(), "calldata should not be empty for TWIF fee-token V4 swap");
    write_calldata_to_file(
        "test_single_encoding_strategy_usv4_twif_fee_token",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_evm_single_encoding_strategy_usv4_twif_fee_token_output() {
    // Encodes a swap of USDC to TWIF (a fee-on-transfer token that
    // actually charges 6% on every transfer) through a real
    // UniswapV4 pool on mainnet.
    //
    //   USDC ───(USV4)──> TWIF
    //
    // Tests the output-side FoT fix: the executor must report
    // the actual amount received by the user after the fee,
    // not the pre-fee amount from the V4 pool delta.
    //
    // Pool key: fee=10000, tickSpacing=200, hooks=0x0
    let twif = Bytes::from_str("0x2dd636c514bb4705c756d161585ff9ec665f18a2").unwrap();
    let usdc = usdc();

    let pool_fee = Bytes::from(BigInt::from(10000).to_signed_bytes_be());
    let tick_spacing = Bytes::from(BigInt::from(200).to_signed_bytes_be());
    let mut static_attributes: HashMap<String, Bytes> = HashMap::new();
    static_attributes.insert("key_lp_fee".into(), pool_fee);
    static_attributes.insert("tick_spacing".into(), tick_spacing);

    let usdc_token = Token::new(&usdc, "USDC", 6, 0, &[], Chain::Ethereum, 100);
    let twif_token = Token::new(&twif, "TWIF", 18, 600, &[], Chain::Ethereum, 50);

    let swap = Swap::new(
        ProtocolComponent {
            id: "0x66315f75b2071302fa143f44ae0ec79c0c98f837693fa7150f8ac7ed1fa7576e".to_string(),
            protocol_system: "uniswap_v4".to_string(),
            static_attributes,
            ..Default::default()
        },
        usdc_token,
        twif_token,
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        alice_address(),
        alice_address(),
        usdc,
        twif,
        BigUint::from_str("100000000").unwrap(), // 100 USDC
        BigUint::from(1u64),
        // Dummy 1-wei quote with a matching minAmountOut, so any output is accepted
        BigUint::from(1u64),
        vec![swap],
    )
    .with_user_transfer_type(UserTransferType::TransferFromPermit2);

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .expect("encoding failed for TWIF output fee-on-transfer token")[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        Some(get_signer()),
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .expect("calldata generation failed for TWIF output fee token")
    .data;

    let hex_calldata = encode(&calldata);
    assert!(!hex_calldata.is_empty(), "calldata should not be empty for TWIF output V4 swap");
    write_calldata_to_file(
        "test_single_encoding_strategy_usv4_twif_fee_token_output",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_single_encoding_strategy_liquorice_settle_single() {
    // Generates calldata for TychoRouterForLiquoriceTest Solidity integration test.
    // USDC -> WETH via Liquorice RFQ settleSingle. The order is built for the settlement at
    // 0x43Dcd658..., whose Single struct the Solidity test's interface mirrors; the maker
    // signature is arbitrary because the Solidity test mocks the ecrecover precompile.
    let user = Bytes::from_str("0xd2068e04cf586f76eece7ba5beb779d7bb1474a1").unwrap();

    let usdc = usdc();
    let weth = weth();

    let quote_amount_out = BigUint::from_str("1000000000000000000").unwrap();

    let liquorice_calldata = Bytes::from(
        hex::decode(concat!(
            "9935c868",
            "00000000000000000000000006465bceeaef280bb7340a58d75dfc5e1f687058",
            "00000000000000000000000000000000000000000000000000000000000000a0",
            "0000000000000000000000000000000000000000000000000000000000000240",
            "00000000000000000000000000000000000000000000000000000000b2d05e00",
            "0000000000000000000000000000000000000000000000000000000000000320",
            "0000000000000000000000000000000000000000000000000000000000000160",
            "0000000000000000000000000000000000000000000000000000000000000001",
            "0000000000000000000000006bc529dc7b81a031828ddce2bc419d01ff268c66",
            "0000000000000000000000006bc529dc7b81a031828ddce2bc419d01ff268c66",
            "000000000000000000000000a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
            "000000000000000000000000c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
            "00000000000000000000000000000000000000000000000000000000b2d05e00",
            "0000000000000000000000000000000000000000000000000de0b6b3a7640000",
            "0000000000000000000000000000000000000000000000000000000000000001",
            "000000000000000000000000000000000000000000000000000000006ab13b80",
            "00000000000000000000000006465bceeaef280bb7340a58d75dfc5e1f687058",
            "0000000000000000000000000000000000000000000000000000000000000001",
            "3100000000000000000000000000000000000000000000000000000000000000",
            "0000000000000000000000000000000000000000000000000000000000000003",
            "0000000000000000000000000000000000000000000000000000000000000001",
            "0000000000000000000000000000000000000000000000000000000000000060",
            "0000000000000000000000000000000000000000000000000000000000000041",
            "1111111111111111111111111111111111111111111111111111111111111111",
            "1111111111111111111111111111111111111111111111111111111111111111",
            "2200000000000000000000000000000000000000000000000000000000000000",
            "0000000000000000000000000000000000000000000000000000000000000003",
            "0000000000000000000000000000000000000000000000000000000000000001",
            "0000000000000000000000000000000000000000000000000000000000000060",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ))
        .unwrap(),
    );

    let liquorice_state = MockRFQState {
        quote_amount_in: None,
        quote_amount_out,
        quote_data: HashMap::from([
            ("calldata".to_string(), liquorice_calldata),
            (
                "settlement".to_string(),
                Bytes::from_str("0x43Dcd6586e6209eE7235A21bDC4aa301E5Bc44e8").unwrap(),
            ),
            (
                // [(USDC, balance manager, 3000000000)]
                "allowances".to_string(),
                Bytes::from_str(
                    "0x00000000000000000000000000000000000000000000000000000000000000200000000000000000000000000000000000000000000000000000000000000001000000000000000000000000a0b86991c6218b36c1d19d4a2e9eb0ce3606eb4800000000000000000000000056b4720e40df52c560e520238e34e9c33d57e59300000000000000000000000000000000000000000000000000000000b2d05e00"
                )
                .unwrap(),
            ),
            (
                "base_token_amount".to_string(),
                Bytes::from(
                    biguint_to_u256(&BigUint::from(3_000_000_000_u64))
                        .to_be_bytes::<32>()
                        .to_vec(),
                ),
            ),
            ("partial_fill_offset".to_string(), Bytes::from(vec![96u8])),
            (
                "min_base_token_amount".to_string(),
                Bytes::from(
                    biguint_to_u256(&BigUint::from(3_000_000_000_u64))
                        .to_be_bytes::<32>()
                        .to_vec(),
                ),
            ),
        ]),
        ..Default::default()
    };

    let liquorice_component = ProtocolComponent {
        id: String::from("liquorice-rfq"),
        protocol_system: String::from("rfq:liquorice"),
        ..Default::default()
    };

    let swap_usdc_weth = Swap::new(
        liquorice_component,
        default_token(usdc.clone()),
        default_token(weth.clone()),
        BigUint::ZERO,
    )
    .with_estimated_amount_in(BigUint::from_str("3000000000").unwrap())
    .with_protocol_state(Arc::new(liquorice_state));

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        user.clone(),
        user,
        usdc,
        weth,
        BigUint::from_str("3000000000").unwrap(),
        BigUint::from_str("1000000000000000000").unwrap(),
        BigUint::from_str("980000000000000000").unwrap(),
        vec![swap_usdc_weth],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_single_encoding_strategy_liquorice_settle_single",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_single_encoding_strategy_metric() {
    // Generates calldata for TychoRouterForMetricTest Solidity integration test.
    // WETH -> USDC via Metric RFQ on Base (WETH/USDC pool 0x600668, MetricOmm interface).
    // Under the heartbeat model the pool relies on its on-chain price at the fork block, so no
    // signed oracle update is encoded.
    let weth = weth_on_base();
    let usdc = usdc_on_base();

    let metric_component = ProtocolComponent {
        id: String::from("0x600668566fc5E9d471A1A235937221e39aC0ed04"),
        protocol_system: String::from("rfq:metric"),
        // Token order must match the pool's token0/token1 so the encoder can
        // derive the swap direction (WETH = token0, USDC = token1).
        tokens: vec![weth.clone(), usdc.clone()],
        ..Default::default()
    };

    let swap = Swap::new(
        metric_component,
        default_token(weth.clone()),
        default_token(usdc.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Base);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        weth,
        usdc,
        // 1 WETH, well within the pool's USDC-side inventory at the fork block.
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_metric", hex_calldata.as_str());
}

#[test]
fn test_evm_two_hop_usv4_twif_intermediary() {
    // UniswapV4 cyclical swaps encoded as two separate hops with TWIF (6%
    // fee-on-transfer) as intermediary. Same pool used in both directions to
    // isolate the effect of the transfer tax on the intermediate hop.
    //
    //   USDC ──(USV4)──> TWIF ──(USV4)──> USDC
    //
    // Pool key: fee=10000, tickSpacing=200, hooks=0x0
    let twif = Bytes::from_str("0x2dd636c514bb4705c756d161585ff9ec665f18a2").unwrap();
    let usdc = usdc();

    let pool_fee = Bytes::from(BigInt::from(10000).to_signed_bytes_be());
    let tick_spacing = Bytes::from(BigInt::from(200).to_signed_bytes_be());

    let mut static_attributes_1: HashMap<String, Bytes> = HashMap::new();
    static_attributes_1.insert("key_lp_fee".into(), pool_fee.clone());
    static_attributes_1.insert("tick_spacing".into(), tick_spacing.clone());

    let mut static_attributes_2: HashMap<String, Bytes> = HashMap::new();
    static_attributes_2.insert("key_lp_fee".into(), pool_fee);
    static_attributes_2.insert("tick_spacing".into(), tick_spacing);

    let usdc_token = Token::new(&usdc, "USDC", 6, 0, &[], Chain::Ethereum, 100);
    let twif_token = Token::new(&twif, "TWIF", 18, 600, &[], Chain::Ethereum, 50);

    let pool_id = "0x66315f75b2071302fa143f44ae0ec79c0c98f837693fa7150f8ac7ed1fa7576e";

    // First swap: USDC -> TWIF
    let swap1 = Swap::new(
        ProtocolComponent {
            id: pool_id.to_string(),
            protocol_system: "uniswap_v4".to_string(),
            static_attributes: static_attributes_1,
            ..Default::default()
        },
        usdc_token.clone(),
        twif_token.clone(),
        BigUint::ZERO,
    );

    // Second swap: TWIF -> USDC (same pool, reversed)
    let swap2 = Swap::new(
        ProtocolComponent {
            id: pool_id.to_string(),
            protocol_system: "uniswap_v4".to_string(),
            static_attributes: static_attributes_2,
            ..Default::default()
        },
        twif_token,
        usdc_token,
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        alice_address(),
        alice_address(),
        usdc.clone(),
        usdc,
        BigUint::from_str("100000000").unwrap(), // 100 USDC
        BigUint::from(1u64),
        // Dummy 1-wei quote with a matching minAmountOut, so any output is accepted
        BigUint::from(1u64),
        vec![swap1, swap2],
    )
    .with_user_transfer_type(UserTransferType::TransferFromPermit2);

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .expect("encoding failed for grouped TWIF intermediary swap")[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        Some(get_signer()),
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .expect("calldata generation failed for grouped TWIF intermediary swap")
    .data;

    let hex_calldata = encode(&calldata);
    assert!(
        !hex_calldata.is_empty(),
        "calldata should not be empty for grouped TWIF intermediary swap"
    );
    write_calldata_to_file("test_two_hop_usv4_twif_intermediary", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_liquorice_settle() {
    // Generates calldata for TychoRouterForLiquoriceTest Solidity integration test.
    // USDC -> WETH via Liquorice RFQ settle
    // The order is built for the settlement at 0x43Dcd658..., whose Order struct carries
    // makerFlags and per-token lockedCollateral; the maker signature is arbitrary because the
    // Solidity test mocks the ecrecover precompile.
    let user = Bytes::from_str("0xd2068e04cf586f76eece7ba5beb779d7bb1474a1").unwrap();

    let usdc = usdc();
    let weth = weth();

    let quote_amount_out = BigUint::from_str("1000000000000000000").unwrap();

    let liquorice_calldata = Bytes::from(
        hex::decode(concat!(
            "053b4100",
            "00000000000000000000000006465bceeaef280bb7340a58d75dfc5e1f687058",
            "00000000000000000000000000000000000000000000000000000000b2d05e00",
            "00000000000000000000000000000000000000000000000000000000000000e0",
            "00000000000000000000000000000000000000000000000000000000000003a0",
            "00000000000000000000000000000000000000000000000000000000000003c0",
            "0000000000000000000000000000000000000000000000000000000000000440",
            "0000000000000000000000000000000000000000000000000000000000000520",
            "0000000000000000000000000000000000000000000000000000000000000280",
            "0000000000000000000000000000000000000000000000000000000000000001",
            "0000000000000000000000006bc529dc7b81a031828ddce2bc419d01ff268c66",
            "0000000000000000000000006bc529dc7b81a031828ddce2bc419d01ff268c66",
            "000000000000000000000000000000000000000000000000000000006ab13b80",
            "00000000000000000000000006465bceeaef280bb7340a58d75dfc5e1f687058",
            "0000000000000000000000000000000000000000000000000000000000000001",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
            "00000000000000000000000000000000000000000000000000000000b2d05e00",
            "00000000000000000000000000000000000000000000000000000000b2d05e00",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
            "0000000000000000000000000000000000000000000000000de0b6b3a7640000",
            "0000000000000000000000000000000000000000000000000de0b6b3a7640000",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "0000000000000000000000000000000000000000000000000000000000000001",
            "3100000000000000000000000000000000000000000000000000000000000000",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "0000000000000000000000000000000000000000000000000000000000000040",
            "0000000000000000000000000000000000000000000000000000000000000060",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "0000000000000000000000000000000000000000000000000000000000000003",
            "0000000000000000000000000000000000000000000000000000000000000001",
            "0000000000000000000000000000000000000000000000000000000000000060",
            "0000000000000000000000000000000000000000000000000000000000000041",
            "1111111111111111111111111111111111111111111111111111111111111111",
            "1111111111111111111111111111111111111111111111111111111111111111",
            "2200000000000000000000000000000000000000000000000000000000000000",
            "0000000000000000000000000000000000000000000000000000000000000003",
            "0000000000000000000000000000000000000000000000000000000000000001",
            "0000000000000000000000000000000000000000000000000000000000000060",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ))
        .unwrap(),
    );

    let liquorice_state = MockRFQState {
        quote_amount_in: None,
        quote_amount_out,
        quote_data: HashMap::from([
            ("calldata".to_string(), liquorice_calldata),
            (
                "settlement".to_string(),
                Bytes::from_str("0x43Dcd6586e6209eE7235A21bDC4aa301E5Bc44e8").unwrap(),
            ),
            (
                // [(USDC, balance manager, 3000000000)]
                "allowances".to_string(),
                Bytes::from_str(
                    "0x00000000000000000000000000000000000000000000000000000000000000200000000000000000000000000000000000000000000000000000000000000001000000000000000000000000a0b86991c6218b36c1d19d4a2e9eb0ce3606eb4800000000000000000000000056b4720e40df52c560e520238e34e9c33d57e59300000000000000000000000000000000000000000000000000000000b2d05e00"
                )
                .unwrap(),
            ),
            (
                "base_token_amount".to_string(),
                Bytes::from(
                    biguint_to_u256(&BigUint::from(3_000_000_000_u64))
                        .to_be_bytes::<32>()
                        .to_vec(),
                ),
            ),
            ("partial_fill_offset".to_string(), Bytes::from(vec![32u8])),
            (
                "min_base_token_amount".to_string(),
                Bytes::from(
                    biguint_to_u256(&BigUint::from(3_000_000_000_u64))
                        .to_be_bytes::<32>()
                        .to_vec(),
                ),
            ),
        ]),
        ..Default::default()
    };

    let liquorice_component = ProtocolComponent {
        id: String::from("liquorice-rfq"),
        protocol_system: String::from("rfq:liquorice"),
        ..Default::default()
    };

    let swap_usdc_weth = Swap::new(
        liquorice_component,
        default_token(usdc.clone()),
        default_token(weth.clone()),
        BigUint::ZERO,
    )
    .with_estimated_amount_in(BigUint::from_str("3000000000").unwrap())
    .with_protocol_state(Arc::new(liquorice_state));

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        user.clone(),
        user,
        usdc,
        weth,
        BigUint::from_str("3000000000").unwrap(),
        BigUint::from_str("1000000000000000000").unwrap(),
        BigUint::from_str("980000000000000000").unwrap(),
        vec![swap_usdc_weth],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_liquorice_settle", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_uniswap_v3_arbitrum() {
    // WETH -> (UniswapV3 0.05% WETH/USDC) -> USDC on Arbitrum
    let usv3_pool = ProtocolComponent {
        id: String::from("0xC6962004f452bE9203591991D15f6b388e09E8D0"),
        protocol_system: String::from("uniswap_v3"),
        static_attributes: HashMap::from([(
            "fee".to_string(),
            Bytes::from(BigInt::from(500).to_signed_bytes_be()),
        )]),
        ..Default::default()
    };
    let token_in = Bytes::from("0x82aF49447D8a07e3bd95BD0d56f35241523fBab1"); // WETH
    let token_out = Bytes::from("0xaf88d065e77c8cC2239327C5EDb3A432268e5831"); // USDC
    let swap = Swap::new(
        usv3_pool,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Arbitrum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_single_encoding_strategy_uniswap_v3_arbitrum",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_single_encoding_strategy_uniswap_v3_polygon() {
    // WETH -> (UniswapV3 0.05% WETH/USDC) -> USDC on Polygon
    let usv3_pool = ProtocolComponent {
        id: String::from("0xA4D8c89f0c20efbe54cBa9e7e7a7E509056228D9"),
        protocol_system: String::from("uniswap_v3"),
        static_attributes: HashMap::from([(
            "fee".to_string(),
            Bytes::from(BigInt::from(500).to_signed_bytes_be()),
        )]),
        ..Default::default()
    };
    let token_in = Bytes::from("0x7ceB23fD6bC0adD59E62ac25578270cFf1b9f619"); // WETH
    let token_out = Bytes::from("0x3c499c542cEF5E3811e1192ce70d8cC03d5c3359"); // USDC
    let swap = Swap::new(
        usv3_pool,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Polygon);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_single_encoding_strategy_uniswap_v3_polygon",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_single_encoding_strategy_uniswap_v3_bsc() {
    // WBNB -> (UniswapV3 0.05% WBNB/WETH) -> WETH on BNB Chain
    let pool = ProtocolComponent {
        id: String::from("0x0f338Ec12d3f7C3D77A4B9fcC1f95F3FB6AD0EA6"),
        protocol_system: String::from("uniswap_v3"),
        static_attributes: HashMap::from([(
            "fee".to_string(),
            Bytes::from(BigInt::from(500).to_signed_bytes_be()),
        )]),
        ..Default::default()
    };
    let token_in = Bytes::from("0xbb4CdB9CBd36B01bD1cBaEBF2De08d9173bc095c"); // WBNB
    let token_out = Bytes::from("0x2170Ed0880ac9A755fd29B2688956BD959F933F8"); // WETH
    let swap = Swap::new(
        pool,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Bsc);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        token_in,
        token_out,
        BigUint::from_str("1_000000000000000000").unwrap(),
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_uniswap_v3_bsc", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_native() {
    let token_in = usdc();
    let token_out = eth();

    let target_address = "0x4777A6B3A9A889ABfd4C7666Bdd2a7AB633293be";
    let target_bytes = Bytes::from_str(target_address).unwrap();
    // Native V6 firm quote recorded for the deterministic Tycho Router test address.
    let calldata_hex = "7083527c000000000000000000000000000000000000000000000000000000000000006000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000ef435b99c2108d0309211d0cc05b70d202c0b5df000000000000000000000000129b3d9a0a6e4beab88f5cb1e57995d72a6e24f10000000000000000000000006bc529dc7b81a031828ddce2bc419d01ff268c66000000000000000000000000a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000b2d05e0000000000000000000000000000000000000000000000000010c0f050a62c659c00000000000000000000000000000000000000000000000010c0f050a62c659c000000000000000000000000000000000000000000000000000000006a9f8d3c00000000000000000000000000000000000000000000000058a2fdeff37ae9e9000000000000000000000000000000000000000000000000000000006a9f8cf4000000000000000000000000000000000000000000000000000000006a9f8d1c00000000000000000000000000000000000000000000000000000000000000010000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000eae4954ede9e438d9f3425bc83025096000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000003600000000000000000000000006044eef7179034319e2c8636ea885b37cbfa9aba000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000003e00000000000000000000000000000000000000000000000000000000000000041b58643dd7053f67ee0eb7c758954ef2ae8eb301d1dca7a66b4d417f6d5de9e8f66685f94fa23338d4089eb1d6c65d90873b2dc3cb7c2ffdb9d57e958a35c01fd1c00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000004184718adbba0155e621ce7a0e0cc16635cd38e51d53200a546f334da844dc4a775d03675774696d7626d49d56fa4f47fc7e2d7f291a2dfff04524b767bde7ab0a1c00000000000000000000000000000000000000000000000000000000000000";
    let calldata_bytes = Bytes::from(hex::decode(calldata_hex).unwrap());

    let native_quote_data = vec![
        ("target".to_string(), target_bytes),
        ("calldata".to_string(), calldata_bytes),
        ("deadline_timestamp".to_string(), Bytes::from(u64::MAX.to_be_bytes().to_vec())),
    ];

    let native_state = MockRFQState {
        quote_amount_in: None,
        quote_amount_out: BigUint::from_str("1207228929311270300").unwrap(),
        quote_data: native_quote_data.into_iter().collect(),
        ..Default::default()
    };

    let component =
        ProtocolComponent { protocol_system: "rfq:native".to_string(), ..Default::default() };

    let swap = Swap::new(
        component,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    )
    .with_estimated_amount_in(BigUint::from_str("3000000000").unwrap())
    .with_protocol_state(Arc::new(native_state));

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        alice_address(),
        bob_address(),
        token_in,
        token_out,
        BigUint::from_str("3000000000").unwrap(),
        BigUint::from_str("1207228929311270300").unwrap(),
        BigUint::from_str("1183084350725044894").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_native", hex_calldata.as_str());
}

#[test]
fn test_single_encoding_strategy_native_eth_input() {
    let token_in = eth();
    let token_out = usdc();
    let amount_in = BigUint::from_str("1000000000000000000").unwrap();
    let amount_out = BigUint::from(2_483_340_204u64);

    let target_address = "0x4777A6B3A9A889ABfd4C7666Bdd2a7AB633293be";
    let target_bytes = Bytes::from_str(target_address).unwrap();
    // Native V6 firm quote recorded for the deterministic Tycho Router test address.
    let calldata_hex = "7083527c000000000000000000000000000000000000000000000000000000000000006000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000ef435b99c2108d0309211d0cc05b70d202c0b5df000000000000000000000000129b3d9a0a6e4beab88f5cb1e57995d72a6e24f10000000000000000000000006bc529dc7b81a031828ddce2bc419d01ff268c660000000000000000000000000000000000000000000000000000000000000000000000000000000000000000a0b86991c6218b36c1d19d4a2e9eb0ce3606eb480000000000000000000000000000000000000000000000000de0b6b3a7640000000000000000000000000000000000000000000000000000000000009404c3ac000000000000000000000000000000000000000000000000000000009404c3ac000000000000000000000000000000000000000000000000000000006a9f8d3d0000000000000000000000000000000000000000000000001f5abfc97c2433ef000000000000000000000000000000000000000000000000000000006a9f8cf4000000000000000000000000000000000000000000000000000000006a9f8d1c00000000000000000000000000000000000000000000000000000000000000010000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000dcb3dd9c470147c9a802e3f7aea8ab29000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000003600000000000000000000000006044eef7179034319e2c8636ea885b37cbfa9aba000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000003e00000000000000000000000000000000000000000000000000000000000000041debe7b46fb36d1646a1ccd60107107a4487b3b4291335fc35fd151905b96e46663d7fefa3f013d63b016f9cf432df2b10860385a43e3609eb3688fb6a5e8b1b91c00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000004125f53c504a78afc19464ea5b8fdb82a24abced556b26ee00d283b0a6fd98a8e37959de1557d7ed3df06aaafc261e8856f7afee7040d96c2cab632a91d3aa5b351c00000000000000000000000000000000000000000000000000000000000000";
    let calldata_bytes = Bytes::from(hex::decode(calldata_hex).unwrap());

    let native_quote_data = vec![
        ("target".to_string(), target_bytes),
        ("calldata".to_string(), calldata_bytes),
        ("deadline_timestamp".to_string(), Bytes::from(u64::MAX.to_be_bytes().to_vec())),
    ];
    let native_state = MockRFQState {
        quote_amount_in: None,
        quote_amount_out: amount_out.clone(),
        quote_data: native_quote_data.into_iter().collect(),
        ..Default::default()
    };
    let component =
        ProtocolComponent { protocol_system: "rfq:native".to_string(), ..Default::default() };
    let swap = Swap::new(
        component,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    )
    .with_estimated_amount_in(amount_in.clone())
    .with_protocol_state(Arc::new(native_state));

    let encoder = get_tycho_router_encoder(Chain::Ethereum);
    let solution = Solution::new(
        alice_address(),
        bob_address(),
        token_in,
        token_out,
        amount_in,
        amount_out,
        BigUint::from(2_433_673_399u64),
        vec![swap],
    );
    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();
    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;

    write_calldata_to_file(
        "test_single_encoding_strategy_native_eth_input",
        encode(&calldata).as_str(),
    );
}

fn sky_component(id: &str, component_type: &str, gem: &str) -> ProtocolComponent {
    ProtocolComponent {
        id: String::from(id),
        protocol_system: String::from("sky"),
        static_attributes: HashMap::from([
            (String::from("component_type"), Bytes::from(component_type.as_bytes().to_vec())),
            (String::from("gem"), Bytes::from(gem)),
        ]),
        ..Default::default()
    }
}

#[test]
fn test_single_encoding_strategy_sky() {
    // USDC -> (LitePSM) -> DAI
    let usdc = Bytes::from("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48");
    let dai = Bytes::from("0x6b175474e89094c44da98b954eedeac495271d0f");
    let psm = sky_component(
        "0xf6e72db5454dd049d0788e411b06cfaf16853042",
        "psm",
        "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
    );
    let swap =
        Swap::new(psm, default_token(usdc.clone()), default_token(dai.clone()), BigUint::ZERO);

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        usdc,
        dai,
        BigUint::from_str("1000000000").unwrap(), // 1000 USDC
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_single_encoding_strategy_sky", hex_calldata.as_str());
}

#[test]
fn test_sequential_encoding_strategy_sky() {
    // DAI -> (DaiUsds converter) -> USDS -> (UsdsPsmWrapper) -> USDC
    let dai = Bytes::from("0x6b175474e89094c44da98b954eedeac495271d0f");
    let usds = Bytes::from("0xdc035d45d973e3ec169d2276ddab16f1e407384f");
    let usdc = Bytes::from("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48");
    let converter = sky_component(
        "0x3225737a9bbb6473cb4a45b7244aca2befdb276a",
        "converter",
        "0xdc035d45d973e3ec169d2276ddab16f1e407384f",
    );
    let wrapper = sky_component(
        "0xa188eec8f81263234da3622a406892f3d630f98c",
        "psm_wrapper",
        "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
    );
    let swap1 = Swap::new(
        converter,
        default_token(dai.clone()),
        default_token(usds.clone()),
        BigUint::ZERO,
    );
    let swap2 = Swap::new(wrapper, default_token(usds), default_token(usdc.clone()), BigUint::ZERO);

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let solution = Solution::new(
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        Bytes::from_str("0xcd09f75E2BF2A4d11F3AB23f1389FcC1621c0cc2").unwrap(),
        dai,
        usdc,
        BigUint::from_str("1000000000000000000000").unwrap(), // 1000 DAI
        BigUint::from_str("1000").unwrap(),
        BigUint::from_str("980").unwrap(),
        vec![swap1, swap2],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file("test_sequential_encoding_strategy_sky", hex_calldata.as_str());
}

/// A swap on ElFomoFi's Base book of `base` against USDC, selling `token_in` for `token_out`, as
/// `protocol_system` labels it, with `user_data` when given.
fn elfomofi_swap_as(
    protocol_system: &str,
    base: Bytes,
    token_in: Bytes,
    token_out: Bytes,
    user_data: Option<String>,
) -> Swap {
    let swap = Swap::new(
        ProtocolComponent {
            protocol_system: protocol_system.into(),
            chain: Chain::Base,
            tokens: vec![base, usdc_on_base()],
            ..Default::default()
        },
        default_token(token_in),
        default_token(token_out),
        BigUint::ZERO,
    );
    match user_data {
        Some(data) => swap.with_user_data(Bytes::from(data.into_bytes())),
        None => swap,
    }
}

/// A swap on ElFomoFi's Base book of `base` against USDC through `ElfomofiExecutor`.
fn elfomofi_swap(base: Bytes, token_in: Bytes, token_out: Bytes) -> Swap {
    elfomofi_swap_as(ELFOMOFI_PROTOCOL_SYSTEM, base, token_in, token_out, None)
}

/// Sells 0.1 WETH for USDC on ElFomoFi's Base book.
#[test]
fn test_single_encoding_strategy_elfomofi() {
    write_route(
        "test_single_encoding_strategy_elfomofi",
        Chain::Base,
        100_000_000_000_000_000,
        vec![elfomofi_swap(weth_on_base(), weth_on_base(), usdc_on_base())],
    );
}

/// Sells 0.01 cbBTC for USDC on ElFomoFi's Base cbBTC book, then that USDC for WETH on its WETH
/// book: the second hop is funded by the first hop's output.
#[test]
fn test_sequential_encoding_strategy_elfomofi() {
    write_route(
        "test_sequential_encoding_strategy_elfomofi",
        Chain::Base,
        1_000_000,
        vec![
            elfomofi_swap(cbbtc_on_base(), cbbtc_on_base(), usdc_on_base()),
            elfomofi_swap(weth_on_base(), usdc_on_base(), weth_on_base()),
        ],
    );
}

/// Uniswap V3's USDC/WETH pool on Base at 0.05%, the fallback of the ElFomoFi and Hanji WETH legs.
const BASE_USDC_WETH_USV3: &str = "0xd0b53d9277642d899df5c87a3966a349a798f224";
/// Uniswap V3's cbBTC/USDC pool on Base at 0.05%, the fallback of the ElFomoFi and Hanji cbBTC
/// legs.
const BASE_CBBTC_USDC_USV3: &str = "0xfbb6eed8e7aa03b138556eedaf5d271a5e1e43ef";

/// An ElFomoFi swap through its fallback router, with `user_data` naming the Uniswap V3 `pool`.
fn elfomofi_fallback_swap(base: Bytes, token_in: Bytes, token_out: Bytes, pool: &str) -> Swap {
    elfomofi_swap_as(
        ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM,
        base,
        token_in,
        token_out,
        Some(format!(r#"{{"fallback_protocol":"uniswap_v3","pool":"{pool}"}}"#)),
    )
}

/// Sells 0.1 WETH for USDC through ElFomoFi's fallback router.
#[test]
fn test_single_encoding_strategy_elfomofi_fallback_sell_weth() {
    write_route(
        "test_single_encoding_strategy_elfomofi_fallback_sell_weth",
        Chain::Base,
        100_000_000_000_000_000,
        vec![elfomofi_fallback_swap(
            weth_on_base(),
            weth_on_base(),
            usdc_on_base(),
            BASE_USDC_WETH_USV3,
        )],
    );
}

/// Buys WETH with 300 USDC through ElFomoFi's fallback router.
#[test]
fn test_single_encoding_strategy_elfomofi_fallback_buy_weth() {
    write_route(
        "test_single_encoding_strategy_elfomofi_fallback_buy_weth",
        Chain::Base,
        300_000_000,
        vec![elfomofi_fallback_swap(
            weth_on_base(),
            usdc_on_base(),
            weth_on_base(),
            BASE_USDC_WETH_USV3,
        )],
    );
}

/// The route of `test_sequential_encoding_strategy_elfomofi`, both hops through ElFomoFi's
/// fallback router: the second hop is funded by the first hop's output.
#[test]
fn test_sequential_encoding_strategy_elfomofi_fallback() {
    write_route(
        "test_sequential_encoding_strategy_elfomofi_fallback",
        Chain::Base,
        1_000_000,
        vec![
            elfomofi_fallback_swap(
                cbbtc_on_base(),
                cbbtc_on_base(),
                usdc_on_base(),
                BASE_CBBTC_USDC_USV3,
            ),
            elfomofi_fallback_swap(
                weth_on_base(),
                usdc_on_base(),
                weth_on_base(),
                BASE_USDC_WETH_USV3,
            ),
        ],
    );
}

/// Writes the calldata of `swaps`, encoded as one route on `chain` for Bob, under `name`. The
/// route sells `amount` of the first swap's input for the last swap's output, with a minimum of 1.
fn write_route(name: &str, chain: Chain, amount: u128, swaps: Vec<Swap>) {
    let token_in = swaps[0].token_in().address.clone();
    let token_out = swaps
        .last()
        .expect("a route has a swap")
        .token_out()
        .address
        .clone();
    let solution = Solution::new(
        bob_address(),
        bob_address(),
        token_in,
        token_out,
        BigUint::from(amount),
        BigUint::from(1u8),
        BigUint::from(1u8),
        swaps,
    );
    write_solution_calldata(name, chain, &solution, None, 0);
}

fn weth_on_base() -> Bytes {
    Bytes::from("0x4200000000000000000000000000000000000006")
}

fn usdc_on_base() -> Bytes {
    Bytes::from("0x833589fcd6edb6e08f4c7c32d4f71b54bda02913")
}

fn cbbtc_on_base() -> Bytes {
    Bytes::from("0xcbb7c0000ab88b473b1f5afd9ef808440eed33bf")
}

/// A swap on LiquidFi's BSC pair of USDT and `other`, selling `token_in` for `token_out`.
fn liquidfi_swap(other: Bytes, token_in: Bytes, token_out: Bytes) -> Swap {
    Swap::new(
        ProtocolComponent {
            protocol_system: LIQUIDFI_PROTOCOL_SYSTEM.into(),
            chain: Chain::Bsc,
            tokens: vec![usdt_on_bsc(), other],
            ..Default::default()
        },
        default_token(token_in),
        default_token(token_out),
        BigUint::ZERO,
    )
}

fn usdt_on_bsc() -> Bytes {
    Bytes::from("0x55d398326f99059ff775485246999027b3197955")
}

fn wbnb_on_bsc() -> Bytes {
    Bytes::from("0xbb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c")
}

fn usdc_on_bsc() -> Bytes {
    Bytes::from("0x8ac76a51cc950d9822d68b83fe1ad97b32cd580d")
}

/// Sells 0.1 WBNB for USDT on LiquidFi's BSC WBNB pair.
#[test]
fn test_single_encoding_strategy_liquidfi() {
    write_route(
        "test_single_encoding_strategy_liquidfi",
        Chain::Bsc,
        100_000_000_000_000_000,
        vec![liquidfi_swap(wbnb_on_bsc(), wbnb_on_bsc(), usdt_on_bsc())],
    );
}

/// Sells 100 USDC for USDT on LiquidFi's BSC USDC pair, then that USDT for WBNB on its WBNB pair:
/// the second hop is funded by the first hop's output.
#[test]
fn test_sequential_encoding_strategy_liquidfi() {
    write_route(
        "test_sequential_encoding_strategy_liquidfi",
        Chain::Bsc,
        100_000_000_000_000_000_000,
        vec![
            liquidfi_swap(usdc_on_bsc(), usdc_on_bsc(), usdt_on_bsc()),
            liquidfi_swap(wbnb_on_bsc(), usdt_on_bsc(), wbnb_on_bsc()),
        ],
    );
}

/// A swap on BaiBai's `base` pair, selling `token_in` for `token_out`.
fn baibai_swap(base: Bytes, token_in: Bytes, token_out: Bytes) -> Swap {
    Swap::new(
        ProtocolComponent {
            protocol_system: "pamm:baibai".into(),
            static_attributes: HashMap::from([
                ("base".into(), base),
                ("quote".into(), usdc_on_base()),
            ]),
            ..Default::default()
        },
        default_token(token_in),
        default_token(token_out),
        BigUint::ZERO,
    )
}

#[test]
fn test_single_encoding_strategy_baibai_sell_base() {
    write_route(
        "test_single_encoding_strategy_baibai_sell_base",
        Chain::Base,
        10_000_000_000_000_000,
        vec![baibai_swap(weth_on_base(), weth_on_base(), usdc_on_base())],
    );
}

#[test]
fn test_single_encoding_strategy_baibai_buy_base() {
    write_route(
        "test_single_encoding_strategy_baibai_buy_base",
        Chain::Base,
        10_000_000,
        vec![baibai_swap(weth_on_base(), usdc_on_base(), weth_on_base())],
    );
}

#[test]
fn test_sequential_encoding_strategy_baibai() {
    // cbBTC -> (Aerodrome Slipstreams cbBTC/USDC) -> USDC -> (BaiBai WETH/USDC) -> WETH
    let slipstreams_cbbtc_usdc_pool = ProtocolComponent {
        id: String::from("0x4e962BB3889Bf030368F56810A9c96B83CB3E778"),
        protocol_system: String::from("aerodrome_slipstreams"),
        static_attributes: HashMap::from([(
            "tick_spacing".to_string(),
            Bytes::from(BigInt::from(100).to_signed_bytes_be()),
        )]),
        ..Default::default()
    };
    write_route(
        "test_sequential_encoding_strategy_baibai",
        Chain::Base,
        100_000,
        vec![
            Swap::new(
                slipstreams_cbbtc_usdc_pool,
                default_token(cbbtc_on_base()),
                default_token(usdc_on_base()),
                BigUint::ZERO,
            ),
            baibai_swap(weth_on_base(), usdc_on_base(), weth_on_base()),
        ],
    );
}

const HANJI_ETH_USDC: &str = "0x6a6951db3bb99f76a8ccb9f8a8399b613666298b";
const HANJI_CBBTC_USDC: &str = "0x15c8cb4e336b1e478d155d813830129fb225eee3";
const HANJI_CBBTC_ETH: &str = "0xf455b3c0756908c6a2f44a7f7390053cfe354eea";

/// A swap on the Hanji market behind `orderbook`, whose tokens are `base_token` then
/// `quote_token` (native ETH as the zero address, as the book feed publishes it), selling the base
/// token when `sell_base`.
fn hanji_swap(orderbook: &str, base_token: Bytes, quote_token: Bytes, sell_base: bool) -> Swap {
    hanji_swap_as(HANJI_PROTOCOL_SYSTEM, orderbook, base_token, quote_token, sell_base)
}

/// A swap on the Hanji market behind `orderbook` labelled `protocol_system`, whose tokens are
/// `base_token` then `quote_token`, selling the base token when `sell_base`.
fn hanji_swap_as(
    protocol_system: &str,
    orderbook: &str,
    base_token: Bytes,
    quote_token: Bytes,
    sell_base: bool,
) -> Swap {
    let (token_in, token_out) = if sell_base {
        (base_token.clone(), quote_token.clone())
    } else {
        (quote_token.clone(), base_token.clone())
    };
    let market = ProtocolComponent {
        protocol_system: protocol_system.into(),
        tokens: vec![base_token, quote_token],
        static_attributes: HashMap::from([(
            HANJI_ORDERBOOK_ATTRIBUTE.into(),
            Bytes::from(orderbook),
        )]),
        ..Default::default()
    };
    Swap::new(market, default_token(token_in), default_token(token_out), BigUint::ZERO)
}

#[test]
fn test_single_encoding_strategy_hanji_sell_eth() {
    write_route(
        "test_single_encoding_strategy_hanji_sell_eth",
        Chain::Base,
        1_000_000_000_000_000_000,
        vec![hanji_swap(HANJI_ETH_USDC, eth(), usdc_on_base(), true)],
    );
}

#[test]
fn test_single_encoding_strategy_hanji_buy_eth() {
    write_route(
        "test_single_encoding_strategy_hanji_buy_eth",
        Chain::Base,
        1_000_000_000,
        vec![hanji_swap(HANJI_ETH_USDC, eth(), usdc_on_base(), false)],
    );
}

#[test]
fn test_single_encoding_strategy_hanji_sell_cbbtc() {
    write_route(
        "test_single_encoding_strategy_hanji_sell_cbbtc",
        Chain::Base,
        1_000_000,
        vec![hanji_swap(HANJI_CBBTC_USDC, cbbtc_on_base(), usdc_on_base(), true)],
    );
}

#[test]
fn test_single_encoding_strategy_hanji_buy_cbbtc() {
    write_route(
        "test_single_encoding_strategy_hanji_buy_cbbtc",
        Chain::Base,
        1_000_000_000,
        vec![hanji_swap(HANJI_CBBTC_USDC, cbbtc_on_base(), usdc_on_base(), false)],
    );
}

/// cbBTC/ETH has native ETH as its quote: selling cbBTC pays out native ETH.
#[test]
fn test_single_encoding_strategy_hanji_sell_cbbtc_for_eth() {
    write_route(
        "test_single_encoding_strategy_hanji_sell_cbbtc_for_eth",
        Chain::Base,
        1_000_000,
        vec![hanji_swap(HANJI_CBBTC_ETH, cbbtc_on_base(), eth(), true)],
    );
}

/// Buying cbBTC with native ETH sends it as `msg.value`.
#[test]
fn test_single_encoding_strategy_hanji_buy_cbbtc_with_eth() {
    write_route(
        "test_single_encoding_strategy_hanji_buy_cbbtc_with_eth",
        Chain::Base,
        100_000_000_000_000_000,
        vec![hanji_swap(HANJI_CBBTC_ETH, cbbtc_on_base(), eth(), false)],
    );
}

/// ETH -> (Hanji ETH/USDC) -> USDC -> (Hanji cbBTC/USDC) -> cbBTC: the second hop is funded by
/// the first hop's output at the router, which it approves to the second orderbook.
#[test]
fn test_sequential_encoding_strategy_hanji() {
    write_route(
        "test_sequential_encoding_strategy_hanji",
        Chain::Base,
        1_000_000_000_000_000_000,
        vec![
            hanji_swap(HANJI_ETH_USDC, eth(), usdc_on_base(), true),
            hanji_swap(HANJI_CBBTC_USDC, cbbtc_on_base(), usdc_on_base(), false),
        ],
    );
}

/// A swap through `HanjiFallbackRouter` on the Hanji market behind `orderbook`, whose tokens are
/// `base_token` then `quote_token` (WETH for a native side, as a feed built for the fallback router
/// publishes it), selling the base token when `sell_base`, with the Uniswap V3 `pool` as fallback.
fn hanji_fallback_swap(
    orderbook: &str,
    base_token: Bytes,
    quote_token: Bytes,
    sell_base: bool,
    pool: &str,
) -> Swap {
    hanji_swap_as(HANJI_FALLBACK_PROTOCOL_SYSTEM, orderbook, base_token, quote_token, sell_base)
        .with_user_data(Bytes::from(
            format!(r#"{{"fallback_protocol":"uniswap_v3","pool":"{pool}"}}"#).as_bytes(),
        ))
}

/// Selling 0.5 WETH for USDC: the fallback router unwraps it and sends native ETH.
#[test]
fn test_single_encoding_strategy_hanji_fallback_sell_weth() {
    write_route(
        "test_single_encoding_strategy_hanji_fallback_sell_weth",
        Chain::Base,
        500_000_000_000_000_000,
        vec![hanji_fallback_swap(
            HANJI_ETH_USDC,
            weth_on_base(),
            usdc_on_base(),
            true,
            BASE_USDC_WETH_USV3,
        )],
    );
}

/// Buying WETH with 1,000 USDC: the fallback router wraps the native ETH it receives.
#[test]
fn test_single_encoding_strategy_hanji_fallback_buy_weth() {
    write_route(
        "test_single_encoding_strategy_hanji_fallback_buy_weth",
        Chain::Base,
        1_000_000_000,
        vec![hanji_fallback_swap(
            HANJI_ETH_USDC,
            weth_on_base(),
            usdc_on_base(),
            false,
            BASE_USDC_WETH_USV3,
        )],
    );
}

/// WETH -> (Hanji ETH/USDC) -> USDC -> (Hanji cbBTC/USDC) -> cbBTC, both through the fallback
/// router: the second hop is funded by the first hop's output.
#[test]
fn test_sequential_encoding_strategy_hanji_fallback() {
    write_route(
        "test_sequential_encoding_strategy_hanji_fallback",
        Chain::Base,
        500_000_000_000_000_000,
        vec![
            hanji_fallback_swap(
                HANJI_ETH_USDC,
                weth_on_base(),
                usdc_on_base(),
                true,
                BASE_USDC_WETH_USV3,
            ),
            hanji_fallback_swap(
                HANJI_CBBTC_USDC,
                cbbtc_on_base(),
                usdc_on_base(),
                false,
                BASE_CBBTC_USDC_USV3,
            ),
        ],
    );
}

/// Infinity static attributes: LP fee and the `parameters` word with the low byte of the tick
/// spacing or bin step at byte 29 and no hook bits. The live pools used here fit in that byte.
fn pancakeswap_infinity_attributes(lp_fee: u32, step_low_byte: u8) -> HashMap<String, Bytes> {
    let mut parameters = vec![0u8; 32];
    parameters[29] = step_low_byte;
    HashMap::from([
        ("key_lp_fee".to_string(), Bytes::from(BigInt::from(lp_fee).to_signed_bytes_be())),
        ("parameters".to_string(), Bytes::from(parameters)),
    ])
}

#[test]
fn test_single_encoding_strategy_pancakeswap_infinity_bin_eth_in() {
    // Note: This test does not assert anything. It is only used to obtain integration
    // test data for our router solidity test.
    //
    //   ETH ──(Infinity Bin)──> USDC
    //
    // Native input settles by value in the Vault callback. The Forge test runs a USDC -> ETH leg
    // first, since only the USDC it leaves in the pool lets ETH -> USDC fill at the fork block.
    let usdc = usdc_on_base();

    // Live Base ETH/USDC Bin pool: LP fee 201, bin step 10.
    let swap = Swap::new(
        ProtocolComponent {
            id: "pancakeswap_infinity_bin_eth_usdc".to_string(),
            protocol_system: "pancakeswap_infinity_bin".to_string(),
            static_attributes: pancakeswap_infinity_attributes(201, 10),
            ..Default::default()
        },
        default_token(eth()),
        default_token(usdc.clone()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Base);

    let solution = Solution::new(
        bob_address(),
        bob_address(),
        eth(),
        usdc,
        BigUint::from(15_208_480_279_872u64),
        // The swap's output after the Forge test's first leg, so the replay must match it exactly.
        BigUint::from(49_999u64),
        BigUint::from(49_999u64),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        Chain::Base.id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_single_encoding_strategy_pancakeswap_infinity_bin_eth_in",
        hex_calldata.as_str(),
    );
}

#[test]
fn test_sequential_encoding_strategy_pancakeswap_infinity_cl_to_bin() {
    // Note: This test does not assert anything. It is only used to obtain integration
    // test data for our router solidity test.
    //
    //   USDT ──(Infinity CL)──> USDC ──(Infinity Bin)──> ETH
    //
    // Two Infinity hops, so two vault locks back to back, ending in native ETH. The encoder
    // rebuilds each PoolKey from the static attributes; the component ids are not encoded.
    let usdt = Bytes::from("0xfde4C96c8593536E31F229EA8f37b2ADa2699bb2");
    let usdc = usdc_on_base();

    // Live Base USDC/USDT CL pool: LP fee 5, tick spacing 2.
    let cl_swap = Swap::new(
        ProtocolComponent {
            id: "pancakeswap_infinity_cl_usdc_usdt".to_string(),
            protocol_system: "pancakeswap_infinity_cl".to_string(),
            static_attributes: pancakeswap_infinity_attributes(5, 2),
            ..Default::default()
        },
        default_token(usdt.clone()),
        default_token(usdc.clone()),
        BigUint::ZERO,
    );
    // Live Base ETH/USDC Bin pool: LP fee 201, bin step 10.
    let bin_swap = Swap::new(
        ProtocolComponent {
            id: "pancakeswap_infinity_bin_eth_usdc".to_string(),
            protocol_system: "pancakeswap_infinity_bin".to_string(),
            static_attributes: pancakeswap_infinity_attributes(201, 10),
            ..Default::default()
        },
        default_token(usdc),
        default_token(eth()),
        BigUint::ZERO,
    );

    let encoder = get_tycho_router_encoder(Chain::Base);

    // ETH goes to BOB: ALICE carries an EIP-7702 delegation on Base that forwards any ETH it
    // receives, which hides an ETH balance diff.
    let solution = Solution::new(
        alice_address(),
        bob_address(),
        usdt,
        eth(),
        BigUint::from(100_000u64),
        // The route's output at the Forge test's fork block, so the replay must match it exactly.
        BigUint::from(30_412_401_940_077u64),
        BigUint::from(30_412_401_940_077u64),
        vec![cl_swap, bin_swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        Chain::Base.id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    let hex_calldata = encode(&calldata);
    write_calldata_to_file(
        "test_sequential_encoding_strategy_pancakeswap_infinity_cl_to_bin",
        hex_calldata.as_str(),
    );
}

/// A quote recorded from Euclid's gateway: 0.003 WETH for USDC, requested for the TychoRouter
/// the Forge setup deploys as sender and receiver, so the order admits that router and pays to
/// it. `TychoRouterForEuclidTest` fills the calldata written here on a fork pinned at the block
/// the quote was recorded at.
const EUCLID_QUOTE_AMOUNT_IN: &str = "3000000000000000";
const EUCLID_QUOTE_AMOUNT_OUT: &str = "6241692";
const EUCLID_QUOTE_CALLDATA: &str = "0x5a09984300000000000000000000000000000000000000006af30923b32dc5212b477b5c000000000000000000000000a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48000000000000000000000000c02aaa39b223fe8d0a0e5c4f27ead9083c756cc20000000000000000000000002e5c8ab45381393443cbb18542b7f4c38c5604920000000000000000000000006bc529dc7b81a031828ddce2bc419d01ff268c6600000000000000000000000000000000000000000000000000000000005f3d9c000000000000000000000000000000000000000000000000000aa87bee5380000000000000000000000000000000000000000000000000000000000000000140000000000000000000000000000000000000000000000000000aa87bee5380000000000000000000000000006bc529dc7b81a031828ddce2bc419d01ff268c660000000000000000000000000000000000000000000000000000000000000041ce99310be418235a75297ac077298e92cb69e95d755e1b1d2546362acbfb574f0736ad242f5662c0dfb0becda5b0cb4b6afc88ffb23897c7996a6ed6303510e31b00000000000000000000000000000000000000000000000000000000000000";

/// Encodes a swap of `given_amount` WETH through the recorded Euclid quote and writes the router
/// calldata under `test_identifier`. The quote covers 0.003 WETH; the executor lowers the fill
/// to what the route delivers, and the router pays the order's amount pro rata, rounded down.
fn write_euclid_calldata(given_amount: BigUint, test_identifier: &str) {
    let user = Bytes::from_str("0xd2068e04cf586f76eece7ba5beb779d7bb1474a1").unwrap();
    let token_in = weth();
    let token_out = usdc();
    let quote_amount_in = BigUint::from_str(EUCLID_QUOTE_AMOUNT_IN).unwrap();
    let quote_amount_out = BigUint::from_str(EUCLID_QUOTE_AMOUNT_OUT).unwrap();

    let euclid_state = MockRFQState {
        quote_amount_in: Some(quote_amount_in.clone()),
        quote_amount_out: quote_amount_out.clone(),
        quote_data: HashMap::from([(
            "calldata".to_string(),
            Bytes::from_str(EUCLID_QUOTE_CALLDATA).unwrap(),
        )]),
        ..Default::default()
    };
    let euclid_component = ProtocolComponent {
        id: String::from("euclid-rfq"),
        protocol_system: String::from("rfq:euclid"),
        ..Default::default()
    };
    let swap = Swap::new(
        euclid_component,
        default_token(token_in.clone()),
        default_token(token_out.clone()),
        BigUint::ZERO,
    )
    .with_estimated_amount_in(quote_amount_in.clone())
    .with_protocol_state(Arc::new(euclid_state));

    let encoder = get_tycho_router_encoder(Chain::Ethereum);

    let expected_amount_out = &quote_amount_out * &given_amount / &quote_amount_in;
    let solution = Solution::new(
        user.clone(),
        user,
        token_in,
        token_out,
        given_amount,
        expected_amount_out.clone(),
        // 2% below the quote
        &expected_amount_out * BigUint::from(9800u64) / BigUint::from(10_000u64),
        vec![swap],
    );

    let encoded_solution = encoder
        .encode_solutions(vec![solution.clone()])
        .unwrap()[0]
        .clone();

    let calldata = encode_tycho_router_call(
        eth_chain().id(),
        &encoded_solution,
        &solution,
        &eth(),
        None,
        0,
        &Bytes::zero(20),
        &BigUint::ZERO,
    )
    .unwrap()
    .data;
    write_calldata_to_file(test_identifier, hex::encode(&calldata).as_str());
}

#[test]
fn test_single_encoding_strategy_euclid() {
    write_euclid_calldata(
        BigUint::from_str(EUCLID_QUOTE_AMOUNT_IN).unwrap(),
        "test_single_encoding_strategy_euclid",
    );
}

#[test]
fn test_single_encoding_strategy_euclid_partial_fill() {
    // Half of what the quote was signed for reaches the executor.
    write_euclid_calldata(
        BigUint::from_str(EUCLID_QUOTE_AMOUNT_IN).unwrap() / BigUint::from(2u64),
        "test_single_encoding_strategy_euclid_partial_fill",
    );
}

/// Montra launch pools and tokens on Elysium the router tests swap through. Expected outputs
/// are V4Quoter 0x379F556c5a748BD7Cc9baF0F7A344094Ac1814f5 `quoteExactInputSingle` (one hop) and
/// `quoteExactInput` (two hops) results at Elysium block 6024400, the fork block of
/// UniswapV4Montra.t.sol.
mod montra {
    /// Native HYPE (currency0) / launch token.
    pub const BUY_POOL: &str = "0x850fd929fb9399c5d881c587a601e47b8eb20b361bb224651fcd2883852e22e9";
    pub const BUY_POOL_TOKEN: &str = "0x95925e9c25fe28a046bcd43662b826afac06b22d";
    /// Native HYPE (currency0) / launch token.
    pub const NATIVE_SELL_POOL: &str =
        "0x35bd0e6a8b82e0e18b0381757d97ba01cde11a02740f006132dd40395ffc8ce2";
    pub const NATIVE_SELL_POOL_TOKEN: &str = "0x32193afd14c53f12c45a4c04eca9f7ba98e3ec71";
    /// wNVDAx (currency0, 18 decimals) / launch token.
    pub const ERC20_POOL: &str =
        "0x33f724fd9727a72d72c2777a17577874e02fa4a6207f88177bedad3c207cc28a";
    pub const ERC20_POOL_TOKEN: &str = "0xec8a718f0bc06c25b92082f7ba595931e0d579dc";
    pub const WNVDAX: &str = "0x11265018bf2d5a99fb71efae73ad670203c1df44";
}

/// The component the `uniswap_v4_hooks` Elysium extractor emits for the Montra pool `pool_id`:
/// a Uniswap V4 pool with Montra's `LaunchHook`, the dynamic-fee flag and tick spacing 200.
fn montra_component(pool_id: &str) -> ProtocolComponent {
    ProtocolComponent {
        id: pool_id.to_string(),
        protocol_system: "uniswap_v4_hooks".to_string(),
        static_attributes: HashMap::from([
            ("key_lp_fee".to_string(), Bytes::from("0x00800000")),
            ("tick_spacing".to_string(), Bytes::from("0x00c8")),
            ("hooks".to_string(), Bytes::from("0x6b1216a40b65c83e9c9e18a562c446697b8cf8ec")),
            ("pool_id".to_string(), Bytes::from(pool_id)),
        ]),
        ..Default::default()
    }
}

/// A Montra trade on Elysium through the router: its hops as (pool, token in, token out), the
/// amounts the router checks and the client fee it takes.
struct MontraTrade {
    hops: Vec<(&'static str, Bytes, Bytes)>,
    amount_in: &'static str,
    expected_amount_out: &'static str,
    /// `None`: 1% below the expected output, which a correct swap clears with room to spare.
    min_amount_out: Option<&'static str>,
    user_transfer_type: UserTransferType,
    /// In the router's fee units (`ONE_PERCENT_IN_FEE_UNITS` is 1%).
    client_fee_units: u32,
}

/// Writes the router calldata of `trade` under `name`, for UniswapV4Montra.t.sol, which runs it
/// and asserts the output.
fn write_montra_trade(name: &str, trade: MontraTrade) {
    let token_in = trade.hops[0].1.clone();
    let token_out = trade.hops[trade.hops.len() - 1]
        .2
        .clone();
    let expected_amount_out = BigUint::from_str(trade.expected_amount_out).unwrap();
    let min_amount_out = trade.min_amount_out.map_or_else(
        || &expected_amount_out * 99u32 / 100u32,
        |min| BigUint::from_str(min).unwrap(),
    );
    let swaps = trade
        .hops
        .into_iter()
        .map(|(pool, hop_in, hop_out)| {
            Swap::new(
                montra_component(pool),
                default_token(hop_in),
                default_token(hop_out),
                BigUint::ZERO,
            )
        })
        .collect();
    let solution = Solution::new(
        alice_address(),
        alice_address(),
        token_in,
        token_out,
        BigUint::from_str(trade.amount_in).unwrap(),
        expected_amount_out,
        min_amount_out,
        swaps,
    )
    .with_user_transfer_type(trade.user_transfer_type);
    write_solution_calldata(
        name,
        Chain::Elysium,
        &solution,
        Some(get_signer()),
        trade.client_fee_units,
    );
}

fn hype() -> Bytes {
    Chain::Elysium.native_token().address
}

#[test]
fn test_single_encoding_strategy_montra_native_quote_buy() {
    // HYPE ───(Montra 0x850fd929)──> launch token, 1 HYPE paid as value
    write_montra_trade(
        "test_single_encoding_strategy_montra_native_quote_buy",
        MontraTrade {
            hops: vec![(montra::BUY_POOL, hype(), Bytes::from(montra::BUY_POOL_TOKEN))],
            amount_in: "1000000000000000000",
            expected_amount_out: "22658136496415342153969658",
            min_amount_out: None,
            user_transfer_type: UserTransferType::TransferFrom,
            client_fee_units: 0,
        },
    );
}

#[test]
fn test_evm_single_encoding_strategy_montra_native_quote_sell() {
    // launch token ───(Montra 0x35bd0e6a)──> HYPE, 1e24 of the token through Permit2
    write_montra_trade(
        "test_single_encoding_strategy_montra_native_quote_sell",
        MontraTrade {
            hops: vec![(
                montra::NATIVE_SELL_POOL,
                Bytes::from(montra::NATIVE_SELL_POOL_TOKEN),
                hype(),
            )],
            amount_in: "1000000000000000000000000",
            expected_amount_out: "5092761962617617745",
            min_amount_out: None,
            user_transfer_type: UserTransferType::TransferFromPermit2,
            client_fee_units: 0,
        },
    );
}

#[test]
fn test_evm_single_encoding_strategy_montra_erc20_quote_sell() {
    // launch token ───(Montra 0x33f724fd)──> wNVDAx, 1e24 of the token through Permit2
    write_montra_trade(
        "test_single_encoding_strategy_montra_erc20_quote_sell",
        MontraTrade {
            hops: vec![(
                montra::ERC20_POOL,
                Bytes::from(montra::ERC20_POOL_TOKEN),
                Bytes::from(montra::WNVDAX),
            )],
            amount_in: "1000000000000000000000000",
            expected_amount_out: "22834129896015656",
            min_amount_out: None,
            user_transfer_type: UserTransferType::TransferFromPermit2,
            client_fee_units: 0,
        },
    );
}

#[test]
fn test_evm_single_encoding_strategy_montra_erc20_quote_buy() {
    // wNVDAx ───(Montra 0x33f724fd)──> launch token, 0.01 wNVDAx through Permit2: the hook takes
    // its fee from the ERC-20 input.
    write_montra_trade(
        "test_single_encoding_strategy_montra_erc20_quote_buy",
        MontraTrade {
            hops: vec![(
                montra::ERC20_POOL,
                Bytes::from(montra::WNVDAX),
                Bytes::from(montra::ERC20_POOL_TOKEN),
            )],
            amount_in: "10000000000000000",
            expected_amount_out: "428563952001316776957803",
            min_amount_out: None,
            user_transfer_type: UserTransferType::TransferFromPermit2,
            client_fee_units: 0,
        },
    );
}

/// launch token ───(Montra 0x35bd0e6a, sell)──> HYPE ───(Montra 0x850fd929, buy)──> launch token
///
/// Both hops are one grouped Uniswap V4 swap, so the second Montra hop is a non-first hop of the
/// group, settled inside the same unlock. The client takes 1% (`ONE_PERCENT_IN_FEE_UNITS`) of the
/// 105599768801641583489401170 output, 1055997688016415834894011, and the minimum output is
/// exactly what Alice then receives, so the slippage check binds: `binding_min` writes it, and
/// `one_above` asks for one unit more, which the router refuses.
#[rstest::rstest]
#[case::binding_min(
    "test_single_encoding_strategy_montra_grouped_sell_then_buy_with_client_fee",
    "104543771113625167654507159"
)]
#[case::one_above(
    "test_single_encoding_strategy_montra_grouped_sell_then_buy_min_out_one_above",
    "104543771113625167654507160"
)]
fn test_evm_single_encoding_strategy_montra_grouped_sell_then_buy(
    #[case] name: &str,
    #[case] min_amount_out: &'static str,
) {
    write_montra_trade(
        name,
        MontraTrade {
            hops: vec![
                (montra::NATIVE_SELL_POOL, Bytes::from(montra::NATIVE_SELL_POOL_TOKEN), hype()),
                (montra::BUY_POOL, hype(), Bytes::from(montra::BUY_POOL_TOKEN)),
            ],
            amount_in: "1000000000000000000000000",
            expected_amount_out: "105599768801641583489401170",
            min_amount_out: Some(min_amount_out),
            user_transfer_type: UserTransferType::TransferFromPermit2,
            client_fee_units: ONE_PERCENT_IN_FEE_UNITS,
        },
    );
}

const BASE_ZBTC: &str = "0xa4ec5895bdcd4b48a86839aaf0a263125eab997d";
const BASE_POLYMARKET: &str = "0xc8c247c166a25972ec0f6f8c1ea04a2141073b07";
/// The DODO AMM V2 ZBTC/Polymarket pair on Base at fee 1 bps.
const BASE_DODO_ZBTC_POLYMARKET_FEE_1: &str = "0x9b2ed2b8578e105d94d1df36c5d836d54abdfaa9";
/// The DODO AMM V2 ZBTC/Polymarket pair on Base at fee 5 bps.
const BASE_DODO_ZBTC_POLYMARKET_FEE_5: &str = "0x4c02826fb6b8c385074ca959eea42bebee322231";
/// The DODO AMM V2 ZBTC/Polymarket pair on Base at fee 100 bps.
const BASE_DODO_ZBTC_POLYMARKET_FEE_100: &str = "0xee68226a772b1d0d514d01f346de279748880bfd";
/// The DODO AMM V2 WETH/ZBTC pair on Base at fee 30 bps.
const BASE_DODO_WETH_ZBTC_FEE_30: &str = "0x49412f7a4d33367a8101d3df2a94f0e84d987ccf";

/// A swap on the DODO AMM V2 `pair` with fee `fee_bps`, selling `token_in` for `token_out`.
fn dodo_amm_v2_swap(
    pair: &str,
    fee_bps: i64,
    token_in: impl Into<Bytes>,
    token_out: impl Into<Bytes>,
) -> Swap {
    Swap::new(
        ProtocolComponent {
            id: pair.into(),
            protocol_system: "dodo_amm_v2".into(),
            static_attributes: HashMap::from([(
                "fee".into(),
                Bytes::from(BigInt::from(fee_bps).to_signed_bytes_be()),
            )]),
            ..Default::default()
        },
        default_token(token_in.into()),
        default_token(token_out.into()),
        BigUint::ZERO,
    )
}

#[test]
fn test_single_encoding_strategy_dodo_amm_v2_zero_for_one() {
    // ZBTC -> (DODO AMM V2, fee 5) -> Polymarket
    write_route(
        "test_single_encoding_strategy_dodo_amm_v2_zero_for_one",
        Chain::Base,
        1_000_000_000_000_000,
        vec![dodo_amm_v2_swap(BASE_DODO_ZBTC_POLYMARKET_FEE_5, 5, BASE_ZBTC, BASE_POLYMARKET)],
    );
}

#[test]
fn test_single_encoding_strategy_dodo_amm_v2_one_for_zero() {
    // Polymarket -> (DODO AMM V2, fee 5) -> ZBTC
    write_route(
        "test_single_encoding_strategy_dodo_amm_v2_one_for_zero",
        Chain::Base,
        10_000_000_000_000_000_000_000,
        vec![dodo_amm_v2_swap(BASE_DODO_ZBTC_POLYMARKET_FEE_5, 5, BASE_POLYMARKET, BASE_ZBTC)],
    );
}

#[test]
fn test_single_encoding_strategy_dodo_amm_v2_fee_1() {
    // ZBTC -> (DODO AMM V2, fee 1) -> Polymarket
    write_route(
        "test_single_encoding_strategy_dodo_amm_v2_fee_1",
        Chain::Base,
        1_000_000_000_000_000,
        vec![dodo_amm_v2_swap(BASE_DODO_ZBTC_POLYMARKET_FEE_1, 1, BASE_ZBTC, BASE_POLYMARKET)],
    );
}

#[test]
fn test_single_encoding_strategy_dodo_amm_v2_fee_100() {
    // Polymarket -> (DODO AMM V2, fee 100) -> ZBTC
    write_route(
        "test_single_encoding_strategy_dodo_amm_v2_fee_100",
        Chain::Base,
        10_000_000_000_000_000_000_000,
        vec![dodo_amm_v2_swap(BASE_DODO_ZBTC_POLYMARKET_FEE_100, 100, BASE_POLYMARKET, BASE_ZBTC)],
    );
}

#[test]
fn test_sequential_encoding_strategy_dodo_amm_v2() {
    // WETH -> (DODO AMM V2, fee 30) -> ZBTC -> (DODO AMM V2, fee 5) -> Polymarket. The second hop
    // is funded only by the first hop's output, which the first pair sends straight to the second.
    write_route(
        "test_sequential_encoding_strategy_dodo_amm_v2",
        Chain::Base,
        1_000_000_000_000_000,
        vec![
            dodo_amm_v2_swap(BASE_DODO_WETH_ZBTC_FEE_30, 30, weth_on_base(), BASE_ZBTC),
            dodo_amm_v2_swap(BASE_DODO_ZBTC_POLYMARKET_FEE_5, 5, BASE_ZBTC, BASE_POLYMARKET),
        ],
    );
}

#[test]
fn test_split_encoding_strategy_dodo_amm_v2() {
    // ZBTC -> Polymarket, 40% through the fee 5 pair and the rest through the fee 1 pair.
    write_route(
        "test_split_encoding_strategy_dodo_amm_v2",
        Chain::Base,
        1_000_000_000_000_000,
        vec![
            dodo_amm_v2_swap(BASE_DODO_ZBTC_POLYMARKET_FEE_5, 5, BASE_ZBTC, BASE_POLYMARKET)
                .with_split(0.4),
            dodo_amm_v2_swap(BASE_DODO_ZBTC_POLYMARKET_FEE_1, 1, BASE_ZBTC, BASE_POLYMARKET),
        ],
    );
}
