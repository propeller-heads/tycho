use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

use alloy::primitives::Address;
use itertools::Itertools;
use miette::{IntoDiagnostic, WrapErr};
use tempfile::NamedTempFile;
use tracing::{debug, info, warn};
use tycho_simulation::tycho_common::models::Chain;
pub struct TychoRunner {
    chain: Chain,
    db_url: String,
    server_port: u16,
    initialized_accounts: Vec<String>,
    dci_blacklist_addresses: Vec<Address>,
}

pub struct TychoRpcServer {
    sender: Sender<bool>,
    thread_handle: thread::JoinHandle<()>,
}

impl TychoRunner {
    pub fn new(
        chain: Chain,
        db_url: String,
        server_port: u16,
        initialized_accounts: Vec<String>,
        dci_blacklist_addresses: Vec<Address>,
    ) -> Self {
        Self { chain, db_url, server_port, initialized_accounts, dci_blacklist_addresses }
    }

    /// A `tycho-indexer` command with the environment every run shares.
    fn indexer_command(&self) -> Command {
        let mut cmd = Command::new("tycho-indexer");
        cmd.env(
            "RUST_LOG",
            std::env::var("RUST_LOG").unwrap_or_else(|_| "tycho_indexer=info".to_string()),
        )
        .env("AUTH_API_KEY", "dummy");
        // Set or cleared on every run, so an inherited value never changes what is indexed.
        if self.dci_blacklist_addresses.is_empty() {
            cmd.env_remove("DCI_BLACKLIST_ADDRESSES");
        } else {
            cmd.env(
                "DCI_BLACKLIST_ADDRESSES",
                self.dci_blacklist_addresses
                    .iter()
                    .join(","),
            );
        }
        cmd
    }

    pub fn run_tycho(
        &self,
        spkg_path: &str,
        start_block: u64,
        end_block: u64,
        protocol_type_names: &[String],
        protocol_system: &str,
        module_name: Option<&str>,
    ) -> miette::Result<()> {
        info!("Running Tycho indexer from block {start_block} to {end_block}...");

        let mut cmd = self.indexer_command();

        let all_accounts = self.initialized_accounts.clone();

        cmd.args([
            "--database-url",
            self.db_url.as_str(),
            "--server-port",
            &self.server_port.to_string(),
            "--endpoint",
            get_default_endpoint(&self.chain)
                .ok_or_else(|| miette::miette!("Unknown endpoint for chain {}", self.chain))?
                .as_str(),
            "run",
            "--chain",
            self.chain.to_string().as_str(),
            "--spkg",
            spkg_path,
            "--module",
            module_name.unwrap_or("map_protocol_changes"),
            "--protocol-type-names",
            &protocol_type_names.join(","),
            "--protocol-system",
            protocol_system,
            "--start-block",
            &start_block.to_string(),
            "--stop-block",
            // The substreams stop block is exclusive and the indexer leaves the newest streamed
            // block uncommitted, so `+3` commits through `end_block`. It commits `end_block + 1`
            // only when the stream ends slowly: that last commit runs in a task the process does
            // not wait for on exit. The test runner reads the snapshot at the last committed
            // block.
            &(end_block + 3).to_string(),
            "--dci-plugin",
            "rpc",
        ]);

        if !all_accounts.is_empty() {
            cmd.args([
                "--initialized-accounts",
                &all_accounts.join(","),
                "--initialization-block",
                &start_block.to_string(),
            ]);
        }

        cmd.stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut process = cmd
            .spawn()
            .into_diagnostic()
            .wrap_err("Error running Tycho indexer")?;

        Self::handle_process_output(&mut process);

        let status = process
            .wait()
            .into_diagnostic()
            .wrap_err("Failed to wait on Tycho indexer process")?;

        // Note: tycho-indexer may exit with non-zero status when stream ends normally
        // This is expected behavior and should not be treated as an error
        if !status.success() {
            debug!("Tycho indexer process exited with status: {status}");
        }

        Ok(())
    }

