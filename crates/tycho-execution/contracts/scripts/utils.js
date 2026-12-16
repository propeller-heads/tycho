const {ethers} = require("hardhat");
const hre = require("hardhat");
const Safe = require('@safe-global/protocol-kit').default;
const {EthersAdapter} = require('@safe-global/protocol-kit');
const {default: SafeApiKit} = require("@safe-global/api-kit");
const fs = require("fs");
const path = require("path");
const roles = require("./roles.json");

// Chains whose Blockscout takes verification only through its
// Etherscan-compatible API. hardhat-verify cannot reach it: one `apiKey` sends
// every chain to the Etherscan v2 API.
const ETHERSCAN_API_NETWORKS = {
    elysium: {
        chainId: 99901,
        apiUrl: "https://elysium.kinetiq.xyz/api/verify",
        browserUrl: "https://elysium.kinetiq.xyz/",
    },
};

// Cloudflare answers 403 to requests carrying a curl or node User-Agent.
const USER_AGENT =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 " +
    "(KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

function artifactPath(contractsDir, contractFqn, extension) {
    const [sourceName, contractName] = contractFqn.split(":");
    return path.join(
        contractsDir,
        "artifacts",
        sourceName,
        `${contractName}${extension}`
    );
}

/** ABI-encode constructor arguments using the artifact's own input types. */
function encodeConstructorArgs(contractsDir, contractFqn, constructorArgs) {
    const artifact = JSON.parse(
        fs.readFileSync(artifactPath(contractsDir, contractFqn, ".json"), "utf8")
    );
    const constructor = artifact.abi.find(
        (entry) => entry.type === "constructor"
    );
    // Pass the full input fragments: a bare type string drops a struct's
    // components.
    return ethers.utils.defaultAbiCoder
        .encode(constructor?.inputs || [], constructorArgs)
        .replace(/^0x/, "");
}

/**
 * Load the exact standard JSON input that produced the deployed artifact.
 *
 * The contract's .dbg.json names its build-info file, so this always matches
 * the compile the deployment bytecode came from. Do not search build-info by
 * contract name: `IFeeCalculator.sol` and `FeeCalculator.sol` both match a
 * suffix test, and stale build-info files from earlier compiles linger.
 */
function getHardhatStandardJsonInput(contractsDir, contractFqn) {
    const dbgPath = artifactPath(contractsDir, contractFqn, ".dbg.json");
    if (!fs.existsSync(dbgPath)) {
        throw new Error(
            `No Hardhat artifact at ${dbgPath}. ` +
            "Run `npx hardhat compile` first."
        );
    }

    const {buildInfo} = JSON.parse(fs.readFileSync(dbgPath, "utf8"));
    const buildInfoPath = path.resolve(path.dirname(dbgPath), buildInfo);
    const info = JSON.parse(fs.readFileSync(buildInfoPath, "utf8"));

    return {input: info.input, solcLongVersion: info.solcLongVersion};
}

/**
 * Verify through an Etherscan-compatible `verifysourcecode` API with the
 * artifact's own build-info, then wait for the final status.
 */
async function verifyOnEtherscanApi({network, address, contractFqn, constructorArgs}) {
    const config = ETHERSCAN_API_NETWORKS[network];
    if (!config) {
        throw new Error(`No Etherscan-compatible API config for network "${network}"`);
    }

    console.log(`Verifying on ${config.apiUrl} (chain ${config.chainId})...`);
    const contractsDir = path.resolve(__dirname, "..");
    const {input, solcLongVersion} = getHardhatStandardJsonInput(
        contractsDir,
        contractFqn
    );
    const body = new URLSearchParams({
        module: "contract",
        action: "verifysourcecode",
        codeformat: "solidity-standard-json-input",
        contractaddress: address,
        contractname: contractFqn,
        compilerversion: `v${solcLongVersion}`,
        sourceCode: JSON.stringify(input),
        // The misspelling is the Etherscan API's own parameter name.
        constructorArguements: encodeConstructorArgs(
            contractsDir,
            contractFqn,
            constructorArgs
        ),
    });
    const res = await fetch(config.apiUrl, {
        method: "POST",
        headers: {
            "user-agent": USER_AGENT,
            "content-type": "application/x-www-form-urlencoded",
        },
        body,
    });
    const submitted = await res.json();
    if (submitted.status !== "1") {
        if (/already verified/i.test(submitted.result)) {
            console.log(`Already verified: ${config.browserUrl}address/${address}?tab=contract`);
            return;
        }
        throw new Error(`Verification rejected: ${submitted.result}`);
    }

    const statusUrl =
        `${config.apiUrl}?module=contract&action=checkverifystatus` +
        `&guid=${submitted.result}`;
    for (let attempt = 0; attempt < 60; attempt++) {
        await new Promise(resolve => setTimeout(resolve, 5000));
        const status = await (
            await fetch(statusUrl, {headers: {"user-agent": USER_AGENT}})
        ).json();
        if (/pending|in queue/i.test(status.result)) {
            continue;
        }
        if (status.status !== "1") {
            throw new Error(`Verification failed: ${status.result}`);
        }
        console.log(`${status.result}: ${config.browserUrl}address/${address}?tab=contract`);
        return;
    }
    throw new Error(`Timed out waiting for verification of ${address}`);
}

