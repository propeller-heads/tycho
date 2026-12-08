require('dotenv').config();
const hre = require("hardhat");
const {deployCreate2} = require("./utils");

// Deploys the fallback router named by FALLBACK_ROUTER: `propamm` (the default),
// `metric`, `bebop`, `hashflow`, `native`, `liquorice`, `baibai`, `hanji` or `elfomofi`.
//
// Every fallback router takes three per-chain singletons: Uniswap V4's PoolManager,
// Fluid's liquidity layer and the Uniswap V3 static quoter. The first two come
// from the chain's executor deployments, the quoter from STATIC_QUOTERS below.
// A missing one is deployed as address(0): the protocol reverts
// ProtocolUnavailable, or Uniswap V3 is quoted by simulation.
// `SUPPORTED_PROTOCOLS` in the Rust encoder must agree with what this deploys;
// its tests check that against executor_deployments.json.
//
// BebopFallbackRouter also takes the Bebop settlement and router, from the chain's
// `rfq:bebop` entry. HashflowFallbackRouter also takes the Hashflow router, from the
// chain's `rfq:hashflow` entry. NativeFallbackRouter also takes the Native router, from
// the chain's `rfq:native` entry. LiquoriceFallbackRouter also takes the Liquorice
// settlement and balance manager, from the chain's `rfq:liquorice` entry; Liquorice
// must then allow the router as a solver. BaibaiFallbackRouter also takes the BaiBai
// entrypoint, from the chain's `pamm:baibai` entry; BaiBai charges the router its own
// taker fee, so it should whitelist the router. HanjiFallbackRouter also takes the
// wrapped native token, from the chain's `native_wrapper` entry; Hanji fills a contract
// off its whitelist against a wider book, so it should whitelist the router.
// ElfomofiFallbackRouter also takes ElFomoFi's router, from the chain's `pamm:elfomofi`
// entry; it calls it with the partner id ElFomoFi assigned to Tycho, which covers any
// Tycho contract as the caller.
//
// Then deploy the matching executor with deploy-executors.js: add an entry with
// the printed router address to executor_deployments.json (`fallback` for
// PropAMMFallbackExecutor, `fallback:rfq:metric` for MetricFallbackExecutor,
// `fallback:rfq:bebop` for BebopFallbackExecutor, `fallback:rfq:hashflow` for
// HashflowFallbackExecutor, `fallback:rfq:native` for NativeFallbackExecutor,
// `fallback:rfq:liquorice` for LiquoriceFallbackExecutor, `fallback:pamm:baibai` for
// BaibaiFallbackExecutor, `fallback:pamm:hanji` for HanjiFallbackExecutor,
// `fallback:pamm:elfomofi` for ElfomofiFallbackExecutor), and the same key to the chain's
// list in deploy-executors.js. A Bebop, Hashflow, Native or Liquorice router also needs its
// address as `fallback_router` under its protocol in protocol_specific_addresses.json;
// Native also needs `router_v6` there.
const executorDeployments = require("../../config/executor_deployments.json");

const ZERO_ADDRESS = "0x0000000000000000000000000000000000000000";

const ROUTERS = {
    propamm: "PropAMMFallbackRouter",
    metric: "MetricFallbackRouter",
    bebop: "BebopFallbackRouter",
    hashflow: "HashflowFallbackRouter",
    native: "NativeFallbackRouter",
    liquorice: "LiquoriceFallbackRouter",
    baibai: "BaibaiFallbackRouter",
    hanji: "HanjiFallbackRouter",
    elfomofi: "ElfomofiFallbackRouter",
};

// Eden Network's Uniswap V3 static quoter, per chain:
// https://github.com/eden-network/uniswap-v3-static-quoter#deployments
// `FALLBACK_STATIC_QUOTER_CHAINS` in the Rust gas estimator lists these chains, to budget
// the Uniswap V3 fallback quote; change it with this map.
const STATIC_QUOTERS = {
    ethereum: "0xc80f61d1bdAbD8f5285117e1558fDDf8C64870FE",
    base: "0x28aF629a9F3ECE3c8D9F0b7cCf6349708CeC8cFb",
    polygon: "0x7637Aaeb5BD58269B782726680d83f72C651aE74",
};

