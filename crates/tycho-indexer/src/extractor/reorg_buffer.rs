use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
};

use chrono::NaiveDateTime;
use deepsize::DeepSizeOf;
use tracing::{debug, error, instrument, trace, warn, Level};
use tycho_common::{
    models::{
        blockchain::{Block, BlockScoped},
        contract::AccountBalance,
        protocol::ComponentBalance,
        Address, AttrStoreKey, ComponentId, StoreVal,
    },
    storage::{BlockIdentifier, BlockOrTimestamp, StorageError},
    Bytes,
};

#[derive(Clone, Debug, Copy)]
pub enum BlockNumberOrTimestamp {
    Number(u64),
    Timestamp(NaiveDateTime),
}

impl BlockNumberOrTimestamp {
    pub(crate) fn greater_than(&self, other: &Block) -> bool {
        match self {
            BlockNumberOrTimestamp::Number(n) => n > &other.number,
            BlockNumberOrTimestamp::Timestamp(ts) => ts > &other.ts,
        }
    }

    pub(crate) fn less_than(&self, other: &Block) -> bool {
        match self {
            BlockNumberOrTimestamp::Number(n) => n < &other.number,
            BlockNumberOrTimestamp::Timestamp(ts) => ts < &other.ts,
        }
    }
}

impl TryFrom<BlockOrTimestamp> for BlockNumberOrTimestamp {
    type Error = StorageError;

    fn try_from(value: BlockOrTimestamp) -> Result<Self, Self::Error> {
        Ok(match value {
            BlockOrTimestamp::Block(bid) => match bid {
                BlockIdentifier::Number((_, no)) => {
                    BlockNumberOrTimestamp::Number(u64::try_from(no).map_err(|_overflow| {
                        StorageError::Unexpected(format!("Block number {no} is negative"))
                    })?)
                }
                BlockIdentifier::Hash(_) => {
                    return Err(StorageError::Unexpected("BlockHash unsupported!".to_string()))
                }
                BlockIdentifier::Latest(_) => {
                    return Err(StorageError::Unexpected("Latest marker unsupported!".to_string()))
                }
            },
            BlockOrTimestamp::Timestamp(ts) => BlockNumberOrTimestamp::Timestamp(ts),
        })
    }
}

// TODO: rename ReorgBuffer. `DeltaWindow` also keeps committed blocks here for serving, so this is
// a contiguous chain segment with revert purge, not a buffer of blocks awaiting persistence.

/// Buffer that holds blocks awaiting persistence to the database so extractors can batch commits
/// and efficiently handle chain reorganisations (reorg) without requiring database rollbacks.
///
/// Each new block received by an extractor is pushed here. Once enough finalized blocks accumulate
/// they are drained to the database.
///
/// In case of a chain reorg, we can just purge this buffer up to the common ancestor block.
///
/// Drained blocks can be retained in a second, non-revertable section until their database
/// write lands (see [`ReorgBuffer::drain_into_committing`]). State lookups read both sections,
/// so a lookup miss means the value can only be in the database.
#[derive(DeepSizeOf)]
pub(crate) struct ReorgBuffer<B>
where
    B: BlockScoped + DeepSizeOf,
{
    block_messages: VecDeque<B>,
    committing_blocks: VecDeque<Arc<B>>,
    strict: bool,
}

/// Result of a height-aware purge. Hash match is authoritative; height is a fallback.
#[derive(Debug)]
pub(crate) enum PurgeOutcome<B> {
    /// Target hash found; purged every block strictly after it.
    HashMatch(Vec<B>),
    /// Hash not found but a block at the target height was buffered — our copy of that
    /// height is stale or forked. Purged from that height inclusive.
    HeightMatch(Vec<B>),
    /// Hash not found and the target height is above the newest buffered block (or the
    /// buffer is empty). Nothing sealed is invalid; nothing purged.
    TargetAhead,
}

/// The commitment status of a block or block-scoped data with the DB.
#[derive(PartialEq, Clone, Debug, Copy)]
pub enum CommitStatus {
    /// Versions at this status should have been committed to the db.
    Committed,
    /// Versions with this status should be in the reorg buffer.
    Uncommitted,
    /// We have not seen this version yet.
    Unseen,
}

