require('dotenv').config();
const {ethers} = require("hardhat");
const hre = require("hardhat");
const {deployCreate2, resolveRolesNetwork} = require("./utils");
const executorAddresses = require("../../config/executor_addresses.json");
const deploymentRegistry = require("../../config/deployment_registry.json");

// The executors the router approves at deployment, without the timelock that
// applies to executors added later.
function resolveExecutors(network) {
    // Strip tenderly_ to match the executor_addresses.json keys.
    const base = network.replace(/^tenderly_/, "");
    const byProtocol = executorAddresses[base];
    if (!byProtocol) {
        throw new Error(
            `No executors defined for network "${base}" in ` +
            "config/executor_addresses.json"
        );
    }
    // Several protocols share one executor, and the router rejects duplicates.
    // Sorting keeps the initialize arguments, and so the proxy's CREATE2
    // address, stable for the same set of executors.
    const unique = new Set(
        Object.values(byProtocol).map((address) => ethers.utils.getAddress(address))
    );
    return [...unique].sort();
}

async function assertDeployed(addresses) {
    const missing = [];
    for (const address of addresses) {
        if ((await ethers.provider.getCode(address)) === "0x") {
            missing.push(address);
        }
    }
    if (missing.length > 0) {
        throw new Error(
            `Executors without code on this network: ${missing.join(", ")}. ` +
            "Deploy them with deploy-executors.js first, or fix " +
            "config/executor_addresses.json."
        );
    }
}

async function main() {
    const network = hre.network.name;
    // Permit2 is deployed at the same address on all EVM chains
    const permit2 = "0x000000000022D473030F116dDEE9F6B43aC78BA3";
    // FEE_CALCULATOR overrides the chain's active FeeCalculator in
    // config/deployment_registry.json.
    const registryChain = deploymentRegistry.chains[network.replace(/^tenderly_/, "")];
    const feeCalculator =
        process.env.FEE_CALCULATOR || registryChain?.fee_calculator?.address;
    if (!feeCalculator) {
        throw new Error(
            `No FeeCalculator for network "${network}": set FEE_CALCULATOR or add it to deployment_registry.json`
        );
    }

    const networkRoles = resolveRolesNetwork(network);
    const unpauser = networkRoles.UNPAUSER_ROLE[0];
    const pausers = networkRoles.PAUSER_ROLE;
    if (!pausers || pausers.length === 0) {
        throw new Error(`No PAUSER_ROLE wallets for network "${network}" in roles.json`);
    }
    const executorSetter = networkRoles.EXECUTOR_SETTER_ROLE[0];
    const routerFeeSetter = networkRoles.ROUTER_FEE_SETTER[0];
    const executors = resolveExecutors(network);
    await assertDeployed(executors);

    console.log(`Deploying TychoRouterV3 behind a proxy to ${network} with:`);
    console.log(`- permit2: ${permit2}`);
    console.log(`- feeCalculator: ${feeCalculator}`);
    console.log(`- executors (${executors.length}):`);
    executors.forEach((executor) => console.log(`    ${executor}`));
    console.log(`- pausers, also the upgrade cancellers (${pausers.length}):`);
    pausers.forEach((pauser) => console.log(`    ${pauser}`));
    console.log(`- unpauser, also the canceller admin: ${unpauser}`);
    console.log(`- executorSetter, also the upgrade proposer: ${executorSetter}`);
    console.log(`- routerFeeSetter: ${routerFeeSetter}`);

    // The timelock owns the proxy's ProxyAdmin. Its constructor gives the
    // executor setter PROPOSER_ROLE, EXECUTOR_ROLE and CANCELLER_ROLE, the
    // pausers CANCELLER_ROLE and the unpauser CANCELLER_ADMIN_ROLE.
    const timelock = await deployCreate2({
        contractName: "TychoUpgradeTimelock",
        contractFqn: "src/TychoUpgradeTimelock.sol:TychoUpgradeTimelock",
        args: [[executorSetter], pausers, unpauser],
        network,
    });

    // Permit2 is the implementation's only constructor argument, because it is
    // an immutable: every other value is proxy storage.
    const implementation = await deployCreate2({
        contractName: "TychoRouterV3",
        contractFqn: "src/TychoRouterV3.sol:TychoRouterV3",
        args: [permit2],
        network,
        // The router's code costs more gas than the default limit: estimate.
        gasLimit: null,
    });

    // The proxy is the router's address. Its constructor runs initialize, so
    // nobody can initialize the router first, and deploys the ProxyAdmin.
    const TychoRouterV3 = await ethers.getContractFactory("TychoRouterV3");
    const initializeCall = TychoRouterV3.interface.encodeFunctionData("initialize", [
        feeCalculator,
        executors,
        {pausers, unpauser, executorSetter, routerFeeSetter},
    ]);
    const router = await deployCreate2({
        contractName: "TychoRouterProxy",
        contractFqn: "src/TychoRouterProxy.sol:TychoRouterProxy",
        args: [implementation, timelock, initializeCall],
        network,
        // initialize writes one storage slot per executor: estimate.
        gasLimit: null,
    });

    // ERC-1967 admin slot: keccak256("eip1967.proxy.admin") - 1
    const adminSlot =
        "0xb53127684a568b3173ae13b9f8a6016e243e63b6e8ee1178d6a717850b5d6103";
    const proxyAdmin = ethers.utils.getAddress(
        ethers.utils.hexDataSlice(
            await ethers.provider.getStorageAt(router, adminSlot), 12
        )
    );

    console.log(`Router (proxy): ${router}`);
    console.log(`Router implementation: ${implementation}`);
    console.log(`Upgrade timelock: ${timelock}`);
    console.log(`ProxyAdmin: ${proxyAdmin}`);
}

main()
    .then(() => process.exit(0))
    .catch((error) => {
        console.error("Deployment failed:", error);
        process.exit(1);
    });