    pub fn start_rpc_server(&self) -> TychoRpcServer {
        let (tx, rx): (Sender<bool>, Receiver<bool>) = mpsc::channel();
        let db_url = self.db_url.clone();
        let server_port = self.server_port.to_string();
        let chain = self.chain.to_string();
        let mut command = self.indexer_command();

        // Start the RPC server in a separate thread
        let thread_handle = thread::spawn(move || {
            let mut cmd = command
                .args([
                    "--database-url",
                    db_url.as_str(),
                    "--server-port",
                    server_port.as_str(),
                    "rpc",
                    "--chain",
                    chain.as_str(),
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("Failed to start RPC server");

            Self::handle_process_output(&mut cmd);

            match rx.recv() {
                Ok(_) => {
                    debug!("Received termination message, stopping RPC server...");
                    cmd.kill()
                        .expect("Failed to kill RPC server");
                    if let Err(e) = cmd.wait() {
                        warn!("Failed to wait for RPC server exit: {e}");
                    }
                }
                Err(_) => {
                    // Channel closed, terminate anyway
                    if let Err(e) = cmd.kill() {
                        warn!("Failed to kill RPC server: {e}");
                    }
                    if let Err(e) = cmd.wait() {
                        warn!("Failed to wait for RPC server exit: {e}");
                    }
                }
            }
        });

        // Give the RPC server time to start
        thread::sleep(Duration::from_secs(3));

        TychoRpcServer { sender: tx, thread_handle }
    }

    pub fn stop_rpc_server(server: TychoRpcServer) -> miette::Result<()> {
        server
            .sender
            .send(true)
            .into_diagnostic()
            .wrap_err("Failed to send termination message")?;

        // Wait for the RPC thread to finish
        if server.thread_handle.join().is_err() {
            eprintln!("Failed to join RPC thread");
        }

        Ok(())
    }

    pub fn run_tycho_index(
        &self,
        spkg_path: &str,
        start_block: u64,
        protocol_type_names: &[String],
        protocol_system: &str,
        module_name: Option<&str>,
    ) -> miette::Result<()> {
        info!("Running Tycho indexer with Index command (continuous syncing + RPC server) from block {start_block}...");

        // Create temporary extractors.yaml file
        let extractors_config = self.create_extractors_config(
            spkg_path,
            start_block,
            protocol_type_names,
            protocol_system,
            module_name,
        );

        let mut temp_file = NamedTempFile::new()
            .into_diagnostic()
            .wrap_err("Failed to create temporary extractors config file")?;

        temp_file
            .write_all(extractors_config.as_bytes())
            .into_diagnostic()
            .wrap_err("Failed to write extractors config")?;

        let temp_path = temp_file
            .path()
            .to_str()
            .ok_or_else(|| miette::miette!("Invalid temp file path"))?;

        let mut cmd = self.indexer_command();

        cmd.args([
            "--database-url",
            self.db_url.as_str(),
            "--server-port",
            &self.server_port.to_string(),
            "--endpoint",
            get_default_endpoint(&self.chain)
                .ok_or_else(|| miette::miette!("Unknown endpoint for chain {}", self.chain))?
                .as_str(),
            "index",
            "--extractors-config",
            temp_path,
            "--chains",
            &self.chain.to_string(),
            "--retention-horizon",
            "2099-01-01T00:00:00",
        ]);

        cmd.stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut process = cmd
            .spawn()
            .into_diagnostic()
            .wrap_err("Error running Tycho indexer with Index command")?;

        Self::handle_process_output(&mut process);

        // Keep the temp file alive until process finishes
        let _temp_file_guard = temp_file;

        let status = process
            .wait()
            .into_diagnostic()
            .wrap_err("Failed to wait on Tycho indexer process")?;

        if !status.success() {
            debug!("Tycho indexer Index process exited with status: {status}");
        }

        Ok(())
    }

    fn create_extractors_config(
        &self,
        spkg_path: &str,
        start_block: u64,
        protocol_type_names: &[String],
        protocol_system: &str,
        module_name: Option<&str>,
    ) -> String {
        let protocol_types = protocol_type_names
            .iter()
            .map(|name| format!("    - name: \"{}\"\n      financial_type: Swap", name))
            .collect::<Vec<_>>()
            .join("\n");

        let initialized_accounts_section = if self.initialized_accounts.is_empty() {
            String::new()
        } else {
            format!(
                "    initialized_accounts:\n{}\n    initialized_accounts_block: {}",
                self.initialized_accounts
                    .iter()
                    .map(|acc| format!("      - \"{}\"", acc))
                    .collect::<Vec<_>>()
                    .join("\n"),
                start_block
            )
        };

        let config = format!(
            "extractors:\n  {}:\n    name: \"{}\"\n    chain: {}\n    implementation_type: Vm\n    sync_batch_size: 1\n    start_block: {}\n    stop_block: null\n    protocol_types:\n{}\n    spkg: \"{}\"\n    module_name: \"{}\"\n{}\n    dci_plugin:\n      type: rpc\n",
            protocol_system,
            protocol_system,
            self.chain.to_string().to_lowercase(),
            start_block,
            protocol_types,
            spkg_path,
            module_name.unwrap_or("map_protocol_changes"),
            initialized_accounts_section
        );

        config
    }

    // Helper method to handle process output in separate threads
    fn handle_process_output(child: &mut Child) {
        if let Some(stdout) = child.stdout.take() {
            thread::spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines().map_while(Result::ok) {
                    println!("{line}");
                }
            });
        }

        if let Some(stderr) = child.stderr.take() {
            thread::spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines().map_while(Result::ok) {
                    eprintln!("{line}");
                }
            });
        }
    }
}