impl<B> ReorgBuffer<B>
where
    B: BlockScoped + std::fmt::Debug + DeepSizeOf,
{
    pub(crate) fn new() -> Self {
        Self { block_messages: VecDeque::new(), committing_blocks: VecDeque::new(), strict: false }
    }

    /// Inserts a new block into the buffer. Ensures the new block is the expected next block,
    /// otherwise panics.
    pub fn insert_block(&mut self, new: B) -> Result<(), StorageError> {
        // Make sure the new block matches the one we expect, panic if not.
        if let Some(last_message) = self.block_messages.back() {
            if last_message.block().hash != new.block().parent_hash {
                return Err(StorageError::Unexpected(format!(
                    "Unexpected block sequence. Expected parent hash {} received {}",
                    last_message.block().hash,
                    new.block().parent_hash
                )));
            };
        }

        self.block_messages.push_back(new);

        Ok(())
    }

    /// Drains blocks up to the specified block height (non-inclusive) from the buffer. Returns the
    /// drained blocks ordered by ascending number or an error if the target height is not found
    /// in the buffer and strict mode is enabled.
    pub fn drain_blocks_until(
        &mut self,
        drain_upto_block_height: u64,
    ) -> Result<Vec<B>, StorageError> {
        let target_index = self.find_index(|b| b.block().number == drain_upto_block_height);
        let first = self
            .get_block_range(None, None)?
            .next()
            .map(|e| e.block().number);

        if let Some(idx) = target_index {
            // Drain and return every block before the target index.
            let mut temp = self.block_messages.split_off(idx);
            std::mem::swap(&mut self.block_messages, &mut temp);
            trace!(?temp, "ReorgBuffer drained blocks");
            Ok(temp.into())
        } else if !self.strict && first.unwrap_or(0) < drain_upto_block_height {
            warn!(
                ?first,
                ?drain_upto_block_height,
                "First uncommitted block not found in ReorgBuffer"
            );
            Ok(Vec::new())
        } else {
            error!(
                ?first,
                ?drain_upto_block_height,
                "First uncommitted block not found in ReorgBuffer. Strict mode is {}",
                self.strict
            );
            Err(StorageError::NotFound("block".into(), drain_upto_block_height.to_string()))
        }
    }

    /// Drains blocks up to (excluding) `drain_upto_block_height` into the committing
    /// section, which keeps them reachable by the state lookups until their database
    /// write lands, and returns them for the commit task. A
    /// [`ReorgBuffer::release_committed`] call with a flushed height drops them.
    pub fn drain_into_committing(
        &mut self,
        drain_upto_block_height: u64,
    ) -> Result<Vec<Arc<B>>, StorageError> {
        let drained = self.drain_blocks_until(drain_upto_block_height)?;
        Ok(self.move_into_committing(drained))
    }

    /// Moves every buffered block into the committing section, like
    /// [`ReorgBuffer::drain_into_committing`], and returns them oldest first.
    pub fn drain_all_into_committing(&mut self) -> Vec<Arc<B>> {
        let drained = std::mem::take(&mut self.block_messages);
        self.move_into_committing(drained)
    }

    fn move_into_committing(&mut self, drained: impl IntoIterator<Item = B>) -> Vec<Arc<B>> {
        let drained: Vec<Arc<B>> = drained
            .into_iter()
            .map(Arc::new)
            .collect();
        self.committing_blocks
            .extend(drained.iter().cloned());
        drained
    }

    /// Drops every retained block at or below `flushed_block_height` and returns them, oldest
    /// first. Their writes reached the store, so the database covers them from here on.
    pub fn release_committed(&mut self, flushed_block_height: u64) -> Vec<Arc<B>> {
        let mut released = Vec::new();
        while let Some(block) = self
            .committing_blocks
            .pop_front_if(|b| b.block().number <= flushed_block_height)
        {
            released.push(block);
        }
        released
    }

    /// Returns the number of retained committing blocks.
    pub fn committing_len(&self) -> usize {
        self.committing_blocks.len()
    }

    /// Returns the chain time the retained committing blocks cover, as the newest one's
    /// timestamp minus the oldest one's.
    ///
    /// Returns `None` without retained committing blocks. Blocks outside the committing section
    /// do not count.
    pub fn committing_span(&self) -> Option<chrono::Duration> {
        let oldest = self.committing_blocks.front()?;
        let newest = self.committing_blocks.back()?;
        Some(
            newest
                .block()
                .ts
                .signed_duration_since(oldest.block().ts),
        )
    }

    /// Returns the retained committing blocks, oldest first.
    pub fn committing_blocks(&self) -> Vec<Arc<B>> {
        self.committing_blocks
            .iter()
            .cloned()
            .collect()
    }

    /// Iterates the buffered history newest to oldest: buffered blocks first, then
    /// retained committing blocks.
    fn history(&self) -> impl Iterator<Item = &B> + '_ {
        self.block_messages.iter().rev().chain(
            self.committing_blocks
                .iter()
                .rev()
                .map(|block| block.as_ref()),
        )
    }

    fn find_index<F: Fn(&B) -> bool>(&self, predicate: F) -> Option<usize> {
        for (index, block_message) in self.block_messages.iter().enumerate() {
            if predicate(block_message) {
                return Some(index);
            }
        }
        None
    }

    /// Purges all blocks following the specified block hash from the buffer. Returns the purged
    /// blocks ordered by ascending number or an error if the target hash is not found.
    pub fn purge(&mut self, target_hash: &Bytes) -> Result<Vec<B>, StorageError> {
        debug!("Purging reorg buffer... Target hash {}", target_hash.to_string());
        let mut target_index = None;

        for (index, block_message) in self
            .block_messages
            .iter()
            .rev()
            .enumerate()
        {
            if block_message.block().hash == *target_hash {
                target_index = Some(self.block_messages.len() - index);
                break;
            }
        }

        if let Some(idx) = target_index {
            let purged = self
                .block_messages
                .split_off(idx)
                .into();
            trace!(?purged, "ReorgBuffer purged blocks");
            Ok(purged)
        } else {
            Err(StorageError::NotFound("block".into(), target_hash.to_string()))
        }
    }

    /// Purges blocks invalidated by a revert targeting the given block.
    ///
    /// A hash match purges strictly after the matched block. When the hash is absent the
    /// target height decides: a buffered height purges from that height inclusive, a height
    /// above the buffer purges nothing. Errors when the target is below the oldest buffered
    /// block (a reorg past finality) or at the oldest buffered block — an inclusive purge
    /// there would empty the buffer, leaving no predecessor to anchor a revert message.
    pub fn purge_to(
        &mut self,
        target_hash: &Bytes,
        target_number: u64,
    ) -> Result<PurgeOutcome<B>, StorageError> {
        debug!(
            "Purging reorg buffer... Target hash {} height {}",
            target_hash.to_string(),
            target_number
        );

        if let Some(idx) = self.find_index(|b| &b.block().hash == target_hash) {
            let purged = self
                .block_messages
                .split_off(idx + 1)
                .into();
            trace!(?purged, "ReorgBuffer purged blocks");
            return Ok(PurgeOutcome::HashMatch(purged));
        }

        if self
            .block_messages
            .back()
            .is_none_or(|b| target_number > b.block().number)
        {
            return Ok(PurgeOutcome::TargetAhead);
        }

        let oldest = self
            .block_messages
            .front()
            .map(|b| b.block().number);

        // A height match needs an in-buffer predecessor (idx >= 1) to anchor the revert
        // message. Otherwise the target is at or below the oldest buffered block — a reorg
        // past the revertable window, which is fatal.
        let idx = self.find_index(|b| b.block().number == target_number);
        let Some(idx) = idx.filter(|&i| i > 0) else {
            error!(
                ?target_hash,
                target_number,
                ?oldest,
                "Revert target at or below the oldest buffered block; no predecessor to anchor the revert"
            );
            return Err(StorageError::NotFound("block".into(), target_hash.to_string()));
        };
        let purged = self
            .block_messages
            .split_off(idx)
            .into();
        trace!(?purged, "ReorgBuffer purged blocks from stale height");
        Ok(PurgeOutcome::HeightMatch(purged))
    }

    /// The oldest buffered message, or `None` if the buffer is empty.
    pub fn oldest(&self) -> Option<&B> {
        self.block_messages.front()
    }

    /// The newest buffered message, or `None` if the buffer is empty.
    pub fn newest(&self) -> Option<&B> {
        self.block_messages.back()
    }

    /// The buffered message for block `number`, or `None` if that block is not buffered.
    /// Buffered blocks are contiguous, so this is an index lookup.
    pub fn block_at(&self, number: u64) -> Option<&B> {
        let first = self.oldest()?.block().number;
        let index = usize::try_from(number.checked_sub(first)?).ok()?;
        let msg = self.block_messages.get(index)?;
        let found = msg.block().number;
        if found != number {
            error!(
                number,
                found,
                first,
                len = self.block_messages.len(),
                "ReorgBuffer is not contiguous: index lookup landed on a different block"
            );
            return None;
        }
        Some(msg)
    }

    /// Returns an `Option` containing the most recent block in the buffer or `None` if the buffer
    /// is empty
    pub fn get_most_recent_block(&self) -> Option<tycho_common::models::blockchain::Block> {
        if let Some(block_message) = self.block_messages.back() {
            return Some(block_message.block());
        }
        None
    }

    /// Returns the number of blocks in the buffer with a block number less than the specified
    /// target block number. Assumes blocks are stored in ascending order.
    pub fn count_blocks_before(&self, target_block: u64) -> usize {
        self.block_messages
            .iter()
            .take_while(|msg| msg.block().number < target_block)
            .count()
    }

    /// Retrieves a range of blocks from the buffer.
    ///
    /// The retrieved iterator will include both the start and end block of specified range. In case
    /// either start or end block are None, the iterator will start the range at the oldest / end
    /// the range at the latest block.
    /// If the end version is a timestamp, it will be compared to the timestamp of the last block in
    /// the buffer. If the timestamp is greater than the last block's timestamp, the range will be
    /// returned from the start of the buffer to the last block.
    #[instrument(skip(self), level = Level::DEBUG, fields(buffered_range))]
    pub fn get_block_range(
        &self,
        start_version: Option<BlockNumberOrTimestamp>,
        end_version: Option<BlockNumberOrTimestamp>,
    ) -> Result<impl Iterator<Item = &B>, StorageError> {
        let buffered_range = match (self.block_messages.front(), self.block_messages.back()) {
            (Some(front), Some(back)) => {
                format!("{}-{}", front.block().number, back.block().number)
            }
            _ => "None".to_string(),
        };
        tracing::Span::current().record("buffered_range", buffered_range.as_str());

        let start_index = if let Some(version) = start_version {
            self.find_index(|b| !version.greater_than(&b.block()))
                .ok_or_else(|| {
                    StorageError::NotFound("Block".to_string(), format!("{version:?}"))
                })?
        } else {
            0
        };

        let end_index = match end_version {
            Some(version) => {
                // Handle case where timestamp is beyond last block.
                // Additionally, latest ts (NOW) is always beyond last block.
                if let Some(last) = self.block_messages.back() {
                    if let BlockNumberOrTimestamp::Timestamp(ts) = version {
                        if ts > last.block().ts {
                            return Ok(self.block_messages.range(start_index..));
                        }
                    }
                }

                let end_idx = self
                    .find_index(|b| !version.greater_than(&b.block()))
                    .ok_or_else(|| {
                        StorageError::NotFound("Block".to_string(), format!("{version:?}"))
                    })?;

                if end_idx < start_index {
                    return Err(StorageError::Unexpected(
                        "ReorgBuffer: Invalid block range".to_string(),
                    ));
                }
                end_idx + 1
            }
            None => self.block_messages.len(),
        };

        Ok(self
            .block_messages
            .range(start_index..end_index))
    }

    /// Retrieves [CommitStatus] for a block, returns None if the buffer is empty.
    // The RPC side now answers from `DeltaWindow::commit_status`. Kept with its tests, which pin
    // the buffer-bound behaviour the window deliberately diverges from.
    #[cfg(test)]
    pub fn get_commit_status(&self, version: BlockNumberOrTimestamp) -> Option<CommitStatus> {
        let first_block = self.block_messages.front();
        let last_block = self.block_messages.back();
        match (first_block, last_block) {
            (Some(first), Some(last)) => {
                let first_block = first.block();
                let last_block = last.block();

                if !version.greater_than(&first_block) {
                    Some(CommitStatus::Committed)
                } else if (version.greater_than(&first_block)) &
                    (!version.greater_than(&last_block))
                {
                    Some(CommitStatus::Uncommitted)
                } else {
                    Some(CommitStatus::Unseen)
                }
            }
            _ => None,
        }
    }
}

