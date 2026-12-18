//! Why an analysis gave no verdict.

use alloy::{primitives::Address, rpc::types::BlockNumberOrTag};
use thiserror::Error;

use crate::rpc::errors::RPCError;

/// An analysis that could not finish. It says nothing about the token.
#[derive(Debug, Error)]
pub enum AnalysisError {
    #[error("{operation}: {source}")]
    Rpc { operation: String, source: RPCError },
    /// `eth_simulateV1` could not run. `Step` tells what it was to simulate.
    #[error("{0}")]
    Simulation(#[source] RPCError),
    /// The node answered with something other than what was asked for.
    #[error("{0}")]
    UnexpectedResponse(String),
    #[error("token {token} has no code at block {block}")]
    TokenWithoutCode { token: Address, block: BlockNumberOrTag },
    #[error("bytecode analysis of {token:#x} panicked: {message}")]
    BytecodeAnalysisPanicked { token: Address, message: String },
    /// The pool that holds the token could not be looked up.
    #[error("{0}")]
    OwnerFinder(String),
    #[error("scenario base: no outcome")]
    MissingBaseScenario,
    /// A step of several calls failed.
    #[error("{step}: {source}")]
    Step { step: String, source: Box<AnalysisError> },
}

impl AnalysisError {
    pub fn rpc(operation: impl Into<String>, source: RPCError) -> Self {
        Self::Rpc { operation: operation.into(), source }
    }

    /// This error, as the reason `step` failed.
    pub fn in_step(self, step: impl Into<String>) -> Self {
        Self::Step { step: step.into(), source: Box::new(self) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_names_the_step_and_the_call_that_failed() {
        let error = AnalysisError::rpc("CallTracer", RPCError::UnknownError("gone".to_string()))
            .in_step("scenario base");
        assert_eq!(error.to_string(), "scenario base: CallTracer: Unknown error: gone");
    }
}