pub fn get_default_endpoint(chain: &Chain) -> Option<String> {
    match chain {
        Chain::Ethereum => Some("https://mainnet.eth.streamingfast.io:443".to_string()),
        Chain::Base => Some("https://base-mainnet.streamingfast.io:443".to_string()),
        Chain::Unichain => Some("https://mainnet.unichain.streamingfast.io:443".to_string()),
        Chain::Polygon => Some("https://polygon.streamingfast.io:443".to_string()),
        Chain::Robinhood => Some("https://mainnet.robinhood.streamingfast.io:443".to_string()),
        Chain::Arc => Some("https://mainnet.arc.streamingfast.io:443".to_string()),
        Chain::Bsc => Some("https://bnb.streamingfast.io:443".to_string()),
        Chain::Elysium => Some("https://mainnet.elysium.streamingfast.io:443".to_string()),
        Chain::Arbitrum => Some("https://arb-one.streamingfast.io:443".to_string()),
        Chain::Starknet | Chain::ZkSync | Chain::Plasma | Chain::Custom(_) | _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use alloy::primitives::address;

    use super::*;

    /// What the indexer command does with `DCI_BLACKLIST_ADDRESSES`: one entry per setting, the
    /// value it sets or `None` where it removes the variable.
    fn blacklist_env(addresses: Vec<Address>) -> Vec<Option<String>> {
        let runner = TychoRunner::new(Chain::Ethereum, String::new(), 0, Vec::new(), addresses);
        let command = runner.indexer_command();
        command
            .get_envs()
            .filter(|(key, _)| *key == OsStr::new("DCI_BLACKLIST_ADDRESSES"))
            .map(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
            .collect()
    }

    #[test]
    fn indexer_command_sets_the_dci_blacklist_to_exactly_the_list() {
        let addresses = vec![
            address!("0x35d1b3f3d7966a1dfe207aa4514c12a259a0492b"),
            address!("0x19c0976f590d67707e62397c87829d896dc0f1f1"),
        ];

        assert_eq!(
            blacklist_env(addresses),
            [Some(
                "0x35D1b3F3D7966A1DFe207aa4514C12a259A0492B,\
                 0x19c0976f590D67707E62397C87829d896Dc0f1F1"
                    .to_string()
            )]
        );
    }

    #[test]
    fn indexer_command_clears_the_dci_blacklist_when_the_list_is_empty() {
        assert_eq!(blacklist_env(Vec::new()), [None]);
    }
}
