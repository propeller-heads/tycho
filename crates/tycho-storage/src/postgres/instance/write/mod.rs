//! Write methods of [`PostgresGatewayNew`](super::gateway::PostgresGatewayNew), one file per
//! domain.
//!
//! Each method writes rows of one instance, or of the shared `public` tables that instances refer
//! to. The block and order of each change come from the batch, see [`super::origins`].

mod account_balance;
mod balance;
pub mod block;
mod component;
mod contract;
mod contract_code;
mod contract_storage;
mod entry_point;
mod extraction_state;
mod pause;
mod state;
mod token;
mod versioning;