/**
 * Verify on whichever explorer the network uses: an Etherscan-compatible API
 * for chains listed in ETHERSCAN_API_NETWORKS, hardhat-verify's Etherscan v2
 * flow everywhere else.
 *
 * @param {string} network Hardhat network name
 * @param {string} address Deployed contract address
 * @param {string} contractFqn Source path and contract name, `src/X.sol:X`.
 *     Used by the ETHERSCAN_API_NETWORKS path; hardhat-verify detects it from
 *     the bytecode.
 * @param {Array} constructorArgs Constructor arguments, in declaration order
 */
async function verifyOnExplorer({network, address, contractFqn, constructorArgs}) {
    if (ETHERSCAN_API_NETWORKS[network]) {
        await verifyOnEtherscanApi({
            network,
            address,
            contractFqn,
            constructorArgs,
        });
        return;
    }

    await hre.run("verify:verify", {
        address,
        constructorArguments: constructorArgs,
    });
}

const SOURCIFY_API = "https://sourcify.dev/server";

// Sourcify answers errors such as `already_verified` (409) with a JSON body,
// so the status alone does not decide. A body that is not JSON, such as a
// proxy's 429 or 502 page, is reported with its status.
async function fetchSourcifyJson(url, options) {
    const res = await fetch(url, options);
    const text = await res.text();
    try {
        return JSON.parse(text);
    } catch {
        throw new Error(
            `Sourcify answered ${url} with HTTP ${res.status}: ${text.slice(0, 200)}`
        );
    }
}

/**
 * Verify on Sourcify with the artifact's own build-info, then wait for the
 * result. Some integrators route only through contracts whose source Sourcify
 * holds, including the fallback routers an executor calls.
 *
 * The build-info is the compile that produced the deployed bytecode, so the
 * match is exact, metadata hash included. Without `creationTxHash` Sourcify
 * looks for the creation transaction itself and may match the runtime bytecode
 * only, which its UI flags as an unchecked constructor.
 *
 * @param {string} address Deployed contract address
 * @param {string} contractFqn Source path and contract name, `src/X.sol:X`
 * @param {string} [creationTxHash] The transaction that created the contract
 */
async function verifyOnSourcify({address, contractFqn, creationTxHash}) {
    const {chainId} = await ethers.provider.getNetwork();
    const repoUrl = `https://repo.sourcify.dev/${chainId}/${address}`;
    console.log(`Verifying on Sourcify (chain ${chainId})...`);

    const contractsDir = path.resolve(__dirname, "..");
    const {input, solcLongVersion} = getHardhatStandardJsonInput(
        contractsDir,
        contractFqn
    );
    const submitted = await fetchSourcifyJson(`${SOURCIFY_API}/v2/verify/${chainId}/${address}`, {
        method: "POST",
        headers: {"content-type": "application/json"},
        body: JSON.stringify({
            stdJsonInput: input,
            compilerVersion: solcLongVersion,
            contractIdentifier: contractFqn,
            ...(creationTxHash && {creationTransactionHash: creationTxHash}),
        }),
    });
    if (!submitted.verificationId) {
        // An exact match answers the submission at once, without a job.
        if (submitted.customCode === "already_verified") {
            console.log(`Already verified: ${repoUrl}`);
            return;
        }
        throw new Error(
            `Sourcify rejected the submission: ${submitted.message}`
        );
    }

    const jobUrl = `${SOURCIFY_API}/v2/verify/${submitted.verificationId}`;
    for (let attempt = 0; attempt < 60; attempt++) {
        await new Promise(resolve => setTimeout(resolve, 5000));
        const job = await fetchSourcifyJson(jobUrl);
        if (!job.isJobCompleted) {
            continue;
        }
        if (job.error) {
            // A partial match is not upgraded when the new job matches no
            // better.
            if (job.error.customCode === "already_verified") {
                console.log(`Already verified: ${repoUrl}`);
                return;
            }
            throw new Error(`Sourcify verification failed: ${job.error.message}`);
        }
        const {creationMatch, runtimeMatch} = job.contract;
        console.log(
            `Sourcify creation ${creationMatch}, runtime ${runtimeMatch}: ${repoUrl}`
        );
        return;
    }
    throw new Error(`Timed out waiting for Sourcify job ${jobUrl}`);
}

const txServiceUrls = {
    ethereum: "https://safe-transaction-mainnet.safe.global",
    base: "https://safe-transaction-base.safe.global",
    unichain: "https://safe-transaction-unichain.safe.global",
};