pub type ProtocolStateIdType = ComponentId;
pub type ProtocolStateKeyType = AttrStoreKey;
pub type ProtocolStateValueType = StoreVal;
pub type AccountStateIdType = Bytes;
pub type AccountStateKeyType = Bytes;
pub type AccountStateValueType = Bytes;

/// A ReorgBuffer entry containing state updates.
///
/// Enables additional state lookup methods within the buffer.
pub(crate) trait StateUpdateBufferEntry: std::fmt::Debug {
    fn get_filtered_protocol_state_update(
        &self,
        keys: Vec<(&ProtocolStateIdType, &ProtocolStateKeyType)>,
    ) -> HashMap<(ProtocolStateIdType, ProtocolStateKeyType), ProtocolStateValueType>;

    fn get_filtered_account_state_update(
        &self,
        keys: Vec<(&AccountStateIdType, &AccountStateKeyType)>,
    ) -> HashMap<(AccountStateIdType, AccountStateKeyType), AccountStateValueType>;

    fn get_filtered_component_balance_update(
        &self,
        keys: Vec<(&String, &Bytes)>,
    ) -> HashMap<(String, Bytes), ComponentBalance>;

    fn get_filtered_account_balance_update(
        &self,
        keys: Vec<(&Address, &Address)>,
    ) -> HashMap<(Address, Address), AccountBalance>;

    /// Returns the ids among `ids` whose component creation this block holds.
    fn get_filtered_protocol_components(&self, ids: &HashSet<ComponentId>) -> HashSet<ComponentId>;
}

