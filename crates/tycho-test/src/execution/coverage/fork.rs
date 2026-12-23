//! A local anvil fork of a run's RPC, pinned at one block. A fork answers `debug_traceCall` under
//! a JavaScript tracer, which hosted nodes refuse, for the state of the block it is pinned at.

use std::{io::ErrorKind, net::TcpListener, process::Stdio, time::Duration};

use alloy::{
    primitives::U64,
    rpc::client::{ClientBuilder, RpcClient},
};
use miette::{miette, IntoDiagnostic, WrapErr};
use tokio::{
    process::{Child, Command},
    time::{sleep, Instant},
};

/// The anvil executable, found on the PATH.
pub(super) const ANVIL: &str = "anvil";

/// How long a fork may take to answer after it is started. Anvil reads the fork block from the
/// upstream node before it listens, which takes a second or two.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);

const STARTUP_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// A running anvil fork. Dropping it kills the anvil process.
pub(super) struct Fork {
    block: u64,
    url: String,
    anvil: Child,
}

impl Fork {
    /// Starts `anvil` as a fork of the node at `rpc_url` pinned at `block`, on a free local port,
    /// and returns once it answers.
    ///
    /// # Errors
    /// When `anvil` is not on the PATH, exits before it answers, does not answer in time, or
    /// answers for another block. No error names `rpc_url`.
    pub(super) async fn start(anvil: &str, rpc_url: &str, block: u64) -> miette::Result<Self> {
        let port = free_port()?;
        let child = Command::new(anvil)
            .args(["--fork-url", rpc_url])
            .args(["--fork-block-number", &block.to_string()])
            .args(["--port", &port.to_string()])
            // Anvil is killed, which leaves it no time to write its on-disk cache of the fork's
            // state whole, so it runs without one.
            .arg("--no-storage-caching")
            .stdin(Stdio::null())
            // Anvil prints the fork's URL, which may hold a key.
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| start_error(anvil, &e))?;
        let url = format!("http://127.0.0.1:{port}");
        let mut fork = Self { block, url, anvil: child };
        fork.wait_until_it_answers().await?;
        Ok(fork)
    }

    /// The block the fork is pinned at.
    pub(super) fn block(&self) -> u64 {
        self.block
    }

    /// The fork's JSON-RPC endpoint.
    pub(super) fn url(&self) -> &str {
        &self.url
    }

    /// Kills the anvil process and waits until it is gone.
    pub(super) async fn stop(mut self) {
        // Killing fails only for a process that has exited already.
        let _exited_already = self.anvil.kill().await;
    }

    async fn wait_until_it_answers(&mut self) -> miette::Result<()> {
        let block = self.block;
        let by_hand = format!(
            "Start `anvil --fork-url <the run's RPC URL> --fork-block-number {block}` by hand to \
             see why."
        );
        let client: RpcClient = ClientBuilder::default().http(
            self.url
                .parse()
                .into_diagnostic()
                .wrap_err("The fork's URL does not parse")?,
        );
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        loop {
            if let Some(status) = self
                .anvil
                .try_wait()
                .into_diagnostic()
                .wrap_err("Failed to read the state of the anvil process")?
            {
                return Err(miette!(
                    "The anvil fork at block {block} for the coverage traces stopped before it \
                     answered ({status}). {by_hand}"
                ));
            }
            // A refused connection means anvil is still reading the fork block.
            if let Ok(head) = client
                .request_noparams::<U64>("eth_blockNumber")
                .await
            {
                return if head.to::<u64>() == block {
                    Ok(())
                } else {
                    Err(miette!(
                        "The anvil fork for the coverage traces is at block {head}, not at block \
                         {block}. {by_hand}"
                    ))
                };
            }
            if Instant::now() >= deadline {
                return Err(miette!(
                    "The anvil fork at block {block} for the coverage traces did not answer \
                     within {} s. {by_hand}",
                    STARTUP_TIMEOUT.as_secs()
                ));
            }
            sleep(STARTUP_POLL_INTERVAL).await;
        }
    }
}

/// Checks that `anvil` can be started, by asking it for its version.
///
/// # Errors
/// When `anvil` is not on the PATH or does not print its version.
pub(super) async fn require(anvil: &str) -> miette::Result<()> {
    let status = Command::new(anvil)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map_err(|e| start_error(anvil, &e))?;
    if status.success() {
        Ok(())
    } else {
        Err(miette!(
            "Recording coverage traces on a local anvil fork, and `{anvil} --version` failed \
             ({status})"
        ))
    }
}

/// Why `anvil` could not be started, from the error of spawning it.
fn start_error(anvil: &str, error: &std::io::Error) -> miette::Report {
    if error.kind() == ErrorKind::NotFound {
        miette!(
            "Recording coverage traces on a local anvil fork, and `{anvil}` is not on the PATH. \
             Install foundry (`mise install`)."
        )
    } else {
        miette!("Failed to start `{anvil}` for the coverage traces: {error}")
    }
}

/// A local port nothing listens on, as the operating system picks one.
fn free_port() -> miette::Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .into_diagnostic()
        .wrap_err("Failed to find a free local port for the anvil fork")?;
    Ok(listener
        .local_addr()
        .into_diagnostic()
        .wrap_err("Failed to read the local port for the anvil fork")?
        .port())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_missing_anvil_fails_naming_what_to_install() {
        let required = require("anvil-that-is-not-installed")
            .await
            .expect_err("the executable does not exist");
        let started = Fork::start("anvil-that-is-not-installed", "http://localhost:1", 7)
            .await
            .err()
            .expect("the executable does not exist");

        for error in [required, started] {
            assert_eq!(
                error.to_string(),
                "Recording coverage traces on a local anvil fork, and \
                 `anvil-that-is-not-installed` is not on the PATH. Install foundry (`mise \
                 install`)."
            );
        }
    }

    /// `false` stands in for an anvil that is installed and broken: it exits with status 1.
    #[tokio::test]
    async fn an_anvil_that_does_not_print_its_version_fails() {
        let error = require("false")
            .await
            .expect_err("the process fails");

        assert_eq!(
            error.to_string(),
            "Recording coverage traces on a local anvil fork, and `false --version` failed (exit \
             status: 1)"
        );
    }

    /// `false` stands in for an anvil that cannot fork: it exits with status 1 at once.
    #[tokio::test]
    async fn an_anvil_that_exits_fails_without_naming_the_rpc_url() {
        let error = Fork::start("false", "http://secret.example", 7)
            .await
            .err()
            .expect("the process exits");

        assert_eq!(
            error.to_string(),
            "The anvil fork at block 7 for the coverage traces stopped before it answered (exit \
             status: 1). Start `anvil --fork-url <the run's RPC URL> --fork-block-number 7` by \
             hand to see why."
        );
    }
}
