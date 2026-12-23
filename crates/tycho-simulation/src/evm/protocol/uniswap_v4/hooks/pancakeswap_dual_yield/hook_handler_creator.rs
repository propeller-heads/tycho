use super::{
    decode_paused, decode_tick_spacing, hook_handler::PancakeswapDualYieldHookHandler,
    initialized_ticks, PAUSED_ATTRIBUTE,
};
use crate::{
    evm::protocol::uniswap_v4::hooks::{
        hook_handler::HookHandler,
        hook_handler_creator::{HookCreationParams, HookHandlerCreator},
    },
    protocol::errors::InvalidSnapshotError,
};

pub struct PancakeswapDualYieldHookCreator;

impl HookHandlerCreator for PancakeswapDualYieldHookCreator {
    /// Builds a [`PancakeswapDualYieldHookHandler`] from the pool's tick spacing, its ticks (the
    /// bucket table's edges) and its `paused` attribute, absent while the pool is open.
    fn instantiate_hook_handler(
        &self,
        params: HookCreationParams<'_>,
    ) -> Result<Box<dyn HookHandler>, InvalidSnapshotError> {
        let tick_spacing = decode_tick_spacing(
            params
                .attributes
                .get("tick_spacing")
                .ok_or_else(|| InvalidSnapshotError::MissingAttribute("tick_spacing".into()))?,
        )?;
        let paused = params
            .attributes
            .get(PAUSED_ATTRIBUTE)
            .is_some_and(decode_paused);
        Ok(Box::new(PancakeswapDualYieldHookHandler::new(
            params.hook_address(),
            tick_spacing,
            initialized_ticks(params.attributes.iter()),
            paused,
        )))
    }
}