impl<B> ReorgBuffer<B>
where
    B: BlockScoped + StateUpdateBufferEntry + DeepSizeOf,
{
    /// Looks up buffered protocol state updates for the provided keys. Returns a map of updates and
    /// a list of keys for which updates were not found in the buffered blocks.
    #[expect(
        clippy::type_complexity,
        reason = "returns the found updates together with the keys that were not found"
    )]
    pub fn lookup_protocol_state(
        &self,
        keys: &[(&ProtocolStateIdType, &ProtocolStateKeyType)],
    ) -> (
        HashMap<(ProtocolStateIdType, ProtocolStateKeyType), ProtocolStateValueType>,
        Vec<(ProtocolStateIdType, ProtocolStateKeyType)>,
    ) {
        let mut res = HashMap::new();
        let mut remaining_keys: HashSet<(ProtocolStateIdType, ProtocolStateKeyType)> =
            HashSet::from_iter(
                keys.iter()
                    .map(|&(c_id, attr)| (c_id.clone(), attr.clone())),
            );

        for block_message in self.history() {
            if remaining_keys.is_empty() {
                break;
            }

            for (key, val) in block_message.get_filtered_protocol_state_update(
                remaining_keys
                    .iter()
                    .map(|k| (&k.0, &k.1))
                    .collect(),
            ) {
                if remaining_keys.remove(&(key.0.clone(), key.1.clone())) {
                    res.insert(key, val);
                }
            }
        }

        (res, remaining_keys.into_iter().collect())
    }

    /// Returns the ids among `ids` with no component creation in the buffered blocks,
    /// live and committing sections included.
    pub fn missing_components(&self, ids: HashSet<ComponentId>) -> HashSet<ComponentId> {
        let mut missing = ids;

        for block_message in self.history() {
            if missing.is_empty() {
                break;
            }
            for id in block_message.get_filtered_protocol_components(&missing) {
                missing.remove(&id);
            }
        }

        missing
    }

    /// Looks up buffered account state updates for the provided keys. Returns a map of updates and
    /// a list of keys for which updates were not found in the buffered blocks.
    #[expect(
        clippy::type_complexity,
        reason = "returns the found updates together with the keys that were not found"
    )]
    pub fn lookup_account_state(
        &self,
        keys: &[(&AccountStateIdType, &AccountStateKeyType)],
    ) -> (
        HashMap<(AccountStateIdType, AccountStateKeyType), AccountStateValueType>,
        Vec<(AccountStateIdType, AccountStateKeyType)>,
    ) {
        let mut res = HashMap::new();
        let mut remaining_keys: HashSet<(AccountStateIdType, AccountStateKeyType)> =
            HashSet::from_iter(
                keys.iter()
                    .map(|&(c_id, attr)| (c_id.clone(), attr.clone())),
            );

        for block_message in self.history() {
            if remaining_keys.is_empty() {
                break;
            }

            for (key, val) in block_message.get_filtered_account_state_update(
                remaining_keys
                    .iter()
                    .map(|k| (&k.0, &k.1))
                    .collect(),
            ) {
                if remaining_keys.remove(&(key.0.clone(), key.1.clone())) {
                    res.insert(key, val);
                }
            }
        }

        (res, remaining_keys.into_iter().collect())
    }

    /// Looks up buffered balance updates for the provided component and token keys. Returns a map
    /// where each key is a component ID associated with its token balances, and a list of
    /// component-token pairs for which no updates were found.
    #[expect(
        clippy::type_complexity,
        reason = "returns the found updates together with the keys that were not found"
    )]
    pub fn lookup_component_balances(
        &self,
        keys: &[(&ComponentId, &Bytes)],
    ) -> (HashMap<String, HashMap<Bytes, ComponentBalance>>, Vec<(ComponentId, Bytes)>) {
        let mut res = HashMap::new();
        let mut remaning_keys: HashSet<_> = keys
            .iter()
            .map(|(c_id, token)| (c_id.to_string(), token.to_owned().to_owned()))
            .collect();

        for block_message in self.history() {
            if remaning_keys.is_empty() {
                break;
            }
            for (key, val) in
                block_message.get_filtered_component_balance_update(keys.to_vec().clone())
            {
                if remaning_keys.remove(&key) {
                    res.entry(key).or_insert(val);
                }
            }
        }

        let mut results: HashMap<String, HashMap<Bytes, ComponentBalance>> = HashMap::new();
        for ((component_id, address), val) in res {
            results
                .entry(component_id)
                .or_default()
                .insert(address, val);
        }

        (results, remaning_keys.into_iter().collect())
    }

    /// Looks up buffered account balance updates for the provided account and token keys. Returns a
    /// map where each key is an account address associated with its token balances, and a list
    /// of account-token pairs for which no updates were found.
    #[expect(
        clippy::type_complexity,
        reason = "returns the found updates together with the keys that were not found"
    )]
    pub fn lookup_account_balances(
        &self,
        keys: &[(&Address, &Address)],
    ) -> (HashMap<Address, HashMap<Address, AccountBalance>>, Vec<(Address, Address)>) {
        let mut res = HashMap::new();
        let mut remaning_keys = keys
            .iter()
            .map(|(account, token)| (account.to_owned().to_owned(), token.to_owned().to_owned()))
            .collect::<HashSet<_>>();

        for block_message in self.history() {
            if remaning_keys.is_empty() {
                break;
            }
            for (key, val) in
                block_message.get_filtered_account_balance_update(keys.to_vec().clone())
            {
                if remaning_keys.remove(&key) {
                    res.entry(key).or_insert(val);
                }
            }
        }

        let mut results: HashMap<Address, HashMap<Address, AccountBalance>> = HashMap::new();
        for ((account, token), val) in res {
            results
                .entry(account)
                .or_default()
                .insert(token, val);
        }

        (results, remaning_keys.into_iter().collect())
    }
}

#[cfg(test)]
mod test {
    use std::str::FromStr;

    use rstest::rstest;
    use tycho_common::models::{
        blockchain::{BlockAggregatedChanges, Transaction, TxWithChanges},
        protocol::{ProtocolComponent, ProtocolComponentStateDelta},
        Chain, ChangeType,
    };

    use super::*;
    use crate::{extractor::models::BlockChanges, testing};

    fn transaction() -> Transaction {
        Transaction::new(
            Bytes::zero(32),
            Bytes::zero(32),
            Bytes::zero(20),
            Some(Bytes::zero(20)),
            10,
        )
    }

    const VM_CONTRACT_1: &str = "0xaaaaaaaaa24eeeb8d57d431224f73832bc34f688";
    const VM_CONTRACT_2: &str = "0xbbbbbbbbb24eeeb8d57d431224f73832bc34f688";

    const DAI_ADDRESS: &str = "0x6B175474E89094C44Da98b954EedeAC495271d0F";