async function main() {
    const network = hre.network.name;
    // Strip tenderly_ to match the executor_deployments.json keys.
    const base = network.replace(/^tenderly_/, "");

    const deployments = executorDeployments[base];
    if (!deployments) {
        throw new Error(
            `No executor deployments configured for network '${base}' in ` +
            "executor_deployments.json"
        );
    }
    const poolManager = deployments.uniswap_v4?.args?.[0] ?? ZERO_ADDRESS;
    const fluidLiquidity = deployments.fluid_v1?.args?.[0] ?? ZERO_ADDRESS;
    const staticQuoter = STATIC_QUOTERS[base] ?? ZERO_ADDRESS;

    const kind = process.env.FALLBACK_ROUTER ?? "propamm";
    const contractName = ROUTERS[kind];
    if (!contractName) {
        throw new Error(
            `Unknown FALLBACK_ROUTER '${kind}': use one of ` +
            Object.keys(ROUTERS).join(", ")
        );
    }
    const args = [poolManager, fluidLiquidity, staticQuoter];
    if (kind === "bebop") {
        const bebopArgs = deployments["rfq:bebop"]?.args;
        if (!bebopArgs) {
            throw new Error(
                `No rfq:bebop entry for network '${base}' in ` +
                "executor_deployments.json: the Bebop settlement and router are needed"
            );
        }
        args.push(...bebopArgs);
    }
    if (kind === "hashflow") {
        const hashflowRouter = deployments["rfq:hashflow"]?.args?.[0];
        if (!hashflowRouter) {
            throw new Error(
                `No rfq:hashflow entry for network '${base}' in ` +
                "executor_deployments.json: the Hashflow router is needed"
            );
        }
        args.push(hashflowRouter);
    }
    if (kind === "native") {
        const nativeRouter = deployments["rfq:native"]?.args?.[0];
        if (!nativeRouter) {
            throw new Error(
                `No rfq:native entry for network '${base}' in ` +
                "executor_deployments.json: the Native router is needed"
            );
        }
        args.push(nativeRouter);
    }
    if (kind === "liquorice") {
        const liquoriceArgs = deployments["rfq:liquorice"]?.args;
        if (!liquoriceArgs) {
            throw new Error(
                `No rfq:liquorice entry for network '${base}' in ` +
                "executor_deployments.json: the Liquorice settlement and balance " +
                "manager are needed"
            );
        }
        args.push(...liquoriceArgs);
    }
    if (kind === "baibai") {
        const entrypoint = deployments["pamm:baibai"]?.args?.[0];
        if (!entrypoint) {
            throw new Error(
                `No pamm:baibai entry for network '${base}' in ` +
                "executor_deployments.json: the BaiBai entrypoint is needed"
            );
        }
        args.push(entrypoint);
    }
    if (kind === "hanji") {
        if (!deployments["pamm:hanji"]) {
            throw new Error(
                `No pamm:hanji entry for network '${base}' in ` +
                "executor_deployments.json: Hanji is not integrated there"
            );
        }
        const weth = deployments["native_wrapper"]?.args?.[0];
        if (!weth) {
            throw new Error(
                `No native_wrapper entry for network '${base}' in ` +
                "executor_deployments.json: the wrapped native token is needed"
            );
        }
        args.push(weth);
    }
    if (kind === "elfomofi") {
        const elfomofiRouter = deployments["pamm:elfomofi"]?.args?.[0];
        if (!elfomofiRouter) {
            throw new Error(
                `No pamm:elfomofi entry for network '${base}' in ` +
                "executor_deployments.json: ElFomoFi's router is needed"
            );
        }
        args.push(elfomofiRouter);
    }

    console.log(`Deploying ${contractName} to ${network} with:`);
    console.log(
        `- poolManager: ${describe(poolManager, "Uniswap V4 disabled")}`
    );
    console.log(
        `- fluidLiquidity: ${describe(fluidLiquidity, "Fluid V1 disabled")}`
    );
    console.log(
        `- uniswapV3StaticQuoter: ${describe(
            staticQuoter,
            "Uniswap V3 quoted by simulation"
        )}`
    );

    if (kind === "bebop") {
        console.log(`- bebopSettlement: ${args[3]}`);
        console.log(`- bebopRouter: ${args[4]}`);
    }
    if (kind === "hashflow") {
        console.log(`- hashflowRouter: ${args[3]}`);
    }
    if (kind === "native") {
        console.log(`- nativeRouterV6: ${args[3]}`);
    }
    if (kind === "liquorice") {
        console.log(`- liquoriceSettlement: ${args[3]}`);
        console.log(`- liquoriceBalanceManager: ${args[4]}`);
    }
    if (kind === "baibai") {
        console.log(`- baibaiEntrypoint: ${args[3]}`);
    }
    if (kind === "hanji") {
        console.log(`- weth: ${args[3]}`);
    }
    if (kind === "elfomofi") {
        console.log(`- elfomofiRouter: ${args[3]}`);
    }

    await deployCreate2({
        contractName,
        contractFqn: `src/fallback/${contractName}.sol:${contractName}`,
        args,
        network,
    });
}

function describe(address, whenZero) {
    return address === ZERO_ADDRESS
        ? `${address} (${whenZero}: not configured for this network)`
        : address;
}

main()
    .then(() => process.exit(0))
    .catch((error) => {
        console.error("Deployment failed:", error);
        process.exit(1);
    });