const txServiceUrl = txServiceUrls[hre.network.name];

function resolveRolesNetwork(network) {
    // Strip tenderly_ prefix to match roles.json keys
    const base = network.replace(/^tenderly_/, "");
    if (!roles[base]) {
        throw new Error(
            `No roles defined for network "${base}" in roles.json`
        );
    }
    return roles[base];
}

async function proposeOrSendTransaction(safeAddress, txData, signer, methodName) {
    if (safeAddress) {
        return proposeTransaction(safeAddress, txData, signer, methodName);
    } else {
        console.log(`Executing the transaction directly`);
        const tx = await signer.sendTransaction(txData);
        await tx.wait();
        return tx.hash;
    }
}

async function proposeTransaction(safeAddress, txData, signer, methodName) {
    const signerAddress = await signer.getAddress();
    console.log(`Proposing transaction to Safe: ${safeAddress} with account: ${signerAddress}`);

    const ethAdapter = new EthersAdapter({
        ethers,
        signerOrProvider: signer,
    });

    const safeService = new SafeApiKit({txServiceUrl, ethAdapter});

    const safeSdk = await Safe.create({
        ethAdapter,
        safeAddress,
    });
    let next_nonce = await safeService.getNextNonce(safeAddress);
    const safeTransaction = await safeSdk.createTransaction({
        safeTransactionData: {
            ...txData,
            nonce: next_nonce
        }
    });
    const safeTxHash = await safeSdk.getTransactionHash(safeTransaction);
    const senderSignature = await safeSdk.signTransactionHash(safeTxHash);

    const proposeArgs = {
        safeAddress,
        safeTransactionData: safeTransaction.data,
        safeTxHash,
        senderAddress: signerAddress,
        senderSignature: senderSignature.data,
        origin: `Proposed from hardhat: ${methodName}`,
        nonce: next_nonce,
    };

    await safeService.proposeTransaction(proposeArgs);
    return safeTxHash;
}

// Deterministic Deployment Proxy
// More info: https://getfoundry.sh/guides/deterministic-deployments-using-create2/
const CREATE2_FACTORY = "0x4e59b44847b379578588920cA78FbF26c0B4956C";

/**
 * Deploys `contractName` through the CREATE2 factory, then verifies it on
 * Tenderly and on the network's block explorer.
 *
 * The address is derived from the bytecode and the constructor arguments, so an
 * existing contract there is this exact build. The deployment is then skipped,
 * which makes the script re-runnable when verification has to be retried.
 *
 * @param {?number} gasLimit Gas limit of the deployment; `null` estimates it.
 * @returns the contract's address.
 */
async function deployCreate2({
    contractName,
    contractFqn,
    args,
    network,
    gasLimit = 3_000_000,
}) {
    const [deployer] = await ethers.getSigners();
    console.log(`Deploying with account: ${deployer.address}`);
    console.log(
        `Account balance: ${ethers.utils.formatEther(await deployer.getBalance())} ETH`
    );
    console.log(`Using CREATE2 factory at: ${CREATE2_FACTORY}`);

    const factory = await ethers.getContractFactory(contractName);
    const bytecode = factory.getDeployTransaction(...args).data;
    const salt = ethers.utils.id(`${contractName}-${network}`);
    const address = ethers.utils.getCreate2Address(
        CREATE2_FACTORY,
        salt,
        ethers.utils.keccak256(bytecode)
    );
    console.log(`${contractName} will be deployed to: ${address}`);

    const deployed = (await ethers.provider.getCode(address)) !== "0x";
    let creationTxHash;
    if (deployed) {
        console.log(`${contractName} already deployed, skipping deployment`);
    } else {
        const tx = await deployer.sendTransaction({
            to: CREATE2_FACTORY,
            data: ethers.utils.concat([salt, bytecode]),
            gasLimit,
        });
        await tx.wait();
        creationTxHash = tx.hash;
        console.log(`${contractName} deployed to: ${address}`);
    }

    try {
        await hre.tenderly.verify({name: contractName, address});
        console.log("Contract verified successfully on Tenderly");
    } catch (error) {
        console.error("Error during contract verification:", error);
    }

    if (!deployed) {
        console.log("Waiting for 1 minute before verifying the contract...");
        await new Promise((resolve) => setTimeout(resolve, 60000));
    }

    try {
        await verifyOnExplorer({
            network,
            address,
            contractFqn,
            constructorArgs: args,
        });
        console.log(
            `${contractName} verified successfully on blockchain explorer!`
        );
    } catch (error) {
        console.error(`Error during blockchain explorer verification:`, error);
    }

    try {
        await verifyOnSourcify({address, contractFqn, creationTxHash});
    } catch (error) {
        console.error("Error during Sourcify verification:", error);
    }

    return address;
}

module.exports = {
    deployCreate2,
    proposeOrSendTransaction,
    resolveRolesNetwork,
    verifyOnExplorer,
    verifyOnSourcify,
}