    fn get_block_changes(version: u8) -> BlockChanges {
        let token_addr = Bytes::from_str(DAI_ADDRESS).unwrap();
        let account1_addr = Bytes::from_str(VM_CONTRACT_1).unwrap();
        let account2_addr = Bytes::from_str(VM_CONTRACT_2).unwrap();
        match version {
            1 => {
                let tx = transaction();
                let attr = HashMap::from([
                    ("new".to_owned(), Bytes::from(1_u64.to_be_bytes().to_vec())),
                    ("reserve".to_owned(), Bytes::from(10_u64.to_be_bytes().to_vec())),
                ]);
                let state_updates = HashMap::from([(
                    "State1".to_owned(),
                    ProtocolComponentStateDelta {
                        component_id: "State1".to_owned(),
                        updated_attributes: attr,
                        deleted_attributes: HashSet::new(),
                        ..Default::default()
                    },
                )]);
                let component_balances = HashMap::from([
                    (
                        "Balance1".to_string(),
                        [(
                            token_addr.clone(),
                            ComponentBalance {
                                token: token_addr.clone(),
                                balance: Bytes::from(1_i32.to_be_bytes()),
                                modify_tx: tx.hash.clone(),
                                component_id: "Balance1".to_string(),
                                balance_float: 1.0,
                            },
                        )]
                        .into_iter()
                        .collect(),
                    ),
                    (
                        "Balance2".to_string(),
                        [(
                            Bytes::from_str("0x6B175474E89094C44Da98b954EedeAC495271d0F").unwrap(),
                            ComponentBalance {
                                token: token_addr,
                                balance: Bytes::from(30_i32.to_be_bytes()),
                                modify_tx: tx.hash.clone(),
                                component_id: "Balance2".to_string(),
                                balance_float: 30.0,
                            },
                        )]
                        .into_iter()
                        .collect(),
                    ),
                ]);

                BlockChanges::new(
                    "test".to_string(),
                    Chain::Ethereum,
                    testing::block(1),
                    0,
                    false,
                    vec![TxWithChanges {
                        state_updates,
                        balance_changes: component_balances,
                        tx,
                        ..Default::default()
                    }],
                    Vec::new(),
                )
            }
            2 => {
                let tx = transaction();
                let state_updates = HashMap::from([
                    (
                        "State1".to_owned(),
                        ProtocolComponentStateDelta {
                            component_id: "State1".to_owned(),
                            updated_attributes: HashMap::from([(
                                "new".to_owned(),
                                Bytes::from(2_u64.to_be_bytes().to_vec()),
                            )]),
                            deleted_attributes: HashSet::new(),
                            ..Default::default()
                        },
                    ),
                    (
                        "State2".to_owned(),
                        ProtocolComponentStateDelta {
                            component_id: "State2".to_owned(),
                            updated_attributes: HashMap::from([
                                ("new".to_owned(), Bytes::from(3_u64.to_be_bytes().to_vec())),
                                ("reserve".to_owned(), Bytes::from(30_u64.to_be_bytes().to_vec())),
                            ]),
                            deleted_attributes: HashSet::new(),
                            ..Default::default()
                        },
                    ),
                ]);
                let account_balances = HashMap::from([
                    (
                        account1_addr.clone(),
                        [(
                            token_addr.clone(),
                            AccountBalance {
                                token: token_addr.clone(),
                                balance: Bytes::from(2_i32.to_be_bytes()),
                                modify_tx: tx.hash.clone(),
                                account: account1_addr,
                            },
                        )]
                        .into_iter()
                        .collect(),
                    ),
                    (
                        account2_addr.clone(),
                        [(
                            token_addr.clone(),
                            AccountBalance {
                                token: token_addr,
                                balance: Bytes::from(30_i32.to_be_bytes()),
                                modify_tx: tx.hash.clone(),
                                account: account2_addr,
                            },
                        )]
                        .into_iter()
                        .collect(),
                    ),
                ]);

                BlockChanges::new(
                    "test".to_string(),
                    Chain::Ethereum,
                    testing::block(2),
                    0,
                    false,
                    vec![TxWithChanges {
                        state_updates,
                        account_balance_changes: account_balances,
                        tx,
                        ..Default::default()
                    }],
                    Vec::new(),
                )
            }
            3 => {
                let tx = transaction();
                let component_balances = HashMap::from([(
                    "Balance1".to_string(),
                    [(
                        token_addr.clone(),
                        ComponentBalance {
                            token: token_addr.clone(),
                            balance: Bytes::from(3_i32.to_be_bytes()),
                            modify_tx: tx.hash.clone(),
                            component_id: "Balance1".to_string(),
                            balance_float: 3.0,
                        },
                    )]
                    .into_iter()
                    .collect(),
                )]);
                let account_balances = HashMap::from([(
                    account1_addr.clone(),
                    [(
                        token_addr.clone(),
                        AccountBalance {
                            token: token_addr,
                            balance: Bytes::from(100_i32.to_be_bytes()),
                            modify_tx: tx.hash.clone(),
                            account: account1_addr,
                        },
                    )]
                    .into_iter()
                    .collect(),
                )]);

                BlockChanges::new(
                    "test".to_string(),
                    Chain::Ethereum,
                    testing::block(3),
                    0,
                    false,
                    vec![TxWithChanges {
                        tx,
                        balance_changes: component_balances,
                        account_balance_changes: account_balances,
                        ..Default::default()
                    }],
                    Vec::new(),
                )
            }
            _ => panic!("block entity version not implemented"),
        }
    }
    fn numbered_buffer(
        range: std::ops::RangeInclusive<u64>,
    ) -> ReorgBuffer<BlockAggregatedChanges> {
        let mut buffer = ReorgBuffer::new();
        for n in range {
            buffer
                .insert_block(BlockAggregatedChanges {
                    block: testing::block(n),
                    ..Default::default()
                })
                .unwrap();
        }
        buffer
    }

    #[test]
    fn oldest_and_newest_are_the_buffer_ends() {
        let empty: ReorgBuffer<BlockAggregatedChanges> = ReorgBuffer::new();
        assert!(empty.oldest().is_none() && empty.newest().is_none());

        let buffer = numbered_buffer(4..=6);

        assert_eq!(buffer.oldest().map(|b| b.block.number), Some(4));
        assert_eq!(buffer.newest().map(|b| b.block.number), Some(6));
    }

    #[rstest]
    #[case::first(4, Some(4))]
    #[case::middle(5, Some(5))]
    #[case::below(3, None)]
    #[case::above(7, None)]
    fn block_at_finds_a_buffered_block_by_number(
        #[case] number: u64,
        #[case] expected: Option<u64>,
    ) {
        let buffer = numbered_buffer(4..=6);

        assert_eq!(
            buffer
                .block_at(number)
                .map(|b| b.block.number),
            expected
        );
    }

    #[test]
    fn test_reorg_buffer_state_lookup() {
        let mut reorg_buffer = ReorgBuffer::new();
        reorg_buffer
            .insert_block(get_block_changes(1))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(2))
            .unwrap();

        let c_ids = ["State1".to_string(), "State2".to_string()];
        let new = "new".to_string();
        let reserve = "reserve".to_string();
        let missing = "missing".to_string();

        let keys = vec![
            (&c_ids[0], &new),
            (&c_ids[0], &reserve),
            (&c_ids[1], &reserve),
            (&missing, &new),
            (&c_ids[0], &missing),
        ];

        let (res, mut missing_keys) = reorg_buffer.lookup_protocol_state(&keys);

