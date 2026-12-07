require('dotenv').config();
const {ethers} = require("hardhat");
const hre = require("hardhat");
const {resolveRolesNetwork, verifyOnExplorer} = require("./utils");
const executorAddresses = require("../../config/executor_addresses.json");
const deploymentRegistry = require("../../config/deployment_registry.json");

// Deterministic Deployment Proxy
// More info: https://getfoundry.sh/guides/deterministic-deployments-using-create2/
const CREATE2_FACTORY = "0x4e59b44847b379578588920cA78FbF26c0B4956C";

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

// Deploys `name` with `args` through the CREATE2 factory. The address follows
// from the bytecode and the arguments, so an existing contract there is this
// exact build. Skipping the deployment makes the script re-runnable, which
// matters when verification has to be retried.
async function deployWithCreate2(deployer, name, args, salt) {
    const factory = await ethers.getContractFactory(name);
    const bytecode = factory.getDeployTransaction(...args).data;
    const address = ethers.utils.getCreate2Address(
        CREATE2_FACTORY, salt, ethers.utils.keccak256(bytecode)
    );
    console.log(`${name} will be deployed to: ${address}`);

    const alreadyDeployed = (await ethers.provider.getCode(address)) !== "0x";
    if (alreadyDeployed) {
        console.log(`${name} already deployed, skipping deployment`);
    } else {
        const tx = await deployer.sendTransaction({
            to: CREATE2_FACTORY,
            data: ethers.utils.concat([salt, bytecode]),
        });
        await tx.wait();
        console.log(`${name} deployed to: ${address}`);
    }
    return {name, address, args, alreadyDeployed};
}

async function verify(network, {name, address, args}) {
    try {
        await hre.tenderly.verify({name, address});
        console.log(`${name} verified on Tenderly`);
    } catch (error) {
        console.error(`Error during ${name} verification on Tenderly:`, error);
    }
    try {
        await verifyOnExplorer({
            network,
            address,
            contractFqn: `src/${name}.sol:${name}`,
            constructorArgs: args,
        });
        console.log(`${name} verified on the block explorer`);
    } catch (error) {
        console.error(`Error during ${name} verification on the block explorer:`, error);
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

    const [deployer] = await ethers.getSigners();
    console.log(`Deploying with account: ${deployer.address}`);
    console.log(`Account balance: ${ethers.utils.formatEther(await deployer.getBalance())} ETH`);

    // 1. The timelock that will own the proxy's ProxyAdmin. The executor setter
    // proposes and executes upgrades, the pausers cancel them, and the
    // unpauser grants and revokes cancellers.
    const timelock = await deployWithCreate2(
        deployer,
        "TychoUpgradeTimelock",
        [[executorSetter], pausers, unpauser],
        ethers.utils.id(`TychoUpgradeTimelock-${network}`)
    );

    // 2. The implementation. Permit2 is its only constructor argument, because
    // it is an immutable: every other value is proxy storage.
    const implementation = await deployWithCreate2(
        deployer,
        "TychoRouterV3",
        [permit2],
        ethers.utils.id(`TychoRouterV3-implementation-${network}`)
    );

    // 3. The proxy, at the router's address. Its constructor runs initialize,
    // so nobody can initialize the router first, and deploys a ProxyAdmin
    // owned by the timelock.
    const TychoRouterV3 = await ethers.getContractFactory("TychoRouterV3");
    const initializeCall = TychoRouterV3.interface.encodeFunctionData("initialize", [
        feeCalculator,
        executors,
        {pausers, unpauser, executorSetter, routerFeeSetter},
    ]);
    const router = await deployWithCreate2(
        deployer,
        "TychoRouterProxy",
        [implementation.address, timelock.address, initializeCall],
        ethers.utils.id(`TychoRouterV3-${network}`)
    );
    console.log(`Router address: ${router.address}`);

    const deployments = [timelock, implementation, router];
    if (deployments.some((deployment) => !deployment.alreadyDeployed)) {
        console.log("Waiting for 1 minute before verifying the contracts...");
        await new Promise(resolve => setTimeout(resolve, 60000));
    }
    for (const deployment of deployments) {
        await verify(network, deployment);
    }
}

main()
    .then(() => process.exit(0))
    .catch((error) => {
        console.error("Deployment failed:", error);
        process.exit(1);
    });