        // Need to sort because collecting a HashSet is unstable.
        missing_keys.sort();
        assert_eq!(missing_keys, vec![(c_ids[0].clone(), missing.clone()), (missing, new.clone())]);
        assert_eq!(
            res,
            HashMap::from([
                ((c_ids[0].clone(), new), Bytes::from(2_u64.to_be_bytes().to_vec())),
                ((c_ids[0].clone(), reserve.clone()), Bytes::from(10_u64.to_be_bytes().to_vec())),
                ((c_ids[1].clone(), reserve), Bytes::from(30_u64.to_be_bytes().to_vec()))
            ])
        );
    }

    #[test]
    fn test_component_balance_lookup() {
        let mut reorg_buffer = ReorgBuffer::new();
        reorg_buffer
            .insert_block(get_block_changes(1))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(2))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(3))
            .unwrap();

        let c_ids = ["Balance1".to_string(), "Balance2".to_string()];
        let token_key = Bytes::from_str("0x6B175474E89094C44Da98b954EedeAC495271d0F").unwrap();
        let missing_token = Bytes::from_str("0x0000000000000000000000000000000000000000").unwrap();
        let missing_component = "missing".to_string();

        let keys = vec![
            (&c_ids[0], &token_key),
            (&c_ids[1], &token_key),
            (&c_ids[1], &missing_token),
            (&missing_component, &token_key),
        ];

        let (res, mut missing_keys) = reorg_buffer.lookup_component_balances(&keys);

        // Need to sort because collecting a HashSet is unstable.
        missing_keys.sort();
        assert_eq!(
            missing_keys,
            vec![(c_ids[1].clone(), missing_token), (missing_component, token_key.clone())]
        );
        assert_eq!(
            res,
            HashMap::from([
                (
                    c_ids[0].clone(),
                    HashMap::from([(
                        token_key.clone(),
                        tycho_common::models::protocol::ComponentBalance {
                            token: token_key.clone(),
                            balance: Bytes::from(3_i32.to_be_bytes()),
                            modify_tx: transaction().hash,
                            component_id: c_ids[0].clone(),
                            balance_float: 3.0,
                        }
                    )])
                ),
                (
                    c_ids[1].clone(),
                    HashMap::from([(
                        token_key.clone(),
                        tycho_common::models::protocol::ComponentBalance {
                            token: token_key,
                            balance: Bytes::from(30_i32.to_be_bytes()),
                            modify_tx: transaction().hash,
                            component_id: c_ids[1].clone(),
                            balance_float: 30.0,
                        }
                    )])
                )
            ])
        );
    }

    #[test]
    fn test_account_balance_lookup() {
        let mut reorg_buffer = ReorgBuffer::new();
        reorg_buffer
            .insert_block(get_block_changes(1))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(2))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(3))
            .unwrap();

        let accounts =
            [Bytes::from_str(VM_CONTRACT_1).unwrap(), Bytes::from_str(VM_CONTRACT_2).unwrap()];
        let token_key = Bytes::from_str(DAI_ADDRESS).unwrap();
        let missing_token = Bytes::from_str("0x0000000000000000000000000000000000000000").unwrap();
        let missing_account =
            Bytes::from_str("0x0000000000000000000000000000000000000001").unwrap();

        let keys = vec![
            (&accounts[0], &token_key),
            (&accounts[1], &token_key),
            (&accounts[1], &missing_token),
            (&missing_account, &token_key),
        ];

        let (res, mut missing_keys) = reorg_buffer.lookup_account_balances(&keys);

        // Need to sort because collecting a HashSet is unstable.
        missing_keys.sort();
        assert_eq!(
            missing_keys,
            vec![(missing_account, token_key.clone()), (accounts[1].clone(), missing_token)]
        );
        assert_eq!(
            res,
            HashMap::from([
                (
                    accounts[0].clone(),
                    HashMap::from([(
                        token_key.clone(),
                        AccountBalance {
                            token: token_key.clone(),
                            balance: Bytes::from(100_i32.to_be_bytes()),
                            modify_tx: transaction().hash,
                            account: accounts[0].clone(),
                        }
                    )])
                ),
                (
                    accounts[1].clone(),
                    HashMap::from([(
                        token_key.clone(),
                        AccountBalance {
                            token: token_key,
                            balance: Bytes::from(30_i32.to_be_bytes()),
                            modify_tx: transaction().hash,
                            account: accounts[1].clone(),
                        }
                    )])
                )
            ])
        );
    }

    #[test]
    fn test_lookup_reads_retained_committing_blocks() {
        let mut reorg_buffer = ReorgBuffer::new();
        reorg_buffer
            .insert_block(get_block_changes(1))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(2))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(3))
            .unwrap();

        let drained = reorg_buffer
            .drain_into_committing(3)
            .unwrap();
        assert_eq!(drained.len(), 2);

        let state1 = "State1".to_string();
        let new = "new".to_string();
        let reserve = "reserve".to_string();

        // `reserve` only exists in retained block 1; `new` was updated in retained
        // block 2, which must win over block 1 (newest-first within the section).
        let (res, missing) =
            reorg_buffer.lookup_protocol_state(&[(&state1, &new), (&state1, &reserve)]);
        assert!(missing.is_empty());
        assert_eq!(
            res.get(&(state1.clone(), new.clone())),
            Some(&Bytes::from(2_u64.to_be_bytes().to_vec()))
        );
        assert_eq!(
            res.get(&(state1.clone(), reserve.clone())),
            Some(&Bytes::from(10_u64.to_be_bytes().to_vec()))
        );

        // Balances resolve through the same history.
        let balance2 = "Balance2".to_string();
        let dai = Bytes::from_str(DAI_ADDRESS).unwrap();
        let (res, missing) = reorg_buffer.lookup_component_balances(&[(&balance2, &dai)]);
        assert!(missing.is_empty());
        assert_eq!(res.len(), 1);

        // Retained blocks are not part of the revertable window.
        assert_eq!(reorg_buffer.count_blocks_before(10), 1);

        // A partial release keeps block 2 reachable: `new` still resolves from it,
        // `reserve` now misses.
        reorg_buffer.release_committed(1);
        let (res, missing) =
            reorg_buffer.lookup_protocol_state(&[(&state1, &new), (&state1, &reserve)]);
        assert_eq!(missing.len(), 1);
        assert!(missing
            .iter()
            .any(|(c, a)| c == "State1" && a == "reserve"));
        assert_eq!(
            res.get(&(state1.clone(), new.clone())),
            Some(&Bytes::from(2_u64.to_be_bytes().to_vec()))
        );

        // Releasing up to block 2 drops the rest; the lookups now miss.
        reorg_buffer.release_committed(2);
        let (res, missing) =
            reorg_buffer.lookup_protocol_state(&[(&state1, &new), (&state1, &reserve)]);
        assert!(res.is_empty());
        assert_eq!(missing.len(), 2);
    }

    /// The `get_block_changes` fixtures carry no protocol components, so component lookups
    /// need blocks built here.
    fn component_creation_block(number: u64, component_id: &str) -> BlockChanges {
        BlockChanges::new(
            "test".to_string(),
            Chain::Ethereum,
            testing::block(number),
            0,
            false,
            vec![TxWithChanges {
                protocol_components: HashMap::from([(
                    component_id.to_string(),
                    ProtocolComponent {
                        id: component_id.to_string(),
                        change: ChangeType::Creation,
                        ..Default::default()
                    },
                )]),
                tx: transaction(),
                ..Default::default()
            }],
            Vec::new(),
        )
    }

    #[test]
    fn test_missing_components_reads_live_and_committing_blocks() {
        let mut reorg_buffer = ReorgBuffer::new();
        reorg_buffer
            .insert_block(component_creation_block(1, "c1"))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(2))
            .unwrap();
        reorg_buffer
            .insert_block(component_creation_block(3, "c3"))
            .unwrap();

        // Blocks 1 and 2 move to the committing section, block 3 stays live.
        reorg_buffer
            .drain_into_committing(3)
            .unwrap();

        let c1 = "c1".to_string();
        let c3 = "c3".to_string();
        let ghost = "ghost".to_string();
        let ids = HashSet::from([c1.clone(), c3, ghost.clone()]);

        let missing = reorg_buffer.missing_components(ids.clone());
        assert_eq!(missing, HashSet::from([ghost.clone()]));

        // Releasing block 1 drops its creation from the history.
        reorg_buffer.release_committed(2);
        let missing = reorg_buffer.missing_components(ids);
        assert_eq!(missing, HashSet::from([c1, ghost]));
    }

    #[test]
    fn test_count_blocks_before() {
        let mut reorg_buffer = ReorgBuffer::new();
        reorg_buffer
            .insert_block(get_block_changes(1))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(2))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(3))
            .unwrap();

        assert_eq!(reorg_buffer.count_blocks_before(1), 0);
        assert_eq!(reorg_buffer.count_blocks_before(2), 1);
        assert_eq!(reorg_buffer.count_blocks_before(3), 2);
        assert_eq!(reorg_buffer.count_blocks_before(4), 3);
    }

    #[test]
    fn test_drain_committed_blocks() {
        let mut reorg_buffer = ReorgBuffer::new();
        reorg_buffer.strict = true;
        reorg_buffer
            .insert_block(get_block_changes(1))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(2))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(3))
            .unwrap();

        let committed = reorg_buffer
            .drain_blocks_until(3)
            .unwrap();

        assert_eq!(reorg_buffer.block_messages.len(), 1);
        assert_eq!(committed, vec![get_block_changes(1), get_block_changes(2)]);

        let unknown = reorg_buffer.drain_blocks_until(999);

        assert!(unknown.is_err());
    }

    #[test]
    fn test_committing_span_covers_only_the_committing_section() {
        let start = "2020-01-01T00:00:00"
            .parse::<NaiveDateTime>()
            .unwrap();
        let mut reorg_buffer = ReorgBuffer::new();
        assert_eq!(reorg_buffer.committing_span(), None);
        for (number, minutes) in [(1_u64, 0), (2, 10), (3, 25)] {
            reorg_buffer
                .insert_block(BlockAggregatedChanges {
                    block: Block::new(
                        number,
                        Chain::Ethereum,
                        Bytes::from(number).lpad(32, 0),
                        Bytes::from(number - 1).lpad(32, 0),
                        start + chrono::Duration::minutes(minutes),
                    ),
                    ..Default::default()
                })
                .unwrap();
        }

        reorg_buffer
            .drain_into_committing(3)
            .unwrap();

        assert_eq!(reorg_buffer.committing_span(), Some(chrono::Duration::minutes(10)));
        reorg_buffer.release_committed(1);
        assert_eq!(reorg_buffer.committing_span(), Some(chrono::Duration::zero()));
        reorg_buffer.release_committed(2);
        assert_eq!(reorg_buffer.committing_span(), None);
    }

    #[test]
    fn arc_same_timestamp_blocks_enter_persistence_in_number_order() {
        let timestamp = "2020-01-01T00:00:00"
            .parse::<NaiveDateTime>()
            .unwrap();
        let mut reorg_buffer = ReorgBuffer::new();
        for number in 40..=42 {
            reorg_buffer
                .insert_block(BlockAggregatedChanges {
                    chain: Chain::Arc,
                    block: Block::new(
                        number,
                        Chain::Arc,
                        Bytes::from(number).lpad(32, 0),
                        Bytes::from(number - 1).lpad(32, 0),
                        timestamp,
                    ),
                    ..Default::default()
                })
                .unwrap();
        }

        let drained = reorg_buffer
            .drain_into_committing(42)
            .unwrap();

        assert_eq!(
            drained
                .iter()
                .map(|entry| entry.block.number)
                .collect::<Vec<_>>(),
            vec![40, 41]
        );
        assert_eq!(
            reorg_buffer
                .newest()
                .map(|entry| entry.block.number),
            Some(42)
        );
    }

    #[test]
    fn test_purge() {
        let mut reorg_buffer = ReorgBuffer::new();
        reorg_buffer
            .insert_block(get_block_changes(1))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(2))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(3))
            .unwrap();

        let purged = reorg_buffer
            .purge(
                &Bytes::from_str(
                    "0x0000000000000000000000000000000000000000000000000000000000000001",
                )
                .unwrap(),
            )
            .unwrap();

        assert_eq!(reorg_buffer.block_messages.len(), 1);

        assert_eq!(purged, vec![get_block_changes(2), get_block_changes(3)]);

        let unknown = reorg_buffer.purge(
            &Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000000999")
                .unwrap(),
        );

        assert!(unknown.is_err());
    }

    fn filled_buffer() -> ReorgBuffer<BlockChanges> {
        let mut reorg_buffer = ReorgBuffer::new();
        for version in 1..=3 {
            reorg_buffer
                .insert_block(get_block_changes(version))
                .unwrap();
        }
        reorg_buffer
    }

    fn unknown_hash() -> Bytes {
        Bytes::from_str("0x0000000000000000000000000000000000000000000000000000000000000999")
            .unwrap()
    }

    #[test]
    fn test_purge_to_hash_match_purges_after_target() {
        let mut reorg_buffer = filled_buffer();

        let outcome = reorg_buffer
            .purge_to(
                &Bytes::from_str(
                    "0x0000000000000000000000000000000000000000000000000000000000000001",
                )
                .unwrap(),
                1,
            )
            .unwrap();

        let PurgeOutcome::HashMatch(purged) = outcome else { panic!("expected HashMatch") };
        assert_eq!(purged, vec![get_block_changes(2), get_block_changes(3)]);
        assert_eq!(reorg_buffer.block_messages.len(), 1);
    }

    #[test]
    fn test_purge_to_hash_match_wins_over_height() {
        // Height 2 with the real hash of block 2: the hash match keeps block 2
        // (exclusive purge). A height fallback would wrongly purge it too.
        let mut reorg_buffer = filled_buffer();

        let outcome = reorg_buffer
            .purge_to(
                &Bytes::from_str(
                    "0x0000000000000000000000000000000000000000000000000000000000000002",
                )
                .unwrap(),
                2,
            )
            .unwrap();

        let PurgeOutcome::HashMatch(purged) = outcome else { panic!("expected HashMatch") };
        assert_eq!(purged, vec![get_block_changes(3)]);
        assert_eq!(reorg_buffer.block_messages.len(), 2);
    }

    #[test]
    fn test_purge_to_height_match_purges_inclusive() {
        let mut reorg_buffer = filled_buffer();

        let outcome = reorg_buffer
            .purge_to(&unknown_hash(), 2)
            .unwrap();

        let PurgeOutcome::HeightMatch(purged) = outcome else { panic!("expected HeightMatch") };
        assert_eq!(purged, vec![get_block_changes(2), get_block_changes(3)]);
        assert_eq!(reorg_buffer.block_messages.len(), 1);
    }

    #[test]
    fn test_purge_to_target_ahead_purges_nothing() {
        let mut reorg_buffer = filled_buffer();

        let outcome = reorg_buffer
            .purge_to(&unknown_hash(), 4)
            .unwrap();

        assert!(matches!(outcome, PurgeOutcome::TargetAhead));
        assert_eq!(reorg_buffer.block_messages.len(), 3);
    }

    #[test]
    fn test_purge_to_empty_buffer_is_target_ahead() {
        let mut reorg_buffer = ReorgBuffer::<BlockChanges>::new();

        let outcome = reorg_buffer
            .purge_to(&unknown_hash(), 5)
            .unwrap();

        assert!(matches!(outcome, PurgeOutcome::TargetAhead));
    }

    #[test]
    fn test_purge_to_below_oldest_errors() {
        let mut reorg_buffer = filled_buffer();

        let result = reorg_buffer.purge_to(&unknown_hash(), 0);

        assert!(matches!(result, Err(StorageError::NotFound(_, _))));
        assert_eq!(reorg_buffer.block_messages.len(), 3, "a fatal miss must not mutate");
    }

    #[test]
    fn test_purge_to_height_match_at_oldest_errors() {
        // An inclusive purge at the oldest buffered height would empty the buffer,
        // leaving no in-buffer predecessor to anchor the revert message.
        let mut reorg_buffer = filled_buffer();

        let result = reorg_buffer.purge_to(&unknown_hash(), 1);

        assert!(matches!(result, Err(StorageError::NotFound(_, _))));
        assert_eq!(reorg_buffer.block_messages.len(), 3, "a fatal miss must not mutate");
    }

    #[test]
    #[should_panic(expected = "Unexpected block sequence")]
    fn test_insert_wrong_block() {
        let mut reorg_buffer = ReorgBuffer::new();
        reorg_buffer
            .insert_block(get_block_changes(1))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(3))
            .unwrap();
    }

    #[rstest]
    #[case::complete_range(None, None, vec![1, 2, 3])]
    #[case::range(Some("2020-01-01T00:00:12".parse::<NaiveDateTime>().unwrap()), Some("2020-01-01T00:00:24".parse::<NaiveDateTime>().unwrap()), vec![1, 2])]
    #[case::from_start(None, Some("2020-01-01T00:00:24".parse::<NaiveDateTime>().unwrap()), vec![1, 2])]
    #[case::until_end(Some("2020-01-01T00:00:24".parse::<NaiveDateTime>().unwrap()), None, vec![2, 3])]
    fn test_get_block_range(
        #[case] start: Option<NaiveDateTime>,
        #[case] end: Option<NaiveDateTime>,
        #[case] exp: Vec<u64>,
    ) {
        let start = start.map(BlockNumberOrTimestamp::Timestamp);
        let end = end.map(BlockNumberOrTimestamp::Timestamp);
        let mut reorg_buffer = ReorgBuffer::new();
        reorg_buffer
            .insert_block(get_block_changes(1))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(2))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(3))
            .unwrap();

        let blocks = reorg_buffer
            .get_block_range(start, end)
            .unwrap()
            .map(|e| e.block.number)
            .collect::<Vec<_>>();

        assert_eq!(blocks, exp);
    }

    #[test]
    fn test_get_block_range_empty() {
        let reorg_buffer = ReorgBuffer::<BlockChanges>::new();

        let res = reorg_buffer
            .get_block_range(None, None)
            .unwrap()
            .collect::<Vec<_>>();

        assert_eq!(res, Vec::<&BlockChanges>::new());
    }

    #[rstest]
    #[case::beyond_range(Some("2020-01-01T00:00:12".parse::<NaiveDateTime>().unwrap()), Some("2020-01-01T00:00:36".parse::<NaiveDateTime>().unwrap()), Ok(vec![1, 2]))]
    #[case::invalid(Some("2020-01-01T00:00:24".parse::<NaiveDateTime>().unwrap()), Some("2020-01-01T00:00:12".parse::<NaiveDateTime>().unwrap()), Err(StorageError::Unexpected("ReorgBuffer: Invalid block range".to_string())))]
    fn test_get_block_range_edge_cases(
        #[case] start: Option<NaiveDateTime>,
        #[case] end: Option<NaiveDateTime>,
        #[case] exp: Result<Vec<u64>, StorageError>,
    ) {
        let start = start.map(BlockNumberOrTimestamp::Timestamp);
        let end = end.map(BlockNumberOrTimestamp::Timestamp);
        let mut reorg_buffer = ReorgBuffer::new();
        reorg_buffer
            .insert_block(get_block_changes(1))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(2))
            .unwrap();

        let res = reorg_buffer
            .get_block_range(start, end)
            .map(|iter| {
                iter.map(|b| b.block().number)
                    .collect::<Vec<_>>()
            });

        assert_eq!(res, exp);
    }

    // The `committed_oldest_no` case pins current behavior: the oldest buffered block
    // reports `Committed` although it is still only buffered (the oldest buffered block is
    // `db_committed + 1`). `services::state::window::DeltaWindow::commit_status` documents this
    // off-by-one and deliberately diverges from it.
    #[rstest]
    #[case::committed_no(BlockNumberOrTimestamp::Number(0), CommitStatus::Committed)]
    #[case::committed_oldest_no(BlockNumberOrTimestamp::Number(1), CommitStatus::Committed)]
    #[case::committed_ts(
        BlockNumberOrTimestamp::Timestamp("2020-01-01T00:00:00".parse().unwrap()),
        CommitStatus::Committed
    )]
    #[case::uncommitted_no(BlockNumberOrTimestamp::Number(2), CommitStatus::Uncommitted)]
    #[case::uncommitted_ts(
        BlockNumberOrTimestamp::Timestamp("2020-01-01T00:00:15".parse().unwrap()), 
        CommitStatus::Uncommitted
    )]
    #[case::unseen_no(BlockNumberOrTimestamp::Number(5), CommitStatus::Unseen)]
    #[case::unseen_ts(
        BlockNumberOrTimestamp::Timestamp("2020-01-01T01:00:00".parse().unwrap()),
        CommitStatus::Unseen
    )]
    fn test_get_commit_status(#[case] version: BlockNumberOrTimestamp, #[case] exp: CommitStatus) {
        let mut reorg_buffer = ReorgBuffer::new();
        reorg_buffer
            .insert_block(get_block_changes(1))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(2))
            .unwrap();
        reorg_buffer
            .insert_block(get_block_changes(3))
            .unwrap();

        let res = reorg_buffer.get_commit_status(version);

        assert_eq!(res, Some(exp));
    }

    #[test]
    fn test_get_commit_status_empty() {
        let reorg_buffer = ReorgBuffer::<BlockChanges>::new();

        let res = reorg_buffer.get_commit_status(BlockNumberOrTimestamp::Number(2));

        assert_eq!(res, None);
    }
}
